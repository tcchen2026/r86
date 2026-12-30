//! Resident bank-1 execution. The shared interpreter owns all x86 fault delivery,
//! page walks with A/D writes, devices and unsupported instructions. Refills use
//! its side-effect-free RAM proofs; they do not export resident registers.
//!
//! Reuse requires the same EIP, CS base, CS limit, backing and page version.
//! Jumps and the guest return stack lease those proofs for one context. A CR3
//! change or watched write revokes that lease. An isolated CPL switch drops
//! the return stack and selects jump entries for the new CPL. Only arena
//! exhaustion or machine reset discards the actual compiled code.
use super::{
    cache::{BLOCK_INSTRUCTIONS, Cache},
    compile::{self, End},
    native,
    store::Record,
};
use crate::machine::HostBus;
use crate::x86::cpu::SegmentReg;
use crate::x86::{BackingToken, BatchResult, BatchStop, Bus, Cpu, Interpreter, LinearAddr, mmu};
use alloc::{boxed::Box, vec};

const HEAT: usize = if cfg!(feature = "mcu") { 8192 } else { 32768 };
const HOT: u8 = 16;
const FIRST_BATCH: u64 = 16;

enum Lookup {
    Native(u32, u32),
    Interpret,
    Cold(bool),
}

const SEGMENTS: [SegmentReg; 6] = [
    SegmentReg::Es,
    SegmentReg::Cs,
    SegmentReg::Ss,
    SegmentReg::Ds,
    SegmentReg::Fs,
    SegmentReg::Gs,
];

#[derive(Debug)]
pub struct Stats {
    pub native_steps: u64,
    pub native_user_steps: u64,
    pub invocations: u64,
    pub compiled_blocks: u64,
    pub unsupported_entries: u64,
    pub invalidations: u64,
    pub cache_clears: u64,
    /// Runtime exits: miss, service, tick, interpret, INVLPG, RDTSC. Services count attempts,
    /// including refills that resume the same word without a guest boundary.
    pub leaves: [u64; 6],
    pub services: [u64; 5],
    /// Dynamic interpreter handoffs, indexed by first non-prefix opcode byte.
    pub unsupported: [u64; 256],
    pub unsupported_f7: [u64; 8],
    pub unsupported_0f: [u64; 256],
    /// Compiled endings: branch, unsupported, page/window, instruction cap.
    pub ends: [u64; 4],
}
impl Default for Stats {
    fn default() -> Self {
        Self {
            native_steps: 0,
            native_user_steps: 0,
            invocations: 0,
            compiled_blocks: 0,
            unsupported_entries: 0,
            invalidations: 0,
            cache_clears: 0,
            leaves: [0; 6],
            services: [0; 5],
            unsupported: [0; 256],
            unsupported_f7: [0; 8],
            unsupported_0f: [0; 256],
            ends: [0; 4],
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Mapping {
    epoch: u64,
    control: u32,
    cs_base: u32,
    cs_limit: u32,
}
pub struct Engine {
    cache: Cache,
    heat: Box<[(u32, u8)]>,
    code_epoch: u64,
    mapping: Option<Mapping>,
    alignment_check: bool,
    pub stats: Stats,
}

impl Engine {
    pub fn new(guest_bytes: usize) -> Self {
        Self {
            cache: Cache::new(guest_bytes),
            heat: vec![(0, 0); HEAT].into_boxed_slice(),
            code_epoch: 0,
            mapping: None,
            alignment_check: false,
            stats: Stats::default(),
        }
    }
    /// A cold RTL replay retains code RAM and its watches. The reset core
    /// has no jump, segment or translation proofs, so republish on entry.
    #[cfg(feature = "mcu")]
    pub(crate) fn cold_resume(&mut self) {
        self.mapping = None;
    }
    pub(crate) fn clear(&mut self, cpu: &mut Cpu, bus: &HostBus) {
        native::flush_jumps(cpu);
        native::flush_data();
        self.cache.clear();
        self.mapping = None;
        self.heat.fill((0, 0));
        self.code_epoch = bus.jit_code_epoch();
        self.stats.cache_clears += 1;
    }

    /// Return true if a continuation might have lost its fetch proof.
    fn invalidate(cpu: &mut Cpu, base: u32, mask: u32) -> bool {
        if mask == 0xffff_f000 {
            native::invalidate_data(base);
        } else {
            native::flush_data();
        }
        native::invalidate_jumps(cpu, base, mask)
    }

    fn sync(&mut self, cpu: &mut Cpu, bus: &HostBus) {
        if self.code_epoch != bus.jit_code_epoch() {
            self.stats.invalidations += 1;
            native::flush_jumps(cpu);
            self.code_epoch = bus.jit_code_epoch();
        }
        let control =
            1 | ((cpu.cr0 >> 30) & 2) | ((cpu.cr0 >> 14) & 4) | (u32::from(cpu.cpl()) << 4);
        let next = Mapping {
            epoch: cpu.jit_mapping_epoch(),
            control,
            cs_base: cpu.seg(SegmentReg::Cs).base,
            cs_limit: cpu.seg(SegmentReg::Cs).limit,
        };
        let invalidated = cpu.take_jit_invalidated_range();
        let mut changed = cpu.take_jit_changed_segments();
        let ac = cpu.eflags & cpu.cr0 & (1 << 18) != 0;
        if self.mapping != Some(next) {
            // XJT checks the CPL on every hit. Keep its rows only while
            // the other fetch assumptions, including the CS span, agree.
            let cpl_only = self.mapping.is_some_and(|old| {
                old.epoch == next.epoch
                    && old.cs_base == next.cs_base
                    && old.cs_limit == next.cs_limit
                    && (old.control ^ control) & 15 == 0
            });
            if !cpl_only {
                native::flush_jumps(cpu);
            }
            if let Some(old) = self.mapping {
                // XGCTX sees only the low word of the mapping epoch.
                if old.epoch >> 32 != next.epoch >> 32 {
                    native::flush_data();
                }
            } else {
                let (start, end) = bus.chip_data_bounds();
                native::region(start, end);
                native::literals();
                // Only the native-load interpreter borrows XGSVEC. The
                // cursor interpreter leaves it with this engine until
                // reset, when cold_resume drops the mapping.
                #[cfg(chip_decode)]
                native::vector(native::service as *const () as u32);
            }
            native::context(control, next.epoch as u32);
            self.mapping = Some(next);
            changed = 0x3f;
        }
        // A CPL change can retain data rows for the previous privilege.
        if let Some((base, mask)) = invalidated {
            Self::invalidate(cpu, base, mask);
        }
        if self.alignment_check != ac {
            self.alignment_check = ac;
            changed = 0x3f;
        }
        if changed != 0 {
            Self::sync_segments(cpu, changed, ac);
        }
    }

    #[inline(never)]
    fn sync_segments(cpu: &Cpu, changed: u8, ac: bool) {
        macro_rules! seg {
            ($n:literal) => {
                if changed & (1 << $n) != 0 {
                    let seg = SEGMENTS[$n];
                    let (rights, base, low, high) = cpu.jit_data_segment_range(seg);
                    let (limit, grant) = if seg == SegmentReg::Cs {
                        let cs = cpu.seg(seg);
                        let readable = !ac && cs.selector & !3 != 0 && cs.flags & 0x1a == 0x1a;
                        (cs.limit, 4 | u32::from(readable))
                    } else if ac || rights == 0 {
                        (0, 0)
                    } else if low == 0 {
                        (high, rights)
                    } else if high == u32::MAX {
                        (low - 1, rights | 8)
                    } else {
                        (0, 0) // 16-bit expand-down data
                    };
                    native::segment::<$n>(base, limit, grant, cpu.seg(seg).selector);
                }
            };
        }
        seg!(0);
        seg!(1);
        seg!(2);
        seg!(3);
        seg!(4);
        seg!(5);
    }

    #[inline(always)]
    fn lookup(&mut self, cpu: &mut Cpu, bus: &mut HostBus, eip: u32) -> Lookup {
        let segment = cpu.seg(SegmentReg::Cs);
        let cs = segment.base;
        if eip > segment.limit {
            return Lookup::Interpret;
        }
        let linear = LinearAddr(cs.wrapping_add(eip));
        let Some(hit) = cpu
            .fetch_cache_lookup(linear)
            .or_else(|| mmu::try_resident_fetch_translation(cpu, bus, linear))
        else {
            return Lookup::Interpret;
        };
        let backing = hit.backing;
        // A chip backing token is a 32-bit native address. Use the high
        // half of the index key for the CS limit used by branch guards.
        let key = u64::from(segment.limit) << 32 | backing.0;
        if let Some(slot) = self.cache.index.find(eip, cs, key) {
            let record = self.cache.index.get(slot);
            // SAFETY: the stable CodePages allocation outlives all records.
            // Machine clears the index before replacing the owner.
            if unsafe { *record.version_ptr } != record.version {
                // A changed callee can stale an unchanged caller's direct link.
                // Never re-enter any old block from the retired page version.
                self.cache.index.remove(slot);
                return Lookup::Cold(false);
            }
            if record.address == 0 {
                self.unsupported_backing(backing.0 as u32);
                return Lookup::Interpret;
            }
            return Lookup::Native(record.address, record.instructions);
        }
        // Heat has no authority to run code. Count only eligible block starts
        // and never create a write watch for a cold instruction.
        let at = (eip ^ (eip >> 12) ^ (backing.0 as u32 >> 7)) as usize & (HEAT - 1);
        let heat = &mut self.heat[at];
        if heat.0 != eip || heat.1 == 0 {
            *heat = (eip, 1);
            return Lookup::Cold(true);
        }
        heat.1 += 1;
        if heat.1 < HOT {
            return Lookup::Cold(false);
        }
        heat.1 = 0;
        self.compile_group(cpu, bus, eip, cs, backing)
    }

    /// One approved page and one publication fence for a hot entry and its
    /// nearby successors. No speculative walks or permission changes.
    #[inline(never)]
    fn compile_group(
        &mut self,
        cpu: &mut Cpu,
        bus: &mut HostBus,
        eip: u32,
        cs: u32,
        backing: BackingToken,
    ) -> Lookup {
        const BLOCKS: usize = 8;
        let offset = bus.jit_ram_offset(backing);
        let mut version = 0;
        let mut cell = core::ptr::null();
        let page = cs.wrapping_add(eip) & !4095;
        let limit = cpu.seg(SegmentReg::Cs).limit;
        let source = |target: u32| {
            (u64::from(limit) << 32)
                | (backing.0 & !4095)
                | u64::from(cs.wrapping_add(target) & 4095)
        };
        let mut targets = [0; BLOCKS * 2 + 1];
        let mut patches = [0; BLOCKS * 2];
        let (mut head, mut tail, mut built) = (0, 1, 0);
        targets[0] = eip;
        let mut root = Lookup::Interpret;
        while head < tail && built < BLOCKS {
            let target = targets[head];
            head += 1;
            let byte = source(target);
            if built != 0
                && let Some(slot) = self.cache.index.find(target, cs, byte)
                && self.cache.index.get(slot).version == version
            {
                continue;
            }
            let within = cs.wrapping_add(target) & 4095;
            let window = (4096 - within)
                .min((BLOCK_INSTRUCTIONS * 15) as u32)
                .min((u32::MAX - target).saturating_add(1));
            let start = (offset & !4095) + u64::from(within);
            let bytes = bus.jit_code_bytes(start, window as usize);
            let mut block = compile::block(bytes, target, cs, limit, BLOCK_INSTRUCTIONS);
            if block.is_none() && window < 15 && within + window == 4096 && limit - target >= window
            {
                // Only use an already executable continuation. Compilation
                // never walks a speculative successor's page or sets A/D.
                let Some(next) = cpu.fetch_cache_lookup(LinearAddr(page.wrapping_add(4096))) else {
                    if built == 0 {
                        return Lookup::Interpret;
                    }
                    continue;
                };
                let (ram, _) = bus.chip_ram_bounds();
                let tail = bus.jit_code_bytes(next.backing.0 - u64::from(ram), 15 - bytes.len());
                block = compile::split_block(bytes, tail, target, cs, limit);
            }
            // An isolated callback can be embedded in hot writable data.
            // Admit it only if another block already needs the page watch.
            let reclaim = block.as_ref().is_some_and(|b| !self.cache.fits(b));
            if built == 0
                && block.as_ref().is_some_and(|b| b.entry_stub)
                && (reclaim || !bus.chip_code_watched(offset))
            {
                return Lookup::Cold(false);
            }
            if reclaim {
                if built != 0 {
                    break;
                }
                // No native PC survives reuse. Drop old write watches too,
                // then protect the root again before publishing any links.
                native::flush_jumps(cpu);
                self.cache.clear();
                bus.jit_release_code_pages();
                self.code_epoch = bus.jit_code_epoch();
                self.stats.cache_clears += 1;
            }
            if built == 0 {
                (_, version, cell) = bus.jit_code_stamp(cpu, backing);
            }
            built += 1;
            let record = Record {
                facts: cs,
                backing: byte,
                version,
                version_ptr: cell,
                ..Record::EMPTY
            };
            let Some(block) = block else {
                self.stats.unsupported_entries += 1;
                bus.chip_cover_code(start, window.min(15) as usize);
                self.cache.index.insert(target, record);
                if built == 1 {
                    self.unsupported_backing(byte as u32);
                    break;
                }
                continue;
            };
            self.stats.compiled_blocks += 1;
            self.stats.ends[match block.end {
                End::Branch => 0,
                End::Unsupported(_) => 1,
                End::Window => 2,
                End::Limit => 3,
            }] += 1;
            bus.chip_cover_code(start, block.source_bytes);
            let pc = self.cache.install(record, &block);
            if built == 1 {
                root = Lookup::Native(pc, block.instructions);
            }
            for link in &block.links {
                if link.eip <= limit && cs.wrapping_add(link.eip) & !4095 == page {
                    patches[tail - 1] = pc - compile::ENTRY_OFFSET + link.start;
                    targets[tail] = link.eip;
                    tail += 1;
                }
            }
        }
        for i in 1..tail {
            let target = targets[i];
            if let Some(slot) = self.cache.index.find(target, cs, source(target)) {
                let record = self.cache.index.get(slot);
                if record.version == version && record.address != 0 {
                    self.cache
                        .link(patches[i - 1], record.address, record.instructions);
                }
            }
        }
        root
    }

    fn memory_service(
        cpu: &mut Cpu,
        bus: &mut HostBus,
        retry: u32,
        offset: u32,
        word: u32,
    ) -> Option<u32> {
        let f = (word >> 12) & 7;
        let (seg, write) = match word & 127 {
            op if op & 3 == 1 => (
                if word & 64 == 0 {
                    SegmentReg::Ds
                } else {
                    SegmentReg::Ss
                },
                false,
            ),
            0x07 => (SegmentReg::Ds, matches!(f, 3 | 6 | 7)),
            0x47 => (SegmentReg::Ss, matches!(f, 3 | 6 | 7)),
            0x27 => (SegmentReg::Ds, true),
            0x77 => (SegmentReg::Ss, true),
            0x5b => (
                SEGMENTS[((word >> 25) & 7) as usize],
                f >= 4 || word & (1 << 28) != 0,
            ),
            _ => panic!("chip service from non-memory word {word:#x}"),
        };
        let linear = LinearAddr(cpu.seg(seg).base.wrapping_add(offset));
        let fetch = word & 127 == 0x5b && word & (1 << 29) != 0;
        let cached = if fetch {
            // A split instruction can evict a different execute page.
            // Keep the hardware invalidation. Retain the conservative
            // page mask because the current chain can still push a
            // return or take a local link after this refill.
            let pages = cpu.chip_jump_pages;
            let hit = cpu
                .fetch_cache_lookup(linear)
                .or_else(|| mmu::try_resident_fetch_translation(cpu, bus, linear));
            cpu.chip_jump_pages = pages;
            hit.map(|hit| hit.backing)
        } else if write {
            cpu.cached_current_write_translation(linear)
        } else {
            cpu.cached_current_read_translation(linear)
        };
        let token = match cached {
            Some(token) => token,
            None if fetch => return None,
            None => {
                // An RMW reads through any live read-only translation first.
                // A later write walk may see a different guest PTE.
                if write
                    && (matches!(word & 127, 0x07 | 0x47) || word & 127 == 0x5b && f < 4)
                    && cpu.cached_current_read_translation(linear).is_some()
                {
                    return None;
                }
                let (phys, grant, global) = mmu::probe_resident_data(cpu, bus, linear, write)?;
                let Some(token) = grant else {
                    // Reason 4 establishes segment bounds and a single linear
                    // page. Only a plain store can finish inside the bus.
                    let plain = match word & 127 {
                        0x27 | 0x77 => f < 3,
                        0x5b => f >= 4 && word & (1 << 30) == 0,
                        _ => false,
                    };
                    if !plain {
                        return None;
                    }
                    let bytes = native::store_value(word).to_le_bytes();
                    return bus
                        .chip_store(cpu, linear, phys, global, &bytes[..1 << (f & 3)])
                        .then_some(retry + 4);
                };
                token
            }
        };
        let (start, end) = if fetch {
            bus.chip_ram_bounds()
        } else {
            bus.chip_data_bounds()
        };
        let page = (token.0 & !4095) as u32;
        if token.0 > u64::from(u32::MAX)
            || page < start
            || page > end - 4096
            || token.0 as u32 & 4095 != linear.0 & 4095
        {
            return None;
        }
        if fetch {
            native::fill_fetch(linear.0, page);
        } else {
            // A read refill may recover a live write grant for this
            // exact backing. Never infer write permission from a read
            // walk, a dirty PTE or a single-line write proof.
            let writable = write || cpu.cached_current_write_translation(linear) == Some(token);
            native::fill_data(linear.0, page | if writable { 3 } else { 1 });
        }
        Some(retry)
    }
    /// Match try_movs_fast_chunk and try_stos_fast_chunk. In particular,
    /// if either MOVS grant is absent, the interpreter walks BOTH pages.
    /// Refilling one at a time would miss an A-bit update after guest aging.
    fn cached_string(&self, cpu: &mut Cpu, bus: &mut HostBus, reason: u32, count: u32) -> bool {
        let form = reason - compile::REP;
        let width = 1u8 << (form % 3);
        let source = form / 3;
        if count > 4096 / u32::from(width)
            || self.alignment_check
            || !cpu.flat_segment_access(SegmentReg::Es, true)
            || native::read::<17>() != 1
        {
            return false;
        }
        let bytes = count * u32::from(width);
        let dst = LinearAddr(native::read::<15>());
        if (dst.0 & 4095) + bytes > 4096 {
            return false;
        }
        if source == 6 {
            return mmu::try_cached_repeat(cpu, bus, dst, width, native::read::<8>(), count);
        }
        let src = LinearAddr(native::read::<14>());
        cpu.flat_segment_access(SEGMENTS[source as usize], false)
            && (src.0 & 4095) + bytes <= 4096
            && mmu::try_cached_copy(cpu, bus, src, dst, bytes, width)
    }

    fn unsupported(&mut self, cpu: &mut Cpu, eip: u32) {
        let linear = LinearAddr(cpu.seg(SegmentReg::Cs).base.wrapping_add(eip));
        if let Some(hit) = cpu.fetch_cache_lookup(linear) {
            self.unsupported_backing(hit.backing.0 as u32);
        }
    }
    fn unsupported_backing(&mut self, backing: u32) {
        let len = (4096 - (backing & 4095)).min(15) as usize;
        let bytes = unsafe { core::slice::from_raw_parts(backing as *const u8, len) };
        let opcode = compile::opcode_bytes(bytes);
        if let Some(&first) = opcode.first() {
            self.stats.unsupported[first as usize] += 1;
            if let Some(&second) = opcode.get(1) {
                match first {
                    0xf7 => self.stats.unsupported_f7[usize::from((second >> 3) & 7)] += 1,
                    0x0f => self.stats.unsupported_0f[usize::from(second)] += 1,
                    _ => (),
                }
            }
        }
    }
    /// Keep bank-1 state across misses/refills. Only the final interpretation or
    /// event boundary exports it. XTICK reservations are refunded by the side
    /// table if a service hands an unfinished instruction to the interpreter.
    fn execute(
        &mut self,
        cpu: &mut Cpu,
        bus: &mut HostBus,
        mut pc: u32,
        budget: u32,
        start: u64,
    ) -> (u64, bool, Option<bool>) {
        let mut attention = false;
        let mut cold = None;
        let flags = cpu.effective_eflags();
        // Let the interpreter observe nonquiet IF changes. A byte I/O
        // service that breaks this proof ends the invocation immediately.
        let mask = if bus.batch_interrupts_quiet() {
            crate::x86::interp::popfd_change_mask(cpu).unwrap()
        } else {
            0
        };
        native::import(&cpu.regs, flags, mask);
        native::ticks(budget);
        #[cfg(feature = "r86chip-native")]
        let old_vector = native::vector(native::service as *const () as u32);
        let (eip, completed) = loop {
            if self.cache.dirty {
                native::publish();
                self.cache.dirty = false;
            }
            let exit = native::enter(pc);
            self.stats.invocations += 1;
            let done = budget - exit.remaining;
            match exit.reason {
                compile::MISS => {
                    self.stats.leaves[0] += 1;
                    if done < budget {
                        let cs = cpu.seg(SegmentReg::Cs).base;
                        // Read before lookup can reset the arena. The footer
                        // names a patch directly; no entry or link-list search.
                        let source = unsafe { *(exit.pc as *const u32) };
                        let generation = self.cache.epoch;
                        match self.lookup(cpu, bus, exit.eip) {
                            Lookup::Native(next, count) => {
                                native::fill_jump(cpu, exit.eip, next);
                                let distance = source & 4095;
                                if generation == self.cache.epoch
                                    && distance != 0
                                    && cs.wrapping_add(exit.eip) & !4095 == source & !4095
                                {
                                    self.cache.link(exit.pc - distance, next, count);
                                }
                                pc = next;
                                continue;
                            }
                            // The miss already counted this visit. Use the same
                            // cold batch as a dispatch from the interpreter.
                            Lookup::Cold(first) => cold = Some(first),
                            Lookup::Interpret => (),
                        }
                    }
                    break (exit.eip, done);
                }
                compile::SERVICE => {
                    self.stats.leaves[1] += 1;
                    let [retry, offset, word, reason] = native::service_record();
                    assert!((1..=4).contains(&reason), "invalid chip service reason");
                    self.stats.services[reason as usize] += 1;
                    if reason == 4
                        && let Some(next) = Self::memory_service(cpu, bus, retry, offset, word)
                    {
                        pc = next;
                        continue;
                    }
                    let site = self.cache.site(retry);
                    break (
                        site.eip,
                        done.checked_sub(site.count)
                            .expect("chip refund exceeds reservation"),
                    );
                }
                compile::RETRY | compile::REP..=compile::REP_LAST => {
                    if exit.reason != compile::RETRY
                        && self.cached_string(cpu, bus, exit.reason, exit.eip)
                    {
                        pc = exit.pc;
                        continue;
                    }
                    let site = self.cache.site(exit.pc - 4);
                    break (
                        site.eip,
                        done.checked_sub(site.count).expect("invalid guard refund"),
                    );
                }
                compile::SEGMENT..=compile::SEGMENT_LAST => {
                    let segment = SEGMENTS[(exit.reason - compile::SEGMENT) as usize];
                    // The shared descriptor helper accepts data segments with
                    // no walk, accessed-bit write, fault or device access.
                    if crate::x86::interp::try_load_cached_segment(
                        cpu,
                        bus,
                        segment,
                        exit.eip as u16,
                    ) {
                        let changed = cpu.take_jit_changed_segments();
                        Self::sync_segments(cpu, changed, self.alignment_check);
                        pc = exit.pc;
                        continue;
                    }
                    let site = self.cache.site(exit.pc - 4);
                    break (
                        site.eip,
                        done.checked_sub(site.count)
                            .expect("invalid segment refund"),
                    );
                }
                compile::IN | compile::OUT => {
                    let port = exit.eip as u16;
                    // SAFETY: these immutable EIPs follow the service word.
                    // No lookup can reclaim this code during the operation.
                    let meta = exit.pc as *const u32;
                    let origin = unsafe { *meta };
                    if cpu.cpl() != 0 {
                        break (origin, done - 1);
                    }
                    let step = start.wrapping_add(u64::from(done - 1));
                    let linear = cpu.seg(SegmentReg::Cs).base.wrapping_add(origin);
                    let eax = native::read::<8>();
                    let out = (exit.reason == compile::OUT).then_some(eax as u8);
                    let Some(value) = bus.jit_byte_io(step, linear, port, out) else {
                        break (origin, done - 1);
                    };
                    if exit.reason == compile::IN {
                        native::set_eax((eax & !255) | u32::from(value));
                    }
                    // The reservation already ends at the next event.
                    // HostBus raises attention when I/O moves it earlier.
                    attention =
                        bus.instruction_attention_due(step) || !bus.batch_interrupts_quiet();
                    if attention || done == budget {
                        break (unsafe { *meta.add(1) }, done);
                    }
                    pc = exit.pc + 8;
                }
                compile::INVLPG..=compile::RDTSC => {
                    // The block reserved this last instruction too. Neither
                    // helper needs the resident guest GPR file. A privilege
                    // violation must be delivered by the shared interpreter.
                    let rdtsc = exit.reason == compile::RDTSC;
                    self.stats.leaves[4 + usize::from(rdtsc)] += 1;
                    let forbidden = if rdtsc {
                        crate::x86::interp::timestamp_counter_privileged(cpu)
                    } else {
                        cpu.cpl() != 0
                    };
                    // SAFETY: the two immutable EIPs immediately follow this
                    // service exit. No lookup has reclaimed the code yet.
                    let meta = exit.pc as *const u32;
                    if forbidden {
                        break (unsafe { *meta }, done - 1);
                    }
                    let mut resume = done < budget;
                    if rdtsc {
                        let ticks = cpu.tsc().wrapping_add(u64::from(done));
                        native::timestamp(bus.read_timestamp_counter(ticks));
                    } else {
                        let seg = SEGMENTS[(exit.reason - compile::INVLPG) as usize];
                        let linear = LinearAddr(cpu.seg(seg).base.wrapping_add(exit.eip));
                        crate::x86::interp::after_invlpg(cpu, bus, linear);
                        let (base, mask) = cpu
                            .take_jit_invalidated_range()
                            .expect("missing INVLPG range");
                        resume &= !Self::invalidate(cpu, base, mask);
                    }
                    if !resume {
                        break (unsafe { *meta.add(1) }, done);
                    }
                    pc = exit.pc + 8;
                }
                compile::TICK => {
                    self.stats.leaves[2] += 1;
                    // XTICK names its own PC and has an immutable EIP header.
                    // No lookup/allocation occurs between entry and this read.
                    let eip = unsafe { *((exit.pc - compile::ENTRY_OFFSET) as *const u32) };
                    break (eip, done);
                }
                compile::INTERPRET => {
                    self.stats.leaves[3] += 1;
                    self.unsupported(cpu, exit.eip);
                    break (exit.eip, done);
                }
                other => panic!("unexpected chip leave {other:#x} at {:#x}", exit.pc),
            }
        };
        #[cfg(feature = "r86chip-native")]
        native::vector(old_vector);
        let flags = native::export(&mut cpu.regs);
        cpu.eip = eip;
        cpu.jit_commit_flags(flags);
        cpu.advance_tsc(u64::from(completed));
        cpu.chip_counts.attempts = cpu.chip_counts.attempts.wrapping_add(u64::from(completed));
        self.stats.native_steps += u64::from(completed);
        if cpu.cpl() == 3 {
            self.stats.native_user_steps += u64::from(completed);
        }
        (u64::from(completed), attention, cold)
    }

    #[inline(never)]
    pub(crate) fn run_batch(
        &mut self,
        cpu: &mut Cpu,
        bus: &mut HostBus,
        start: u64,
        budget: u64,
    ) -> BatchResult {
        Interpreter::begin_chip_batch(cpu, bus);
        let mut ran = 0;
        while ran < budget {
            let mut step = start.wrapping_add(ran);
            let remaining = budget - ran;
            let eligible = cpu.jit_code_eligible() && !cpu.interrupt_shadow();
            let mut cold = None;
            if eligible {
                match self.lookup(cpu, bus, cpu.eip) {
                    Lookup::Native(pc, length) => {
                        let (limit, attention) = bus
                            .batch_attention_limit(step, remaining)
                            .unwrap_or((1, false));
                        if u64::from(length) <= limit {
                            // Lookup uses the live software mapping and code
                            // version. Only publish accumulated changes when
                            // entering bank 1, before installing its first jump.
                            self.sync(cpu, bus);
                            native::fill_jump(cpu, cpu.eip, pc);
                            bus.begin_instruction(step, cpu.tsc());
                            cpu.begin_instruction();
                            cpu.segment_override = None;
                            let (count, io_attention, handoff) = self.execute(
                                cpu,
                                bus,
                                pc,
                                limit.min(u64::from(u32::MAX)) as u32,
                                step,
                            );
                            ran += count;
                            step = step.wrapping_add(count);
                            if io_attention || attention && count == limit {
                                return BatchResult {
                                    ran,
                                    stop: BatchStop::Attention {
                                        instruction_step: step.wrapping_sub(1),
                                        was_interruptible: false,
                                    },
                                };
                            }
                            if ran == budget {
                                break;
                            }
                            cold = handoff;
                        } else {
                            cold = Some(false);
                        }
                    }
                    Lookup::Cold(first) => cold = Some(first),
                    Lookup::Interpret => (),
                }
            }
            // A short budget cannot pay for a whole block. Stop at the
            // next transfer, including on the repeated visits of a cold loop.
            let remaining = budget - ran;
            let batch = match cold {
                Some(true) => Interpreter::run_batch(cpu, bus, step, remaining.min(FIRST_BATCH)),
                Some(false) => {
                    Interpreter::run_cold(cpu, bus, step, remaining.min(BLOCK_INSTRUCTIONS as u64))
                }
                None if eligible || cpu.interrupt_shadow() => Interpreter::run_one(cpu, bus, step),
                None => Interpreter::run_ineligible(cpu, bus, step, remaining),
            };
            ran += batch.ran;
            if !matches!(batch.stop, BatchStop::Budget) {
                return BatchResult {
                    ran,
                    stop: batch.stop,
                };
            }
        }
        BatchResult {
            ran,
            stop: BatchStop::Budget,
        }
    }
}
