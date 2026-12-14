//! ARMv6K block dispatch for the shared Machine.
//!
//! A block is keyed by its EIP, the backing byte from the current execute
//! translation and the flat-segment facts it was compiled under. It may run
//! while that translation exists and its CodePages version is unchanged; the
//! interpreter's fetch path owns every page walk and fetch fault. After a
//! version change the page is watched again, which revokes writable aliases,
//! and the block is kept if its own source bytes are unchanged: code and data
//! often share pages in firmware and drivers. The code arena, source bytes
//! and block index are reclaimed together when any one fills.
//!
//! Cold PM32 batches follow untaken Jcc within a page. Taken branches,
//! other control transfers, page crossings, events and the block length
//! limit return to dispatch. A PM32 entry qualifies at HOT visits. For Win16, a
//! cold or unsupported entry runs up to 128 interpreter steps or an earlier
//! machine event. Three sampled visits qualify a Win16 entry for compilation.
//!
//! Blocks chain through a native table of [eip, code] pairs, one plane per
//! privilege so supervisor-only code is never reached from CPL 3. An entry is
//! inserted only after a full lookup succeeds. Hot unsupported Win16 targets
//! can also return directly to the interpreter through that table. Native code cannot
//! change mappings, CPL, CS, segment facts or watched code, so the table stays
//! valid for a whole invocation; before each invocation the runtime clears it
//! after any fact, CS base or global mapping change, drops non-global entries
//! after a non-global flush, and an INVLPG range's or a retired page's entries.
//!
//! Each block reserves its length from the invocation budget, which ends at
//! the next machine event; a precise exit hands its instruction to the
//! interpreter.

use super::code::Arena;
use super::compile::{self, CODE16, EXIT_INTERPRET, Frame, STACK_FACT, TABLE_BITS};
use crate::machine::HostBus;
#[cfg(feature = "jit-arm32-pm16")]
use crate::x86::cpu::SEGMENT_FLAG_DEFAULT_BIG;
use crate::x86::cpu::{CR0_PE, SegmentReg};
use crate::x86::jit::decode;
use crate::x86::{BatchResult, BatchStop, Bus, Cpu, Interpreter, LinearAddr};
use alloc::{boxed::Box, format, string::String, vec::Vec};
use core::hash::{BuildHasherDefault, Hasher};
#[cfg(not(target_os = "linux"))]
use hashbrown::HashMap;
#[cfg(target_os = "linux")]
use std::collections::HashMap;

// A 16 MiB arena can use the full 7/8 load of a 65,536-bucket hashbrown table.
const EXTENDED_RECORDS: usize = 57_344;
const HEAT: usize = 4096;
pub(crate) const HOT: u8 = 16;
// A cold Win16 entry is sampled after a shared interpreter slice. Several
// such visits already represent substantially more execution than single steps.
const PM16_COLD_STEPS: u64 = 128;
const BLOCK_INSTRUCTIONS: usize = 32;
const WINDOW: usize = 480;
const TF: u32 = 1 << 8;
const VM: u32 = 1 << 17;
/// DS/ES/SS flat read and write proofs, plus the 32-bit stack proof.
const FACTS: u32 = 0b1101 | 0b1101 << 8 | STACK_FACT;
const PLANE: usize = 1 << TABLE_BITS;

/// Guest EIP, segment facts and the ARM host backing address.
type Key = (u32, u32, u32);

#[cfg(feature = "jit-arm32-pm16")]
extern "C" fn vga_byte(frame: &Frame, linear: u32, value: u32, exchange: u32) -> u32 {
    // The invocation owns both objects until native code returns. Only
    // control state, the resident page tables and the device are accessed.
    let (cpu, bus) = unsafe {
        (
            &*(frame.cpu as *const Cpu),
            &mut *(frame.bus as *mut HostBus),
        )
    };
    let Some(phys) = crate::x86::mmu::resident_write_phys(cpu, bus, LinearAddr(linear)) else {
        return 256;
    };
    if exchange != 0 {
        return bus
            .vga_exchange_byte(phys, value as u8)
            .map_or(256, u32::from);
    }
    // In the legacy VGA aperture the only device write grant is VGA. The
    // scalar bus write applies the current mode, masks and existing latches.
    if !crate::devices::PcVga::contains_legacy(phys.0) || !bus.device_write_width_supported(phys, 1)
    {
        return 256;
    }
    bus.write_phys_u8(phys, value as u8)
        .expect("qualified VGA byte write");
    0
}

/// The entry key consists of three ARM words.
#[derive(Default)]
struct KeyHasher(u32);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        u64::from(self.0)
    }

    fn write_u32(&mut self, value: u32) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x9e37_79b9);
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u32(u32::from(byte));
        }
    }
}

struct Entry {
    version: u64,
    version_ptr: *const u64,
    /// Native code, or 0 when the first instruction needs the interpreter.
    address: usize,
    // Bounded by BLOCK_INSTRUCTIONS and WINDOW respectively.
    instructions: u16,
    source_len: u16,
    source_start: u32,
    #[cfg(feature = "jit-profile")]
    opcode: u16,
}

#[derive(Debug, Default)]
pub struct Stats {
    pub native_steps: u64,
    #[cfg(feature = "jit-arm32-pm16")]
    pub native_pm16_steps: u64,
    #[cfg(feature = "jit-arm32-pm16")]
    pub pm16_resumes: u64,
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
    #[cfg(all(feature = "jit-profile", target_os = "linux"))]
    pub compile_nanoseconds: u128,
}

/// What the whole dispatch table was filled under.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Context {
    global: u64,
    facts: u32,
    cs_base: u32,
}

/// Each bit describes one of 32 consecutive slots. A non-global flush
/// can skip groups of global code without consulting individual pages.
#[derive(Clone, Copy, Default)]
struct DispatchRows {
    occupied: u32,
    non_global: u32,
}

pub struct Engine {
    #[cfg(feature = "jit-arm32-pm16")]
    pub(crate) pm16: bool,
    arena: Arena,
    entry: usize,
    dispatch: usize,
    guard_exit: u32,
    miss: u32,
    #[cfg(feature = "jit-arm32-pm16")]
    interpret: u32,
    shared_words: usize,
    // Entries store offsets. Only a whole cache reset reuses the bytes.
    sources: Vec<u8>,
    blocks: HashMap<Key, Entry, BuildHasherDefault<KeyHasher>>,
    /// Visits of not yet admitted entries: (EIP, count), direct-mapped.
    heat: Box<[(u32, u8)]>,
    /// Two planes (supervisor, user) of [eip, code] pairs.
    table: Box<[[u32; 2]]>,
    rows: Box<[DispatchRows]>,
    /// Linear page with the block length in its low six bits, and version cell.
    pages: Box<[(u32, *const u64)]>,
    context: Option<Context>,
    mapping: u64,
    code: u64,
    pub stats: Stats,
    /// Interpreted entries by opcode; see `profile_key`.
    #[cfg(feature = "jit-profile")]
    unsupported: Box<[u64; 2048]>,
    #[cfg(all(feature = "jit-capacity", target_os = "linux"))]
    corpus: Option<std::fs::File>,
}

/// A valid native block.
#[derive(Clone, Copy)]
struct Native {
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

/// Generated entry: saves AAPCS callee registers, loads guest GPRs from the
/// frame and jumps to the block. The chain returns to the caller itself.
type Invoke = unsafe extern "C" fn(*mut Frame, usize);

impl Engine {
    pub fn new() -> Result<Self, String> {
        #[cfg(all(target_os = "horizon", feature = "3ds-frontend"))]
        let mib = crate::horizon::launch_jit_mib();
        #[cfg(not(all(target_os = "horizon", feature = "3ds-frontend")))]
        let mib = 4;
        Self::with_capacity(mib << 20)
    }

    #[cfg(all(target_os = "horizon", feature = "3ds-frontend"))]
    pub(crate) fn capacity_mib(&self) -> usize {
        self.arena.capacity_mib()
    }

    pub(crate) fn with_capacity(bytes: usize) -> Result<Self, String> {
        let mut arena = Arena::new(bytes)?;
        let mut blocks = HashMap::default();
        if arena.capacity_mib() == 16 {
            blocks
                .try_reserve(EXTENDED_RECORDS)
                .map_err(|_| "ARM11 JIT block index allocation failed")?;
        }
        // Windows 2000 used about one guest byte per 16 emitted bytes.
        // Allow twice that ratio and always fit one full decode window.
        let mut sources = Vec::new();
        sources
            .try_reserve_exact((bytes / 8).max(WINDOW))
            .map_err(|_| "ARM11 JIT source allocation failed")?;
        let shared = compile::shared();
        let entry = arena.publish(&shared.words)?.ok_or("JIT arena too small")?;
        let miss = (entry + shared.miss * 4) as u32;
        Ok(Self {
            #[cfg(feature = "jit-arm32-pm16")]
            pm16: true,
            arena,
            entry,
            dispatch: entry + shared.dispatch * 4,
            guard_exit: (entry + shared.guard_exit * 4) as u32,
            miss,
            #[cfg(feature = "jit-arm32-pm16")]
            interpret: (entry + shared.interpret * 4) as u32,
            shared_words: shared.words.len(),
            sources,
            blocks,
            heat: alloc::vec![(0, 0); HEAT].into_boxed_slice(),
            table: alloc::vec![[0, miss]; 2 * PLANE].into_boxed_slice(),
            rows: alloc::vec![DispatchRows::default(); 2 * PLANE / 32].into_boxed_slice(),
            pages: alloc::vec![(0, core::ptr::null()); 2 * PLANE].into_boxed_slice(),
            context: None,
            mapping: 0,
            code: 0,
            stats: Stats::default(),
            #[cfg(feature = "jit-profile")]
            unsupported: Box::new([0; 2048]),
            #[cfg(all(feature = "jit-capacity", target_os = "linux"))]
            corpus: std::env::var_os("R86_JIT_CORPUS")
                .map(|path| {
                    use std::os::unix::fs::OpenOptionsExt;
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(path)
                })
                .transpose()
                .map_err(|err| format!("create R86_JIT_CORPUS: {err}"))?,
        })
    }

    fn block_limit(&self) -> usize {
        if self.arena.capacity_mib() == 16 {
            // Removing stale translations can leave tombstones. Reclaim
            // before another insert could grow the reserved table.
            self.blocks.capacity().min(EXTENDED_RECORDS)
        } else {
            16_384
        }
    }

    pub(crate) fn clear(&mut self, bus: &mut HostBus) -> Result<(), String> {
        self.blocks.clear();
        self.sources.clear();
        self.flush_table(false);
        self.arena.reset(self.shared_words);
        // No block can observe an old version after this point.
        bus.jit_release_code_pages();
        self.stats.arena_clears += 1;
        Ok(())
    }

    #[inline]
    fn flush_table(&mut self, keep_global: bool) {
        for (rows, table) in self.rows.iter_mut().zip(self.table.chunks_exact_mut(32)) {
            let mut bits = if keep_global {
                rows.non_global
            } else {
                rows.occupied
            };
            if bits == 0 {
                continue;
            }
            rows.occupied &= !bits;
            rows.non_global = 0;
            while bits != 0 {
                table[bits.trailing_zeros() as usize] = [0, self.miss];
                bits &= bits - 1;
            }
        }
        if keep_global {
            self.stats.table_retirements += 1;
        } else {
            self.stats.table_clears += 1;
        }
    }

    pub fn report(&self) -> String {
        #[allow(unused_mut)]
        let mut report = format!(
            "arm32 jit: {:?}, {} blocks, code {} KiB\n",
            self.stats,
            self.blocks.len(),
            self.arena.used_bytes() / 1024
        );
        #[cfg(feature = "jit-profile")]
        {
            let mut top: Vec<_> = (0..2048).filter(|&i| self.unsupported[i] != 0).collect();
            top.sort_by_key(|&i| core::cmp::Reverse(self.unsupported[i]));
            for i in top.into_iter().take(32) {
                report += &format!(
                    "interpreted entry {}: {}\n",
                    profile_name(i as u16),
                    self.unsupported[i]
                );
            }
        }
        report
    }

    fn facts(cpu: &Cpu) -> u32 {
        if cfg!(feature = "jit-arm32-pm16") && cpu.code_default16() {
            // Eligible CS limits fit in 16 bits. Bounds qualify both the
            // compiled bytes and direct branch targets, including cached hits.
            return CODE16 | (cpu.seg(SegmentReg::Cs).limit << 16);
        }
        let (flat, flat_write) = cpu.jit_segment_masks();
        (flat | flat_write << 8) & FACTS
    }

    /// Remove the table entries that `retire` selects by page and version.
    fn retire_table(&mut self, retire: impl Fn(u32, *const u64) -> bool) {
        for ((rows, table), pages) in self
            .rows
            .iter_mut()
            .zip(self.table.chunks_exact_mut(32))
            .zip(self.pages.chunks_exact(32))
        {
            let mut bits = rows.occupied;
            while bits != 0 {
                let i = bits.trailing_zeros() as usize;
                let (page, version) = pages[i];
                if retire(page, version) {
                    table[i] = [0, self.miss];
                    let keep = !(1 << i);
                    rows.occupied &= keep;
                    rows.non_global &= keep;
                }
                bits &= bits - 1;
            }
        }
        self.stats.table_retirements += 1;
    }

    /// Retire every table entry whose qualification may have changed.
    /// A non-global flush (CR3 reload with PGE) keeps global code, INVLPG
    /// removes only its range, and a single retired page only its own blocks;
    /// blocks never cross a page.
    fn sync(&mut self, cpu: &mut Cpu, bus: &HostBus, facts: u32) {
        let context = Context {
            global: cpu.jit_global_epoch(),
            facts,
            cs_base: cpu.seg(SegmentReg::Cs).base,
        };
        let code = bus.jit_code_epoch();
        let mapping = cpu.jit_mapping_epoch();
        let invalidated = cpu.take_jit_invalidated_range();
        if self.code == code
            && self.mapping == mapping
            && self.context == Some(context)
            && invalidated.is_none()
        {
            return;
        }
        self.sync_changed(bus, context, code, mapping, invalidated);
    }

    #[cold]
    fn sync_changed(
        &mut self,
        bus: &HostBus,
        context: Context,
        code: u64,
        mapping: u64,
        invalidated: Option<(u32, u32)>,
    ) {
        if code != self.code {
            match bus.jit_single_retired_version(self.code) {
                Some(version) => self.retire_table(|_, page| page == version),
                None => self.flush_table(false),
            }
            self.code = code;
        }
        if self.context != Some(context) {
            self.flush_table(false);
            self.context = Some(context);
        } else {
            if self.mapping != mapping {
                self.flush_table(true);
            }
            if let Some((base, mask)) = invalidated {
                self.retire_table(|page, _| page & mask == base);
            }
        }
        self.mapping = mapping;
    }

    /// Classify the current EIP, admitting or compiling it when hot.
    fn lookup(&mut self, cpu: &mut Cpu, bus: &mut HostBus, facts: u32) -> Result<Lookup, String> {
        let slot = usize::from(cpu.cpl() == 3) * PLANE + compile::table_slot(cpu.eip);
        let candidate = self.table[slot];
        let row = if candidate[0] == cpu.eip && candidate[1] != self.miss {
            // Native chaining may use any row. Process accumulated invalidations
            // before consuming this row, then re-read it in case it was retired.
            self.sync(cpu, bus, facts);
            let [ip, address] = self.table[slot];
            (ip == cpu.eip && address != self.miss).then_some((address, self.pages[slot]))
        } else {
            None
        };
        #[cfg(feature = "jit-arm32-pm16")]
        if cpu.code_default16()
            && let Some((address, page)) = row
        {
            return Ok(if address == self.interpret {
                Lookup::Interpret
            } else {
                Lookup::Native(Native {
                    address: address as usize,
                    instructions: page.0 & 63,
                    version: page.1,
                })
            });
        }
        let linear = cpu.seg(SegmentReg::Cs).base.wrapping_add(cpu.eip);
        let Some(hit) = cpu.fetch_cache_lookup(LinearAddr(linear)) else {
            return Ok(Lookup::Interpret);
        };
        // PM32 requires the current execute translation to name the backing
        // page qualified by the dispatch table, including after fetch eviction.
        if let Some((address, page)) = row
            && bus.jit_matches_code_page(hit.backing, page.1)
        {
            return Ok(Lookup::Native(Native {
                address: address as usize,
                instructions: page.0 & 63,
                version: page.1,
            }));
        }
        let key = (cpu.eip, facts, hit.backing.0 as u32);
        if let Some(entry) = self.blocks.get_mut(&key) {
            // SAFETY: CodePages owns a stable cell until clear() discards all
            // entries; it changes only outside native invocations.
            if unsafe { *entry.version_ptr } != entry.version {
                // Promotion revokes writable aliases before the bytes are
                // compared, so they cannot change again before execution.
                let (offset, version, version_ptr) = bus.jit_code_stamp(cpu, hit.backing);
                let start = entry.source_start as usize;
                let len = usize::from(entry.source_len);
                if entry.address == 0
                    || bus.jit_code_bytes(offset, len) != &self.sources[start..start + len]
                {
                    self.stats.invalidations += 1;
                    self.blocks.remove(&key);
                    return Ok(Lookup::Cold);
                }
                entry.version = version;
                entry.version_ptr = version_ptr;
                self.stats.revalidations += 1;
            }
            #[cfg(feature = "jit-profile")]
            if entry.address == 0 {
                self.unsupported[usize::from(entry.opcode)] += 1;
            }
            return Ok(if entry.address == 0 {
                #[cfg(all(feature = "jit-arm32-pm16", not(feature = "jit-profile")))]
                if cpu.code_default16() {
                    let version = entry.version_ptr;
                    self.sync(cpu, bus, facts);
                    self.remember(cpu, self.interpret, 0, version);
                }
                Lookup::Interpret
            } else {
                let block = Native {
                    address: entry.address,
                    instructions: u32::from(entry.instructions),
                    version: entry.version_ptr,
                };
                self.sync(cpu, bus, facts);
                Lookup::Native(block)
            });
        }
        let heat = &mut self.heat
            [(cpu.eip ^ (cpu.eip >> 12) ^ (hit.backing.0 as u32 >> 7)) as usize & (HEAT - 1)];
        if heat.0 != cpu.eip {
            // Retain part of a PM32 visit count across an isolated collision.
            // Repeated collisions release the slot after at most four misses.
            if heat.1 > 1 && !cpu.code_default16() {
                heat.1 >>= 1;
                return Ok(Lookup::Cold);
            }
            *heat = (cpu.eip, 1);
            return Ok(Lookup::Cold);
        }
        heat.1 += 1;
        let threshold = if cfg!(feature = "jit-arm32-pm16") && cpu.code_default16() {
            3
        } else {
            HOT
        };
        if heat.1 < threshold {
            return Ok(Lookup::Cold);
        }
        *heat = (0, 0);
        if self.blocks.len() >= self.block_limit() {
            #[cfg(feature = "jit-capacity")]
            self.log_capacity("records");
            self.clear(bus)?;
        }
        #[cfg(all(feature = "jit-profile", target_os = "linux"))]
        let compilation_start = std::time::Instant::now();
        // Promotion revokes writable aliases before any native execution.
        let (offset, mut version, mut version_ptr) = bus.jit_code_stamp(cpu, hit.backing);
        let last = cpu.seg(SegmentReg::Cs).limit;
        let window = (4096 - (linear as usize & 4095))
            .min(WINDOW)
            .min((last - cpu.eip).saturating_add(1) as usize);
        let bytes = bus.jit_code_bytes(offset, window);
        let decoded = if cfg!(feature = "jit-arm32-pm16") && facts & CODE16 != 0 {
            decode::block_arm_code16(bytes, cpu.eip, BLOCK_INSTRUCTIONS)
        } else {
            decode::block_arm(bytes, cpu.eip, BLOCK_INSTRUCTIONS)
        };
        #[cfg(feature = "jit-profile")]
        let opcode = profile_key(bytes);
        let Some(compiled) = compile::block(&decoded, facts) else {
            self.stats.unsupported_entries += 1;
            self.blocks.insert(
                key,
                Entry {
                    version,
                    version_ptr,
                    address: 0,
                    instructions: 0,
                    source_len: 0,
                    source_start: 0,
                    #[cfg(feature = "jit-profile")]
                    opcode,
                },
            );
            return Ok(Lookup::Interpret);
        };
        let source_full = compiled.bytes > self.sources.capacity() - self.sources.len();
        let published = if source_full {
            None
        } else {
            self.arena.publish(&compiled.words)?
        };
        let address = match published {
            Some(address) => address,
            None => {
                // No native code is active; every entry and watch is retired.
                #[cfg(feature = "jit-capacity")]
                self.log_capacity(if source_full { "source" } else { "code" });
                self.clear(bus)?;
                (_, version, version_ptr) = bus.jit_code_stamp(cpu, hit.backing);
                self.arena
                    .publish(&compiled.words)?
                    .ok_or("JIT block larger than the arena")?
            }
        };
        self.stats.compiled_blocks += 1;
        #[cfg(all(feature = "jit-profile", target_os = "linux"))]
        {
            self.stats.compile_nanoseconds += compilation_start.elapsed().as_nanos();
        }
        // Only guest source is saved. All emitters can use the same flat
        // segment proofs. The backing offset is relative to guest RAM.
        #[cfg(all(feature = "jit-capacity", target_os = "linux"))]
        if facts == FACTS
            && cpu.seg(SegmentReg::Cs).base == 0
            && let Some(file) = &mut self.corpus
        {
            use core::fmt::Write as _;
            use std::io::Write as _;
            let mut line = format!("{:08x} {offset:08x} {} ", cpu.eip, compiled.words.len() * 4);
            for b in bus.jit_code_bytes(offset, compiled.bytes) {
                write!(line, "{b:02x}").unwrap();
            }
            line.push('\n');
            file.write_all(line.as_bytes())
                .map_err(|err| format!("write R86_JIT_CORPUS: {err}"))?;
        }
        let source_start = self.sources.len() as u32;
        self.sources
            .extend_from_slice(bus.jit_code_bytes(offset, compiled.bytes));
        self.blocks.insert(
            key,
            Entry {
                version,
                version_ptr,
                address,
                instructions: compiled.instructions as u16,
                source_start,
                source_len: compiled.bytes as u16,
                #[cfg(feature = "jit-profile")]
                opcode,
            },
        );
        self.sync(cpu, bus, facts);
        Ok(Lookup::Native(Native {
            address,
            instructions: compiled.instructions,
            version: version_ptr,
        }))
    }

    #[cfg(feature = "jit-capacity")]
    fn log_capacity(&self, cause: &str) {
        eprintln!(
            "jit-capacity a32 {cause} bytes={} records={} compiled_total={}",
            self.arena.used_bytes(),
            self.blocks.len(),
            self.stats.compiled_blocks
        );
    }

    fn remember(&mut self, cpu: &Cpu, address: u32, instructions: u32, version: *const u64) {
        let slot = usize::from(cpu.cpl() == 3) * PLANE + compile::table_slot(cpu.eip);
        // A validated block may be reached from any chain in this context.
        if cfg!(feature = "jit-arm32-pm16")
            && cpu.code_default16()
            && self.table[slot] == [cpu.eip, address]
        {
            return;
        }
        self.table[slot] = [cpu.eip, address];
        let linear = cpu.seg(SegmentReg::Cs).base.wrapping_add(cpu.eip);
        // The fetch-cache entry found by lookup is still current.
        let global = cpu.fetch_translation_is_global(LinearAddr(linear));
        let rows = &mut self.rows[slot / 32];
        let bit = 1 << (slot % 32);
        rows.occupied |= bit;
        if global {
            rows.non_global &= !bit;
        } else {
            rows.non_global |= bit;
        }
        self.pages[slot] = (linear & !4095 | instructions, version);
    }

    fn invoke(
        &mut self,
        cpu: &mut Cpu,
        bus: &mut HostBus,
        block: Native,
        start: u64,
        limit: u64,
        attention: bool,
    ) -> Option<(BatchResult, u32)> {
        let Native {
            address,
            instructions,
            version,
        } = block;
        if u64::from(instructions) > limit {
            return None;
        }
        self.remember(cpu, address as u32, instructions, version);
        let plane = usize::from(cpu.cpl() == 3) * PLANE;
        cpu.begin_instruction();
        cpu.segment_override = None;
        let budget = limit.min(u64::from(u32::MAX)) as u32;
        let mut frame = Frame {
            regs: cpu.regs,
            eip: cpu.eip,
            remaining: budget,
            table: self.table[plane..].as_ptr() as usize as u32,
            dispatch: self.dispatch as u32,
            boundary: self.miss,
            guard_exit: self.guard_exit,
            popf_mask: crate::x86::interp::popfd_change_mask(cpu).unwrap_or(0),
            interrupts_quiet: u32::from(bus.batch_interrupts_quiet()),
            ..Frame::default()
        };
        frame.set_eflags(cpu.effective_eflags());
        let (tlb, state) = cpu.translation_cache.jit_view();
        frame.tlb = tlb as usize as u32;
        frame.tlb_state = state as u32;
        let (bases, limits, based, based_write) = cpu.jit_based_segments();
        let fs_gs = |mask: u32| (mask >> SegmentReg::Fs as u32) & 3;
        frame.based = fs_gs(based) | fs_gs(based_write) << 2;
        frame.bases = bases;
        frame.limits = limits;
        self.stats.invocations += 1;
        #[allow(unused_mut)]
        let (mut entry_address, mut accounted) = (address, 0u64);
        loop {
            #[cfg(feature = "jit-arm32-pm16")]
            {
                frame.pm16_segments = cpu.arm_pm16_segments.as_ptr() as usize as u32;
                frame.vga_byte = vga_byte as *const () as usize as u32;
                frame.cpu = core::ptr::from_ref(&*cpu) as usize as u32;
                frame.bus = core::ptr::from_mut(&mut *bus) as usize as u32;
            }
            // The frame, code and table are live throughout this call. RAM
            // write tags exclude watched code. The checks below qualify the
            // continuation after an interpreted instruction.
            unsafe {
                let entry: Invoke = core::mem::transmute(self.entry);
                entry(&mut frame, entry_address);
            }
            let ran = u64::from(budget - frame.remaining);
            let native = ran - accounted;
            cpu.regs = frame.regs;
            cpu.eip = frame.eip;
            cpu.jit_commit_flags(frame.eflags());
            cpu.advance_tsc(native);
            self.stats.native_steps += native;
            #[cfg(feature = "jit-arm32-pm16")]
            if cpu.code_default16() {
                self.stats.native_pm16_steps += native;
            }
            #[cfg(feature = "jit-arm32-pm16")]
            if matches!(frame.exit, compile::EXIT_RESUME | compile::EXIT_STRING) {
                let code = bus.jit_code_epoch();
                let mapping = cpu.jit_mapping_epoch();
                let next_eip = cpu.eip.wrapping_add(frame.resume_info >> 8);
                let suffix = frame.resume_info & 0xff;
                let step = start.wrapping_add(ran);
                self.stats.memory_exits += 1;
                let one = if frame.exit == compile::EXIT_STRING {
                    Interpreter::run_single_string16(cpu, bus, step, next_eip, frame.string_control)
                } else {
                    Interpreter::run_one(cpu, bus, step)
                };
                self.stats.interpreted_steps += one.ran;
                let total = ran + one.ran;
                let result = BatchResult {
                    ran: total,
                    stop: one.stop,
                };
                bus.sync_ioram(cpu);
                if !matches!(one.stop, BatchStop::Budget)
                    || cpu.eip != next_eip
                    || bus.jit_code_epoch() != code
                    || cpu.jit_mapping_epoch() != mapping
                {
                    return Some((result, compile::EXIT_BOUNDARY));
                }
                let left = u64::from(budget) - total;
                if left == 0
                    || left < u64::from(suffix)
                    || bus
                        .batch_attention_limit(start.wrapping_add(total), left)
                        .unwrap_or((1, false))
                        != (left, attention)
                {
                    return Some((result, compile::EXIT_BOUNDARY));
                }
                // The original block reserved its complete suffix; the miss
                // refunded it. Charge it again before entering after the miss.
                // Only straight-line instructions with stable segment facts resume.
                cpu.begin_instruction();
                cpu.segment_override = None;
                frame.regs = cpu.regs;
                frame.set_eflags(cpu.effective_eflags());
                frame.remaining = left as u32 - suffix;
                let (tlb, state) = cpu.translation_cache.jit_view();
                frame.tlb = tlb as usize as u32;
                frame.tlb_state = state as u32;
                entry_address = frame.resume as usize;
                accounted = total;
                self.stats.pm16_resumes += 1;
                continue;
            }
            #[cfg(not(feature = "jit-arm32-pm16"))]
            let _ = (&bus, start, attention);
            return Some((
                BatchResult {
                    ran,
                    stop: BatchStop::Budget,
                },
                frame.exit,
            ));
        }
    }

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
            let cs = cpu.seg(SegmentReg::Cs);
            #[cfg(feature = "jit-arm32-pm16")]
            let pm16 = self.pm16
                && cpu.code_default16()
                && cs.limit <= 0xffff
                && cpu.eip <= cs.limit
                && cpu.seg(SegmentReg::Ss).flags & SEGMENT_FLAG_DEFAULT_BIG == 0;
            #[cfg(not(feature = "jit-arm32-pm16"))]
            let pm16 = false;
            let eligible = !shadowed
                && !cpu.halted
                && cpu.cr0 & CR0_PE != 0
                && (pm16 || (!cpu.code_default16() && cs.limit == u32::MAX))
                && cpu.eflags & (TF | VM) == 0;
            let mut cold = false;
            let mut sample = false;
            if eligible {
                let facts = Self::facts(cpu);
                let native = match self.lookup(cpu, bus, facts)? {
                    Lookup::Native(block) => {
                        let (limit, attention) = bus
                            .batch_attention_limit(start.wrapping_add(ran), budget - ran)
                            .unwrap_or((1, false));
                        self.invoke(cpu, bus, block, start.wrapping_add(ran), limit, attention)
                            .map(|(execution, exit)| (execution, exit, limit, attention))
                    }
                    Lookup::Interpret => {
                        sample = pm16;
                        None
                    }
                    Lookup::Cold => {
                        cold = !pm16;
                        sample = pm16;
                        None
                    }
                };
                if let Some((execution, exit, limit, attention)) = native {
                    let executed = execution.ran;
                    ran += executed;
                    if !matches!(execution.stop, BatchStop::Budget) {
                        return Ok(BatchResult {
                            ran,
                            stop: execution.stop,
                        });
                    }
                    if executed != 0 {
                        bus.begin_instruction(
                            start.wrapping_add(ran).wrapping_sub(1),
                            cpu.tsc().wrapping_sub(1),
                        );
                    }
                    let sti = matches!(exit, compile::EXIT_STI | compile::EXIT_STI_SHADOW);
                    if exit == compile::EXIT_STI_SHADOW {
                        cpu.inhibit_maskable_interrupts();
                    }
                    if sti
                        && crate::x86::interp::continue_after_interrupt_shadow(
                            cpu,
                            bus,
                            executed < limit,
                        )
                    {
                        continue;
                    }
                    if sti || (executed == limit && attention) {
                        return Ok(BatchResult {
                            ran,
                            stop: BatchStop::Attention {
                                instruction_step: start.wrapping_add(ran).wrapping_sub(1),
                                was_interruptible: false,
                            },
                        });
                    }
                    if executed == limit || exit == compile::EXIT_BOUNDARY {
                        continue;
                    }
                    self.stats.memory_exits += u64::from(exit == EXIT_INTERPRET);
                    sample = pm16 && exit == compile::EXIT_UNSUPPORTED;
                }
            }
            let batch = if cold {
                Interpreter::run_cold(
                    cpu,
                    bus,
                    start.wrapping_add(ran),
                    (budget - ran).min(BLOCK_INSTRUCTIONS as u64),
                )
            } else if sample {
                Interpreter::run_batch(
                    cpu,
                    bus,
                    start.wrapping_add(ran),
                    (budget - ran).min(PM16_COLD_STEPS),
                )
            } else if eligible || shadowed {
                Interpreter::run_one(cpu, bus, start.wrapping_add(ran))
            } else {
                Interpreter::run_batch(cpu, bus, start.wrapping_add(ran), budget - ran)
            };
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

/// Profile bucket of an entry's first instruction: the opcode after prefixes
/// (0x100 + second byte for 0F), ModRM reg and form for common groups at
/// 0x200, and 0x400 for an operand-size prefix.
#[cfg(feature = "jit-profile")]
fn profile_key(bytes: &[u8]) -> u16 {
    let bytes = &bytes[..bytes.len().min(15)];
    let at = bytes
        .iter()
        .position(|b| {
            !matches!(
                b,
                0x26 | 0x2e | 0x36 | 0x3e | 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3
            )
        })
        .unwrap_or(0);
    let narrow = if bytes[..at].contains(&0x66) {
        0x400
    } else {
        0
    };
    let byte = |i: usize| u16::from(*bytes.get(i).unwrap_or(&0));
    let (opcode, modrm) = match byte(at) {
        0x0f => (0x100 | byte(at + 1), byte(at + 2)),
        first => (first, byte(at + 1)),
    };
    let group = [
        0xc0, 0xc1, 0xd0, 0xd1, 0xd2, 0xd3, 0xf6, 0xf7, 0xfe, 0xff, 0x1ba,
    ]
    .iter()
    .position(|&op| op == opcode);
    narrow
        | match group {
            Some(group) => {
                0x200 + group as u16 * 16 + (modrm >> 3 & 7) + if modrm >= 0xc0 { 8 } else { 0 }
            }
            None => opcode,
        }
}

#[cfg(feature = "jit-profile")]
fn profile_name(key: u16) -> String {
    let prefix = if key & 0x400 != 0 { "66 " } else { "" };
    let key = key & 0x3ff;
    if key >= 0x200 {
        let group = usize::from(key - 0x200) / 16;
        let op = [
            0xc0, 0xc1, 0xd0, 0xd1, 0xd2, 0xd3, 0xf6, 0xf7, 0xfe, 0xff, 0x1ba,
        ][group];
        let form = if key & 8 != 0 { "reg" } else { "mem" };
        let name = if op >= 0x100 {
            format!("0f {:02x}", op & 0xff)
        } else {
            format!("{op:02x}")
        };
        format!("{prefix}{name} /{} {form}", key & 7)
    } else if key >= 0x100 {
        format!("{prefix}0f {:02x}", key & 0xff)
    } else {
        format!("{prefix}{key:02x}")
    }
}
