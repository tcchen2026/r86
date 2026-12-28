//! RV32 block dispatch for the shared Machine. It started as a copy of the
//! Thumb-2 runtime and is tuned on its own.
//!
//! A block is keyed by its EIP, the backing byte from the current execute
//! translation and the segment facts it was compiled under. It may run
//! while that translation exists and its CodePages version is unchanged; the
//! interpreter's fetch path owns every page walk and fetch fault. After a
//! version change the page is watched again, which revokes writable aliases,
//! and the block is kept if its own source bytes are unchanged: code and data
//! often share pages in firmware and drivers. Blocks live until the arena is
//! reset. The block index is a fixed table ([`super::store`]); a full set
//! drops one record, which only forgets that block.
//!
//! A direct-mapped counter samples entry addresses between interpreter
//! batches. Cold code runs through transfers so each branch need not probe
//! the block index. The dispatch table is synchronized only on native entry.
//!
//! Blocks chain through a native table of [eip, code] pairs, one plane per
//! privilege so supervisor-only code is never reached from CPL 3. An entry is
//! inserted only after the full lookup above succeeds. Native code cannot
//! change mappings, CPL, CS, segment facts or watched code, so the table stays
//! valid for a whole invocation; before each invocation the runtime clears it
//! after any fact, CS base or global mapping change, drops non-global entries
//! after a non-global flush, and an INVLPG range's or a retired page's entries.
//!
//! 16-bit protected-mode code changes its code segment every few dozen
//! instructions, so its rows have a table of their own and carry a tag for the
//! (base, limit, privilege) of CS above the IP. A segment change selects
//! another tag and clears nothing. Such blocks check every data access against
//! the live segment ranges in the frame.
//!
//! Each block reserves its length from the invocation budget, which ends at
//! the next machine event; a precise exit hands its instruction to the
//! interpreter.
//!
//! A chain that returns at a dispatch miss with budget left resumes from the
//! same frame when the target already has a valid record. Native code cannot
//! change mappings, CPL, CS, segment facts or watched code, so the context
//! `sync` checked still holds.

use super::arena::Arena;
use super::lower::{
    self, CODE16, EXIT_ATTENTION, EXIT_BOUNDARY, EXIT_INTERPRET, EXIT_SHADOW, Frame, STACK_FACT,
    STACK32_FACT, TABLE_BITS,
};
use super::store::{Record, Store};
use crate::machine::HostBus;
use crate::x86::cpu::{CR0_PE, SEGMENT_FLAG_DEFAULT_BIG, SegmentReg};
use crate::x86::jit::decode;
use crate::x86::{BackingToken, BatchResult, BatchStop, Bus, Cpu, Interpreter, LinearAddr};
use alloc::{boxed::Box, format, string::String, vec::Vec};

const HEAT: usize = 4096;
const HOT: u8 = 16;
/// Most 16-bit Windows blocks run too rarely to repay compilation
/// and instruction fetches from PSRAM. Count probes after cold batches.
const HOT16: u8 = 4 * HOT;
/// Records in the block index: four-way sets. On W95A 8192
/// cost 0.3% more instructions than 32768.
const BLOCKS: usize = 8192;
const BLOCK_INSTRUCTIONS: usize = 32;
const WINDOW: usize = 480;
const TF: u32 = 1 << 8;
const VM: u32 = 1 << 17;
const IOPL: u32 = 3 << 12;
/// DS/ES/SS flat read and write proofs, plus the 32-bit stack proof.
const FACTS: u32 = 0b1101 | 0b1101 << 8 | STACK_FACT | STACK32_FACT;
const PLANE: usize = 1 << TABLE_BITS;

#[derive(Debug, Default)]
pub struct Stats {
    pub native_steps: u64,
    pub interpreted_steps: u64,
    pub invocations: u64,
    pub memory_exits: u64,
    pub compiled_blocks: u64,
    pub unsupported_entries: u64,
    pub invalidations: u64,
    pub revalidations: u64,
    pub table_clears: u64,
    pub table_retirements: u64,
    pub arena_clears: u64,
    /// Dispatch misses resumed without leaving `invoke`.
    pub resolved: u64,
    /// Live records replaced in a full set of the block index.
    pub store_evictions: u64,
}

/// A 16-bit code segment and the tag its rows carry; tag 0 is unused.
#[derive(Clone, Copy, Default)]
struct Segment16 {
    base: u32,
    limit: u32,
    user: bool,
    tag: u32,
}
const SEGMENTS16: usize = 256;

const PAGE_GROUPS: usize = 64;
fn page_group(version: *const u64) -> usize {
    version as usize / size_of::<u64>() % PAGE_GROUPS
}

pub struct Engine {
    /// Kept between invocations, so only changed segments are refreshed.
    frame: Box<Frame>,
    arena: Arena,
    /// Shared stubs.
    entry: usize,
    dispatch: usize,
    miss: u32,
    shared_bytes: usize,
    store: Store,
    /// Visits of not yet admitted entries: (EIP, count), direct-mapped.
    heat: Box<[(u32, u8)]>,
    /// Planes of [eip, code] pairs: supervisor and user 32-bit code, then
    /// [tag | IP, code] for 16-bit code.
    table: Box<[[u32; 2]]>,
    /// Table indices filled since the last clear, in 32-bit and 16-bit planes,
    /// by the page they depend on: Windows writes data beside code all the
    /// time, and each such write retires one page.
    filled: [[Vec<u16>; PAGE_GROUPS]; 2],
    segments16: Box<[Segment16]>,
    last_tag: u32,
    /// First slot of the current plane.
    plane: usize,
    /// Per table slot: the block's linear page, bit 0 for a global
    /// translation, and its CodePages version cell.
    pages: Box<[(u32, *const u64)]>,
    /// The global mapping epoch, and the (facts, CS base) of the 32-bit rows.
    global: u64,
    flat: Option<(u32, u32)>,
    mapping: u64,
    code: u64,
    pub stats: Stats,
}

/// A valid native block.
#[derive(Clone, Copy)]
struct Native {
    /// Native entry.
    address: usize,
    instructions: u32,
    /// CodePages version cell of its page.
    version: *const u64,
}

enum Lookup {
    Native(Native),
    /// The interpreter executes this instruction; the next may be native.
    Interpret,
    /// Not yet admitted.
    Cold,
}

/// What the block index holds for the current EIP.
enum Probe {
    Known(Lookup),
    /// No record. The execute translation names this backing byte.
    Unknown(BackingToken),
}

/// Why a chain ended.
enum Stop {
    /// This exit code, after completing its instruction.
    Native(u32),
    /// The interpreter's reason, after a single interpreted instruction.
    Interpreter(BatchStop),
    /// The next instruction needs the outer loop.
    Boundary,
}

struct Execution {
    ran: u64,
    stop: Stop,
}

/// Generated entry saves callee-saved registers, loads GPRs from the CPU
/// and jumps to the block. The chain returns to the caller itself.
type Invoke = unsafe extern "C" fn(*mut Frame, usize);

/// `Frame::load_segment`: only loads that need no walk, fault or device.
unsafe extern "C" fn load_segment(frame: *mut Frame, segment: u32, selector: u32) -> u32 {
    let segment = SegmentReg::from_modrm_reg(segment as u8);
    // SAFETY: `invoke` owns all three for the whole native call and touches
    // them only after it returns.
    unsafe {
        let frame = &mut *frame;
        let cpu = &mut *(frame.cpu as usize as *mut Cpu);
        let bus = &mut *(frame.bus as usize as *mut HostBus);
        if !crate::x86::interp::try_load_cached_segment(cpu, bus, segment, selector as u16) {
            return 0;
        }
        // Entry consumed any earlier changes. A native load can change
        // only this segment, and refreshes it before the next instruction.
        let changed = cpu.take_jit_changed_segments();
        if changed != 0 {
            debug_assert_eq!(changed, 1 << segment as u8);
            frame.set_segment(cpu, segment);
        }
    }
    1
}

impl Engine {
    pub fn new() -> Result<Self, String> {
        Self::with_capacity(4 * 1024 * 1024)
    }

    pub(crate) fn with_capacity(bytes: usize) -> Result<Self, String> {
        let mut arena = Arena::new(bytes)?;
        let shared = lower::shared();
        let base = arena.publish(&shared.code).ok_or("JIT arena too small")?;
        let miss = (base + shared.miss * 2) as u32;
        Ok(Self {
            frame: Box::default(),
            shared_bytes: arena.used_bytes(),
            arena,
            entry: base,
            dispatch: base + shared.dispatch * 2,
            miss,
            store: Store::new(BLOCKS),
            heat: alloc::vec![(0, 0); HEAT].into_boxed_slice(),
            table: alloc::vec![[0, miss]; 3 * PLANE].into_boxed_slice(),
            filled: core::array::from_fn(|_| core::array::from_fn(|_| Vec::new())),
            segments16: alloc::vec![Segment16::default(); SEGMENTS16].into_boxed_slice(),
            last_tag: 0,
            plane: 0,
            pages: alloc::vec![(0, core::ptr::null()); 3 * PLANE].into_boxed_slice(),
            global: 0,
            flat: None,
            mapping: 0,
            code: 0,
            stats: Stats::default(),
        })
    }

    pub(crate) fn clear(&mut self, bus: &mut HostBus) -> Result<(), String> {
        self.store.clear();
        self.clear_table();
        self.arena.reset(self.shared_bytes);
        // No block can observe an old version after this point.
        bus.jit_release_code_pages();
        self.stats.arena_clears += 1;
        Ok(())
    }

    fn clear_table(&mut self) {
        self.clear_rows(false);
        self.clear_rows(true);
    }

    fn clear_rows(&mut self, code16: bool) {
        for filled in &mut self.filled[usize::from(code16)] {
            for index in filled.drain(..) {
                self.table[usize::from(index)] = [0, self.miss];
            }
        }
        self.stats.table_clears += 1;
    }

    pub fn report(&self) -> String {
        format!(
            "rv32 jit: {:?}, {} blocks, code {} KiB\n",
            self.stats,
            self.store.live(),
            self.arena.used_bytes() / 1024
        )
    }

    fn facts(cpu: &Cpu) -> u32 {
        if cpu.code_default16() {
            return CODE16 | cpu.seg(SegmentReg::Cs).limit << 16;
        }
        let (flat, flat_write) = cpu.jit_segment_masks();
        let stack32 = if cpu.seg(SegmentReg::Ss).flags & SEGMENT_FLAG_DEFAULT_BIG != 0 {
            STACK32_FACT
        } else {
            0
        };
        (flat | flat_write << 8 | stack32) & FACTS
    }

    /// Remove the table entries that `retire` selects by page and version, in
    /// one page group or in all.
    fn retire_table(&mut self, group: Option<usize>, retire: impl Fn(u32, *const u64) -> bool) {
        let (table, pages, miss) = (&mut self.table, &self.pages, self.miss);
        for plane in &mut self.filled {
            let groups = match group {
                Some(group) => &mut plane[group..=group],
                None => &mut plane[..],
            };
            for filled in groups {
                filled.retain(|&slot| {
                    let slot = usize::from(slot);
                    let keep = !retire(pages[slot].0, pages[slot].1);
                    if !keep {
                        table[slot] = [0, miss];
                    }
                    keep
                });
            }
        }
        self.stats.table_retirements += 1;
    }

    /// Retire every table entry whose qualification may have changed, and
    /// select the plane and tag of the current code segment.
    /// A non-global flush (CR3 reload with PGE) keeps global code, INVLPG
    /// removes only its range, and a single retired page only its own blocks;
    /// blocks never cross a page.
    fn sync(&mut self, cpu: &mut Cpu, bus: &HostBus) {
        let code = bus.jit_code_epoch();
        if code != self.code {
            match bus.jit_single_retired_version(self.code) {
                Some(version) => {
                    self.retire_table(Some(page_group(version)), |_, page| page == version);
                }
                None => self.clear_table(),
            }
            self.code = code;
        }
        let global = cpu.jit_global_epoch();
        let mapping = cpu.jit_mapping_epoch();
        let invalidated = cpu.take_jit_invalidated_range();
        if self.global != global {
            self.clear_table();
            self.global = global;
        } else {
            if self.mapping != mapping {
                self.retire_table(None, |page, _| page & 1 == 0);
            }
            if let Some((base, mask)) = invalidated {
                self.retire_table(None, |page, _| page & mask == base);
            }
        }
        self.mapping = mapping;
        let user = cpu.cpl() == 3;
        let base = cpu.seg(SegmentReg::Cs).base;
        if cpu.code_default16() {
            self.plane = 2 * PLANE;
            self.frame.tag = self.tag16(base, cpu.seg(SegmentReg::Cs).limit, user);
        } else {
            let flat = Some((Self::facts(cpu), base));
            if self.flat != flat {
                self.clear_rows(false);
                self.flat = flat;
            }
            self.plane = usize::from(user) * PLANE;
            self.frame.tag = 0;
        }
        self.frame.table = self.table[self.plane..].as_ptr() as usize as u32;
    }

    /// The tag of a 16-bit code segment. Rows of a replaced segment keep a tag
    /// that is not given out again before the plane is cleared.
    fn tag16(&mut self, base: u32, limit: u32, user: bool) -> u32 {
        let slot = (base >> 5 ^ base >> 13) as usize % SEGMENTS16;
        let known = self.segments16[slot];
        if known.tag != 0 && (known.base, known.limit, known.user) == (base, limit, user) {
            return known.tag;
        }
        if self.last_tag == 0xffff_0000 {
            self.clear_rows(true);
            self.segments16.fill(Segment16::default());
            self.last_tag = 0;
        }
        self.last_tag += 1 << 16;
        self.segments16[slot] = Segment16 {
            base,
            limit,
            user,
            tag: self.last_tag,
        };
        self.last_tag
    }

    /// The table slot and row name of `eip` in the current plane.
    fn row(&self, eip: u32) -> (usize, u32) {
        let name = self.frame.tag | eip;
        (self.plane + lower::table_slot(name), name)
    }

    fn insert(&mut self, eip: u32, record: Record) {
        let (_, evicted) = self.store.insert(eip, record);
        if evicted {
            self.stats.store_evictions += 1;
        }
    }

    /// The record for the current EIP, revalidated against its page version.
    #[cfg_attr(feature = "esp32p4", inline(always))]
    fn probe(&mut self, cpu: &mut Cpu, bus: &mut HostBus) -> Probe {
        let linear = cpu.seg(SegmentReg::Cs).base.wrapping_add(cpu.eip);
        // A miss stays an architectural fetch for the interpreter.
        let Some(hit) = cpu.fetch_cache_lookup(LinearAddr(linear)) else {
            return Probe::Known(Lookup::Interpret);
        };
        let Some(slot) = self.store.find(cpu.eip, Self::facts(cpu), hit.backing.0) else {
            return Probe::Unknown(hit.backing);
        };
        let mut record = self.store.get(slot);
        // SAFETY: CodePages owns a stable cell until clear() discards all
        // records; it changes only outside native invocations.
        if unsafe { *record.version_ptr } != record.version {
            let Some(version_ptr) = self.revalidate(cpu, bus, slot, hit.backing) else {
                return Probe::Known(Lookup::Cold);
            };
            record.version_ptr = version_ptr;
        }
        if record.address == 0 {
            return Probe::Known(Lookup::Interpret);
        }
        Probe::Known(Lookup::Native(Native {
            address: record.address as usize,
            instructions: record.instructions,
            version: record.version_ptr,
        }))
    }

    // Keep the byte comparison and page promotion out of both hot probes.
    #[cfg_attr(feature = "esp32p4", inline(never))]
    #[cfg_attr(not(feature = "esp32p4"), inline(always))]
    fn revalidate(
        &mut self,
        cpu: &mut Cpu,
        bus: &mut HostBus,
        slot: usize,
        backing: BackingToken,
    ) -> Option<*const u64> {
        let record = self.store.get(slot);
        // Promotion revokes writable aliases before the bytes are
        // compared, so they cannot change again before execution.
        let (offset, version, version_ptr) = bus.jit_code_stamp(cpu, backing);
        let len = record.source_len as usize;
        // SAFETY: a native record's source is `len` bytes in the arena,
        // which is reset only together with the store.
        if record.address == 0
            || bus.jit_code_bytes(offset, len)
                != unsafe { core::slice::from_raw_parts(record.source, len) }
        {
            self.stats.invalidations += 1;
            self.store.remove(slot);
            return None;
        }
        self.store.revalidate(slot, version, version_ptr);
        self.stats.revalidations += 1;
        Some(version_ptr)
    }

    /// Classify the current EIP, admitting or compiling it when hot.
    fn lookup(&mut self, cpu: &mut Cpu, bus: &mut HostBus) -> Result<Lookup, String> {
        let backing = match self.probe(cpu, bus) {
            Probe::Known(found) => return Ok(found),
            Probe::Unknown(backing) => backing,
        };
        let linear = cpu.seg(SegmentReg::Cs).base.wrapping_add(cpu.eip);
        let facts = Self::facts(cpu);
        let heat = &mut self.heat
            [(cpu.eip ^ (cpu.eip >> 12) ^ (backing.0 as u32 >> 7)) as usize & (HEAT - 1)];
        if heat.0 != cpu.eip {
            *heat = (cpu.eip, 1);
            return Ok(Lookup::Cold);
        }
        heat.1 += 1;
        let hot = if facts & CODE16 != 0 { HOT16 } else { HOT };
        if heat.1 < hot {
            return Ok(Lookup::Cold);
        }
        *heat = (0, 0);
        // Promotion revokes writable aliases before any native execution.
        let (offset, mut version, mut version_ptr) = bus.jit_code_stamp(cpu, backing);
        let window = (4096 - (linear as usize & 4095)).min(WINDOW);
        let decoded = if facts & CODE16 != 0 {
            // Every next IP then lies inside the segment.
            let window = window.min(((facts >> 16) - cpu.eip) as usize);
            let bytes = bus.jit_code_bytes(offset, window);
            decode::block_code16(bytes, cpu.eip, BLOCK_INSTRUCTIONS)
        } else {
            let window = window.min((u32::MAX - cpu.eip) as usize + 1);
            let bytes = bus.jit_code_bytes(offset, window);
            decode::block_extended(bytes, cpu.eip, BLOCK_INSTRUCTIONS)
        };
        let mut record = Record {
            facts,
            backing: backing.0,
            version,
            version_ptr,
            address: 0,
            instructions: 0,
            source: core::ptr::null(),
            source_len: 0,
        };
        let Some(compiled) = lower::block(&decoded, facts) else {
            self.stats.unsupported_entries += 1;
            self.insert(cpu.eip, record);
            return Ok(Lookup::Interpret);
        };
        if compiled.arena_bytes() > self.arena.remaining_bytes() {
            // No native code is active; every record and watch is retired.
            self.clear(bus)?;
            (_, version, version_ptr) = bus.jit_code_stamp(cpu, backing);
        }
        let source = self.arena.stash(bus.jit_code_bytes(offset, compiled.bytes));
        let (Some(source), Some(address)) = (source, self.arena.publish(&compiled.code)) else {
            return Err("JIT block larger than the arena".into());
        };
        self.stats.compiled_blocks += 1;
        record.version = version;
        record.version_ptr = version_ptr;
        record.address = address as u32;
        record.instructions = compiled.instructions;
        record.source = source;
        record.source_len = compiled.bytes as u32;
        self.insert(cpu.eip, record);
        Ok(Lookup::Native(Native {
            address,
            instructions: compiled.instructions,
            version: version_ptr,
        }))
    }

    /// Enter the validated block for the current EIP in the dispatch table.
    fn publish(&mut self, cpu: &Cpu, block: Native) {
        let (slot, name) = self.row(cpu.eip);
        // A validated block may be reached from any chain in this context.
        let filled = &mut self.filled[usize::from(self.plane == 2 * PLANE)];
        let group = page_group(block.version);
        let old = page_group(self.pages[slot].1);
        if self.table[slot][1] == self.miss {
            filled[group].push(slot as u16);
        } else if old != group {
            let at = filled[old].iter().position(|&index| index == slot as u16);
            filled[old].swap_remove(at.expect("a filled row is listed by its page"));
            filled[group].push(slot as u16);
        }
        self.table[slot] = [name, block.address as u32];
        let linear = cpu.seg(SegmentReg::Cs).base.wrapping_add(cpu.eip);
        // The fetch-cache entry found by the lookup is still current.
        let global = cpu.fetch_translation_is_global(LinearAddr(linear));
        self.pages[slot] = (linear & !4095 | u32::from(global), block.version);
    }

    /// Whether compiled code may run at the current instruction boundary.
    fn eligible(cpu: &Cpu) -> bool {
        let limit = cpu.seg(SegmentReg::Cs).limit;
        !cpu.interrupt_shadow()
            && !cpu.halted
            && cpu.cr0 & CR0_PE != 0
            && cpu.eflags & (TF | VM) == 0
            && if cpu.code_default16() {
                limit <= 0xffff
                    && cpu.eip <= limit
                    && cpu.seg(SegmentReg::Ss).flags & SEGMENT_FLAG_DEFAULT_BIG == 0
            } else {
                limit == u32::MAX
            }
    }

    /// The shared exit already stored the eight GPRs in `cpu`.
    fn commit(&self, cpu: &mut Cpu, before: u32) {
        cpu.jit_commit_flags(self.frame.eflags());
        cpu.advance_tsc(u64::from(before - self.frame.remaining));
    }

    /// Take flags and changed segments from `cpu`.
    fn load(&mut self, cpu: &mut Cpu, bus: &HostBus) {
        cpu.begin_instruction();
        cpu.segment_override = None;
        self.frame.quiet = u32::from(bus.batch_interrupts_quiet());
        self.frame.set_eflags(cpu.effective_eflags());
        let mut changed = cpu.take_jit_changed_segments();
        // A previous engine may have consumed the CPU's change bits.
        // The frame gets its CPU pointer on the first native entry.
        if self.frame.cpu == 0 {
            changed = 0x3f;
        }
        self.frame.set_segments(cpu, changed);
    }

    /// Run a chain starting with `block`, which must fit `limit`, and continue
    /// it through single interpreted instructions while the context holds:
    /// 32-bit system and driver code mixes the two every few instructions.
    fn invoke(
        &mut self,
        cpu: &mut Cpu,
        bus: &mut HostBus,
        block: Native,
        start: u64,
        limit: u64,
    ) -> Execution {
        self.publish(cpu, block);
        let budget = limit.min(i32::MAX as u64) as u32;
        let privilege = (cpu.cpl(), cpu.eflags & IOPL);
        self.load(cpu, bus);
        self.frame.remaining = budget;
        self.frame.dispatch = self.dispatch as u32;
        self.frame.load_segment = load_segment as *const () as usize as u32;
        self.frame.popf_mask = crate::x86::interp::popfd_change_mask(cpu).unwrap_or(0);
        let mut before = budget;
        let mut address = block.address;
        let mut interpreted = 0;
        let stop = 'chain: loop {
            // A lookup below may promote a code page, which revokes write
            // rows in place; take the current view before every entry.
            let (tlb, state) = cpu.translation_cache.jit_view();
            self.frame.tlb = tlb as usize as u32;
            self.frame.tlb_state = state as u32;
            self.frame.cpu = core::ptr::from_mut(cpu) as usize as u32;
            self.frame.bus = core::ptr::from_mut(bus) as usize as u32;
            // SAFETY: the entry, dispatcher and blocks were emitted for this
            // ABI and published in the live arena; table entries name only
            // blocks validated in the current context. The frame outlives the
            // call. TLB pointers are HostBus RAM tokens whose write tags
            // exclude watched code, and the translation cache is not modified
            // during the call.
            unsafe {
                let entry: Invoke = core::mem::transmute(self.entry);
                entry(&mut *self.frame, address);
            }
            self.stats.invocations += 1;
            // An uninterrupted chain keeps its flags deferred and charges
            // the elapsed steps only when an observer can see the CPU.
            cpu.eip = if self.frame.tag == 0 {
                self.frame.eip
            } else {
                self.frame.eip & 0xffff
            };
            let exit = self.frame.exit;
            if self.frame.remaining == 0 || !matches!(exit, EXIT_BOUNDARY | EXIT_INTERPRET) {
                self.commit(cpu, before);
                break Stop::Native(exit);
            }
            // A dispatch miss resolves the target; a precise exit interprets
            // its instruction first.
            let mut interpret = exit == EXIT_INTERPRET;
            if interpret {
                self.commit(cpu, before);
                self.stats.memory_exits += 1;
            }
            loop {
                if interpret {
                    let step = start.wrapping_add(u64::from(budget - self.frame.remaining));
                    let batch = Interpreter::run_one(cpu, bus, step);
                    interpreted += batch.ran;
                    self.frame.remaining -= batch.ran as u32;
                    if !matches!(batch.stop, BatchStop::Budget) {
                        break 'chain Stop::Interpreter(batch.stop);
                    }
                    let left = u64::from(self.frame.remaining);
                    let step = start.wrapping_add(u64::from(budget) - left);
                    if left == 0
                        || !Self::eligible(cpu)
                        || (cpu.cpl(), cpu.eflags & IOPL) != privilege
                        || bus
                            .batch_attention_limit(step, left)
                            .is_none_or(|(now, _)| now < left)
                    {
                        break 'chain Stop::Boundary;
                    }
                    self.sync(cpu, bus);
                }
                let (slot, name) = self.row(cpu.eip);
                let [found, code] = self.table[slot];
                // A block returns at its own entry when the budget is too short
                // for it, so only the probe may answer a native exit.
                if interpret && found == name && code != self.miss {
                    address = code as usize;
                    break;
                }
                match self.probe(cpu, bus) {
                    Probe::Known(Lookup::Native(next))
                        if next.instructions <= self.frame.remaining =>
                    {
                        self.publish(cpu, next);
                        address = next.address;
                        self.stats.resolved += 1;
                        break;
                    }
                    other => {
                        if !interpret {
                            self.commit(cpu, before);
                        }
                        if !matches!(other, Probe::Known(Lookup::Interpret)) {
                            break 'chain Stop::Boundary;
                        }
                        interpret = true;
                    }
                }
            }
            if interpret {
                self.load(cpu, bus);
                before = self.frame.remaining;
            }
        };
        let ran = u64::from(budget - self.frame.remaining);
        self.stats.native_steps += ran - interpreted;
        self.stats.interpreted_steps += interpreted;
        Execution { ran, stop }
    }

    // Its own symbol, so `sections.ld` can place it in SRAM.
    #[inline(never)]
    pub(crate) fn run_batch(
        &mut self,
        cpu: &mut Cpu,
        bus: &mut HostBus,
        start: u64,
        budget: u64,
    ) -> Result<BatchResult, String> {
        bus.sync_ioram(cpu);
        let mut ran = 0;
        while ran < budget {
            let shadowed = cpu.interrupt_shadow();
            let eligible = Self::eligible(cpu);
            let (limit, attention) = bus
                .batch_attention_limit(start.wrapping_add(ran), budget - ran)
                .unwrap_or((1, false));
            let mut cold = false;
            if eligible {
                match self.lookup(cpu, bus)? {
                    Lookup::Native(block) if u64::from(block.instructions) <= limit => {
                        // The index checks its own versions. Only a native
                        // chain can observe published table entries.
                        self.sync(cpu, bus);
                        let step = start.wrapping_add(ran);
                        let Execution {
                            ran: executed,
                            stop,
                        } = self.invoke(cpu, bus, block, step, limit);
                        ran += executed;
                        let exit = match stop {
                            Stop::Native(exit) => exit,
                            Stop::Interpreter(stop) => return Ok(BatchResult { ran, stop }),
                            Stop::Boundary => EXIT_BOUNDARY,
                        };
                        let control = matches!(exit, EXIT_ATTENTION | EXIT_SHADOW);
                        // Establish STI's shadow before Machine can observe IRQs.
                        // Quiet control exits can stay in this batch; the shared
                        // helper also clears jit_commit_flags' IF-rise attention.
                        if exit == EXIT_SHADOW {
                            cpu.inhibit_maskable_interrupts();
                        }
                        if control
                            && crate::x86::interp::continue_after_interrupt_shadow(
                                cpu,
                                bus,
                                executed < limit,
                            )
                        {
                            continue;
                        }
                        if control || (executed == limit && attention) {
                            return Ok(BatchResult {
                                ran,
                                stop: BatchStop::Attention {
                                    instruction_step: start.wrapping_add(ran).wrapping_sub(1),
                                    was_interruptible: false,
                                },
                            });
                        }
                        continue;
                    }
                    Lookup::Native(_) | Lookup::Interpret => (),
                    Lookup::Cold => cold = true,
                }
            }
            let mut batch = if cold {
                // P4 spends more time looking up cold Windows blocks than it
                // saves by compiling them earlier, especially in 16-bit code.
                let (batch32, batch16) = if cfg!(feature = "esp32p4") {
                    (48, 128)
                } else {
                    (16, 64)
                };
                let batch = if cpu.code_default16() {
                    batch16
                } else {
                    batch32
                };
                Interpreter::run_batch(cpu, bus, start.wrapping_add(ran), (budget - ran).min(batch))
            } else if eligible || shadowed {
                Interpreter::run_one(cpu, bus, start.wrapping_add(ran))
            } else {
                Interpreter::run_batch(cpu, bus, start.wrapping_add(ran), budget - ran)
            };
            if shadowed && limit > 1 && matches!(batch.stop, BatchStop::Budget) {
                // The shadow expired; let the machine observe pending interrupts.
                batch.stop = BatchStop::Attention {
                    instruction_step: start.wrapping_add(ran),
                    was_interruptible: false,
                };
            }
            ran += batch.ran;
            self.stats.interpreted_steps += batch.ran;
            if !matches!(batch.stop, BatchStop::Budget) {
                return Ok(BatchResult {
                    ran,
                    stop: batch.stop,
                });
            }
        }
        Ok(BatchResult {
            ran,
            stop: BatchStop::Budget,
        })
    }
}
