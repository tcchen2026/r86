use crate::x86::addr::{LinearAddr, PhysAddr};
use crate::x86::mem::{BackingToken, PhysWrite};

// On the chip, match the width of a ModR/M memory offset. A partial
// register payload otherwise keeps stack spills live across the whole loop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(chip_jit, repr(u32))]
pub enum Reg32 {
    Eax = 0,
    Ecx = 1,
    Edx = 2,
    Ebx = 3,
    Esp = 4,
    Ebp = 5,
    Esi = 6,
    Edi = 7,
}

impl Reg32 {
    #[inline(always)]
    pub const fn from_u3(value: u8) -> Self {
        match value & 7 {
            0 => Self::Eax,
            1 => Self::Ecx,
            2 => Self::Edx,
            3 => Self::Ebx,
            4 => Self::Esp,
            5 => Self::Ebp,
            6 => Self::Esi,
            _ => Self::Edi,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SegmentReg {
    Es = 0,
    Cs = 1,
    Ss = 2,
    Ds = 3,
    Fs = 4,
    Gs = 5,
}

impl SegmentReg {
    #[inline(always)]
    pub const fn from_modrm_reg(value: u8) -> Self {
        match value & 7 {
            0 => Self::Es,
            1 => Self::Cs,
            2 => Self::Ss,
            3 => Self::Ds,
            4 => Self::Fs,
            _ => Self::Gs,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SegmentCache {
    pub selector: u16,
    pub base: u32,
    pub limit: u32,
    pub flags: u16,
}

impl SegmentCache {
    #[inline]
    pub const fn new(selector: u16, base: u32, limit: u32, flags: u16) -> Self {
        Self {
            selector,
            base,
            limit,
            flags,
        }
    }

    #[inline]
    pub const fn flat(selector: u16, flags: u16) -> Self {
        Self::new(selector, 0, 0xffff_ffff, flags)
    }

    #[inline(always)]
    pub const fn architectural_flags(self) -> u16 {
        self.flags
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TableReg {
    pub base: u32,
    pub limit: u16,
}

impl TableReg {
    #[inline]
    pub const fn empty() -> Self {
        Self { base: 0, limit: 0 }
    }
}

/// x87 registers hold f64, not 80-bit extended values. A register loaded
/// from a 64-bit integer (FILD m64, or an integral 80-bit load or restore)
/// also keeps that integer exactly, because Delphi's RTL Move copies memory
/// with FILD/FISTP m64 and must not change any bit. Register moves carry the
/// integer; FISTP m64, 80-bit stores and FSAVE/FXSAVE write it; any other write
/// drops it. Write registers only through these methods, or a stale integer
/// could be stored. Zero needs no image and retains its sign in f64.
///
/// The A64 JIT accesses MMX registers, TOP and the mode flag through one
/// pointer. Keep the arrays together and the small fields at the end.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FpuState {
    pub st: [f64; 8],
    exact: [i64; 8],
    pub mm: [u64; 8],
    pub mxcsr: u32,
    pub control: u16,
    pub status: u16,
    pub top: u8,
    exact_valid: u8,
    pub mmx_active: bool,
}

impl FpuState {
    pub const fn new() -> Self {
        Self {
            st: [0.0; 8],
            exact: [0; 8],
            mm: [0; 8],
            mxcsr: 0x0000_1f80,
            control: 0x037f,
            status: 0,
            top: 0,
            exact_valid: 0,
            mmx_active: false,
        }
    }

    pub fn init(&mut self) {
        // FNINIT/FNSAVE reset x87/MMX state, not MXCSR.
        *self = Self {
            mxcsr: self.mxcsr,
            ..Self::new()
        };
    }

    pub fn clear_exceptions(&mut self) {
        self.status &= !0x80ff;
    }

    pub fn status_word(&self) -> u16 {
        (self.status & !0x3800) | (((self.top as u16) & 7) << 11)
    }

    pub fn push(&mut self, value: f64) {
        self.top = self.top.wrapping_sub(1) & 7;
        self.set(0, value);
    }

    pub fn pop(&mut self) {
        self.top = self.top.wrapping_add(1) & 7;
    }

    pub fn get(&self, index: u8) -> f64 {
        self.st[((self.top.wrapping_add(index)) & 7) as usize]
    }

    pub fn set(&mut self, index: u8, value: f64) {
        let physical = (self.top.wrapping_add(index)) & 7;
        self.st[physical as usize] = value;
        self.exact_valid &= !(1 << physical);
        self.mmx_active = false;
    }

    pub fn integer_image(&self, index: u8) -> Option<i64> {
        let physical = (self.top.wrapping_add(index)) & 7;
        (self.exact_valid & (1 << physical) != 0).then_some(self.exact[physical as usize])
    }

    /// Attach an integer image after writing the f64 value with set/push.
    pub fn set_integer_image(&mut self, index: u8, value: Option<i64>) {
        let physical = (self.top.wrapping_add(index)) & 7;
        self.exact_valid &= !(1 << physical);
        if let Some(value) = value.filter(|value| *value != 0) {
            self.exact[physical as usize] = value;
            self.exact_valid |= 1 << physical;
        }
    }

    pub fn copy(&mut self, dst: u8, src: u8) {
        let image = self.integer_image(src);
        self.set(dst, self.get(src));
        self.set_integer_image(dst, image);
    }

    pub fn mmx(&self, index: u8) -> u64 {
        self.mm[(index & 7) as usize]
    }

    pub fn set_mmx(&mut self, index: u8, value: u64) {
        self.top = 0;
        self.mm[(index & 7) as usize] = value;
        self.mmx_active = true;
    }

    pub fn prepare_mmx(&mut self) {
        self.top = 0;
        self.mmx_active = true;
    }

    pub fn emms(&mut self) {
        self.top = 0;
        self.mmx_active = false;
    }
}

/// Compact arithmetic record shared with generated Wasm. Operands/results are
/// already masked to the guest width. Bits 0..3 select the operation, bit 4
/// preserves EFLAGS.CF (INC/DEC), bit 6 holds ADC/SBB or shift carry, and bits
/// 8..12 give the sign-bit index. Zero means the status bits are materialized.
/// The right operand is redundant: reconstruct it only for AF/OF or a native
/// flag primitive. Ordinary carry/zero/sign tests need no reconstruction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LazyFlags {
    lhs: u32,
    result: u32,
    kind: u32,
}

impl LazyFlags {
    const LOGIC: u32 = 1;
    const ADD: u32 = 2;
    const ADC: u32 = 3;
    const SUB: u32 = 4;
    const SBB: u32 = 5;
    const SHIFT: u32 = 6;
    const KEEP_CF: u32 = 16;
    const NONE: Self = Self {
        lhs: 0,
        result: 0,
        kind: 0,
    };

    #[inline(always)]
    const fn new(op: u32, bits: u32, lhs: u32, result: u32, carry: u32) -> Self {
        Self {
            lhs,
            result,
            kind: op | ((bits - 1) << 8) | (carry << 6),
        }
    }

    #[cfg(not(all(feature = "r86chip-flags", target_arch = "riscv32")))]
    #[inline(always)]
    const fn pending(self) -> bool {
        self.kind != 0
    }

    #[cfg(not(all(feature = "r86chip-flags", target_arch = "riscv32")))]
    #[inline(always)]
    fn rhs(self) -> u32 {
        let carry = (self.kind >> 6) & 1;
        if self.kind & 15 < Self::SUB {
            self.result.wrapping_sub(self.lhs).wrapping_sub(carry)
        } else {
            self.lhs.wrapping_sub(self.result).wrapping_sub(carry)
        }
    }

    #[inline(always)]
    #[cfg(not(all(feature = "r86chip-flags", target_arch = "riscv32")))]
    fn flag(self, previous: u32, mask: u32) -> bool {
        let op = self.kind & 15;
        let carry = self.kind & (1 << 6) != 0;
        match mask {
            EFLAGS_CF => {
                if self.kind & Self::KEEP_CF != 0 {
                    return previous & EFLAGS_CF != 0;
                }
                match op {
                    Self::ADD | Self::ADC => {
                        self.result < self.lhs || (carry && self.result == self.lhs)
                    }
                    Self::SUB | Self::SBB => {
                        self.lhs < self.result || (carry && self.result == self.lhs)
                    }
                    Self::SHIFT => carry,
                    _ => false,
                }
            }
            EFLAGS_PF => parity8(self.result as u8),
            EFLAGS_AF => {
                matches!(op, Self::ADD | Self::ADC | Self::SUB | Self::SBB)
                    && (self.lhs ^ self.rhs() ^ self.result) & 0x10 != 0
            }
            EFLAGS_ZF => self.result == 0,
            EFLAGS_SF => self.result & (1 << (self.kind >> 8)) != 0,
            EFLAGS_OF => {
                let changed_sign = (self.lhs ^ self.result) & (1 << (self.kind >> 8));
                match op {
                    Self::ADD | Self::ADC => !(self.lhs ^ self.rhs()) & changed_sign != 0,
                    Self::SUB | Self::SBB => (self.lhs ^ self.rhs()) & changed_sign != 0,
                    Self::SHIFT => self.lhs != 0,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    // Full flag images are needed at explicit observations and batch
    // boundaries. Keep this calculation shared across those call sites.
    #[cfg(not(all(feature = "r86chip-flags", target_arch = "riscv32")))]
    fn materialized(self, previous: u32) -> u32 {
        (previous & !EFLAGS_STATUS_MASK)
            | 2
            | flag_bit(EFLAGS_CF, self.flag(previous, EFLAGS_CF))
            | flag_bit(EFLAGS_PF, self.flag(previous, EFLAGS_PF))
            | flag_bit(EFLAGS_AF, self.flag(previous, EFLAGS_AF))
            | flag_bit(EFLAGS_ZF, self.flag(previous, EFLAGS_ZF))
            | flag_bit(EFLAGS_SF, self.flag(previous, EFLAGS_SF))
            | flag_bit(EFLAGS_OF, self.flag(previous, EFLAGS_OF))
    }

    #[cfg(all(feature = "r86chip-flags", target_arch = "riscv32"))]
    #[inline(always)]
    fn chip_eflags_width<const WIDTH: u32>(self, previous: u32, rhs: u32) -> u32 {
        use crate::chipinterp::flags;
        let carry = (self.kind >> 6) & 1;
        match self.kind & 31 {
            // OR a lane with itself to set logic flags without a zero temporary.
            Self::LOGIC => flags::<WIDTH, 1>(self.result, self.result, 0, previous),
            Self::ADD => flags::<WIDTH, 0>(self.lhs, rhs, 0, previous),
            Self::ADC => flags::<WIDTH, 2>(self.lhs, rhs, carry, previous),
            Self::SUB => flags::<WIDTH, 5>(self.lhs, rhs, 0, previous),
            Self::SBB => flags::<WIDTH, 3>(self.lhs, rhs, carry, previous),
            // INC and DEC preserve only CF from the status loaded by XFLOAD.
            18 => flags::<WIDTH, 32>(self.lhs, 1, previous, previous),
            20 => flags::<WIDTH, 37>(self.lhs, 1, previous, previous),
            Self::SHIFT => {
                flags::<WIDTH, 1>(self.result, self.result, 0, previous) | carry | (self.lhs << 11)
            }
            _ => unreachable!("invalid native arithmetic operation"),
        }
    }

    #[cfg(all(feature = "r86chip-flags", target_arch = "riscv32"))]
    #[inline(always)]
    fn chip_eflags(self, previous: u32, rhs: u32) -> u32 {
        match self.kind >> 8 {
            7 => self.chip_eflags_width::<2>(previous, rhs),
            15 => self.chip_eflags_width::<1>(previous, rhs),
            31 => self.chip_eflags_width::<0>(previous, rhs),
            0 if self.kind == 0 => previous,
            _ => unreachable!("invalid native arithmetic width"),
        }
    }
}

// Keep frequently accessed state together, ahead of the large inline caches.
// This avoids materializing large offsets in Wasm/ARM64 and fits RV32's signed
// 12-bit displacements. The layout is private, not a serialized or host ABI.
#[repr(C)]
#[derive(Clone, Debug)]
pub struct Cpu {
    /// Diagnostic-only interpreted attempts satisfying the ARM64 entry mode guard.
    #[cfg(all(a64_jit, feature = "jit-profile"))]
    pub(crate) jit_eligible_interpreted: u64,
    /// Real, V86, PM16, eligible PM32, other PM32 attempted instructions.
    #[cfg(all(a64_jit, feature = "jit-profile"))]
    pub(crate) jit_interpreted_modes: [u64; 5],
    pub regs: [u32; 8],
    pub eip: u32,
    pub eflags: u32,
    lazy_flags: LazyFlags,
    tsc_base: u64,
    pub segment_override: Option<SegmentReg>,
    segments: [SegmentCache; 6],
    flat_segment_read_mask: u8,
    flat_segment_write_mask: u8,
    #[cfg(feature = "jit")]
    jit_based_read_mask: u8,
    #[cfg(feature = "jit")]
    jit_based_write_mask: u8,
    code_default16: bool,
    cached_cpl: u8,
    pub halted: bool,
    interrupt_shadow: bool,
    interrupt_attention: bool,
    /// Segments loaded since the RV32 JIT last refreshed its view of them.
    #[cfg(rv32_jit)]
    jit_changed_segments: u8,
    pub fetch_cursor: FetchCursor,
    pub cr0: u32,
    pub cr2: u32,
    pub cr3: u32,
    pub cr4: u32,
    pub pae_pdptrs: [u64; 4],
    pub dr: [u32; 8],
    pub gdtr: TableReg,
    pub idtr: TableReg,
    pub ldtr: u16,
    pub ldtr_cache: SegmentCache,
    pub tr: u16,
    pub tr_cache: SegmentCache,
    pub msr_apic_base: u64,
    pub msr_test_ctl: u32,
    pub msr_bios_update_trigger: u64,
    pub msr_bbl_cr_data: [u64; 4],
    pub msr_bbl_cr_addr: u64,
    pub msr_bbl_cr_decc: u64,
    pub msr_bbl_cr_ctl: u64,
    pub msr_bbl_cr_trig: u64,
    pub msr_bbl_cr_busy: u64,
    pub msr_bbl_cr_ctl3: u64,
    pub msr_misc_enable: u64,
    pub msr_perfctr: [u64; 2],
    pub msr_evntsel: [u64; 2],
    pub msr_mtrr_phys: [u64; 16],
    pub msr_mtrr_fix64k_00000: u64,
    pub msr_mtrr_fix16k: [u64; 2],
    pub msr_mtrr_fix4k: [u64; 8],
    pub msr_mtrr_def_type: u64,
    pub msr_pat: u64,
    pub msr_mcg_ctl: u64,
    pub msr_mca_ctl: [u64; 5],
    pub msr_sysenter_cs: u64,
    pub msr_sysenter_esp: u64,
    pub msr_sysenter_eip: u64,
    pub fpu: FpuState,
    // Keep the translation tag and row base in signed 12-bit reach on RV32.
    #[cfg(any(feature = "neststation", chip_jit))]
    pub translation_cache: LinearTranslationCache,
    pub fetch_cache: FetchCache,
    #[cfg(not(any(feature = "neststation", chip_jit)))]
    pub translation_cache: LinearTranslationCache,
    // Any cached 2/4 MiB translation makes INVLPG cover its containing 4 MiB
    // region. The bitmap also covers execute links which outlive the fetch
    // cache. Extra eviction of the adjacent PAE 2 MiB page is permitted.
    large_translation_regions: [u64; 16],
    // Native links can outlive execute-cache entries. Advance even when that
    // cache is empty: its occupancy is not proof that old native links expired.
    #[cfg(feature = "jit")]
    jit_mapping_epoch: u64,
    #[cfg(feature = "jit")]
    jit_global_epoch: u64,
    #[cfg(chip_jit)]
    pub(crate) chip_jump_pages: u32,
    #[cfg(all(chip_jit, not(rv32_jit)))]
    jit_changed_segments: u8,
    /// Rights, base and inclusive offset bounds used by ARM11 Win16 memory operands.
    #[cfg(arm32_pm16)]
    pub(crate) arm_pm16_segments: [[u32; 4]; 6],
    #[cfg(feature = "jit")]
    jit_invalidated_range: Option<(u32, u32)>,
    pub cache_stats: CpuCacheStats,
    /// Cold XMM0-7 state, little-endian halves: [bits 63:0, bits 127:64].
    pub xmm: [[u64; 2]; 8],
    #[cfg(feature = "r86chip")]
    pub chip_counts: crate::chipinterp::Counts,
}

pub const EFLAGS_CF: u32 = 1 << 0;
pub const EFLAGS_PF: u32 = 1 << 2;
pub const EFLAGS_AF: u32 = 1 << 4;
pub const EFLAGS_ZF: u32 = 1 << 6;
pub const EFLAGS_SF: u32 = 1 << 7;
pub const EFLAGS_IF: u32 = 1 << 9;
pub const EFLAGS_DF: u32 = 1 << 10;
pub const EFLAGS_OF: u32 = 1 << 11;
const EFLAGS_STATUS_MASK: u32 =
    EFLAGS_CF | EFLAGS_PF | EFLAGS_AF | EFLAGS_ZF | EFLAGS_SF | EFLAGS_OF;

pub const SEGMENT_FLAG_DEFAULT_BIG: u16 = 1 << 14;

pub const CR0_PE: u32 = 1 << 0;
pub const CR0_MP: u32 = 1 << 1;
pub const CR0_EM: u32 = 1 << 2;
pub const CR0_TS: u32 = 1 << 3;
pub const CR0_WP: u32 = 1 << 16;
pub const CR0_PG: u32 = 1 << 31;
pub const CR4_VME: u32 = 1 << 0;
pub const CR4_PVI: u32 = 1 << 1;
pub const CR4_TSD: u32 = 1 << 2;
pub const CR4_DE: u32 = 1 << 3;
pub const CR4_PSE: u32 = 1 << 4;
pub const CR4_PAE: u32 = 1 << 5;
pub const CR4_MCE: u32 = 1 << 6;
pub const CR4_PGE: u32 = 1 << 7;
pub const CR4_PCE: u32 = 1 << 8;
pub const CR4_OSFXSR: u32 = 1 << 9;

const FETCH_PAGE_MASK: u32 = 0xffff_f000;
const FETCH_PAGE_OFFSET_MASK: u32 = 0x0000_0fff;
const CACHE_CONTEXT_EFLAGS_VM: u32 = 1 << 17;
const FETCH_CACHE_SLOTS: usize = 64;
// A positive bit only requests an exact scan. A 32-byte chip filter
// bounds the clearing cost on frequent fetch context changes.
const FETCH_PHYS_FILTER_BITS: u64 = if cfg!(chip_jit) { 256 } else { 4096 };
const FETCH_PHYS_FILTER_WORDS: usize = FETCH_PHYS_FILTER_BITS as usize / TRANSLATION_WORD_BITS;
const FETCH_CACHE_GENERATION_STEP: u64 = 1 << 32;
const FETCH_CACHE_GENERATION_MASK: u64 = 0xffff_ffff_0000_0000;
// One hot cache layout for interpreter and JIT builds. 2048 rows reduce
// Windows boot misses; the DOS working set fits either measured size.
pub(crate) const LINEAR_TRANSLATION_CACHE_BITS: u8 = 11;
const LINEAR_TRANSLATION_CACHE_SLOTS: usize = 1 << LINEAR_TRANSLATION_CACHE_BITS;
const LINEAR_TRANSLATION_PAGE_MASK: u32 = 0xffff_f000;
type TranslationTag = u32;
pub(crate) const LINEAR_TRANSLATION_USER: TranslationTag = 1;
const LINEAR_TRANSLATION_GENERATION_STEP: TranslationTag = 2;
const LINEAR_TRANSLATION_GENERATION_MASK: TranslationTag = 0xffe;
const TRANSLATION_WORD_BITS: usize = usize::BITS as usize;
const LINEAR_TRANSLATION_BITMAP_WORDS: usize =
    LINEAR_TRANSLATION_CACHE_SLOTS / TRANSLATION_WORD_BITS;
const FLAT_32BIT_STACK_MASK: u8 = 1 << 7;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FetchCacheEntry {
    backing_page: u64,
    phys_page: u64,
    // Context-changing operations advance the cache generation. The low word
    // remains the x86 linear page, keeping lookup to one tag comparison.
    tag: u64,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct FetchCache {
    // Translation-only cache for instruction bytes. Bytes are still read from
    // the bus so self-modifying code observes committed memory contents.
    entries: [FetchCacheEntry; FETCH_CACHE_SLOTS],
    phys_filter: [usize; FETCH_PHYS_FILTER_WORDS],
    generation: u64,
    valid_count: u8,
    global_entries: u64,
    #[cfg(jit_rechecks)]
    rechecks: [TranslationRecheck; FETCH_CACHE_SLOTS],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FetchCursor {
    window_len: u16,
    u16_start_count: u16,
    u32_start_count: u16,
    start_eip: u32,
    start_backing: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FetchCacheHit {
    pub phys: PhysAddr,
    pub backing: BackingToken,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CpuCacheStats {
    pub fetch_translation_hits: u64,
    pub fetch_translation_fills: u64,
    pub fetch_translation_invalidations: u64,
    pub linear_translation_hits: u64,
    pub linear_translation_fills: u64,
    pub linear_translation_invalidations: u64,
}

impl CpuCacheStats {
    pub const fn new() -> Self {
        Self {
            fetch_translation_hits: 0,
            fetch_translation_fills: 0,
            fetch_translation_invalidations: 0,
            linear_translation_hits: 0,
            linear_translation_fills: 0,
            linear_translation_invalidations: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub struct LinearTranslationCacheEntry {
    // Context changes advance the cache-wide generation, keeping the hot tag
    // independent of CR0/CR3/CR4 while preserving explicit invalidation.
    // Adding the complete 32-bit linear address yields the backing token.
    // Cache identity still uses the linear page; no host/guest alignment is
    // assumed, and wrapping arithmetic also supports physical-address tokens.
    pub(crate) bias: u64,
    pub(crate) tag: TranslationTag,
    // Rows keep exact page/CPL plus eleven generation bits in each tag.
    // Generation wrap clears all rows before reusing a tag. A single LDP loads
    // the bias and both tags; stores compare the high tag, reads the low tag.
    // Zero never grants write permission; the row format is feature-independent.
    pub(crate) write_tag: u32,
}

/// A successful ordinary non-PAE walk, retained as a comparison witness only.
/// Native revalidation must read the current root's PDE and this PTE and find
/// both complete words unchanged. It performs no paging semantics or A/D writes.
/// The control epoch excludes reuse after permission/format/physical-map changes;
/// the ordinary cache tag still qualifies the exact linear page and privilege.
#[cfg(feature = "jit")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C, align(32))]
pub struct TranslationRecheck {
    pub context: u64,
    pub pte_token: u64,
    pub pde: u32,
    pub pte: u32,
}

#[cfg(feature = "jit")]
impl TranslationRecheck {
    pub const EMPTY: Self = Self {
        context: 0,
        pte_token: 0,
        pde: 0,
        pte: 0,
    };
}

impl LinearTranslationCacheEntry {
    pub const EMPTY: Self = Self {
        bias: 0,
        tag: 0,
        write_tag: 0,
    };

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.tag != 0
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
#[cfg_attr(any(feature = "neststation", chip_jit), repr(C))]
pub struct LinearTranslationCache {
    // Generation plus the current CPL's user bit. Keeping both in one word
    // lets the dominant read hit compare a prebuilt tag.
    state: TranslationTag,
    entries: [LinearTranslationCacheEntry; LINEAR_TRANSLATION_CACHE_SLOTS],
    global_entries: [usize; LINEAR_TRANSLATION_BITMAP_WORDS],
    // Device grants are evicted at mapping/presentation boundaries, never
    // checked on an ordinary RAM hit. Fill removes stale ownership on reuse.
    ioram_entries: [usize; LINEAR_TRANSLATION_BITMAP_WORDS],
    ioram_active: bool,
    #[cfg(jit_rechecks)]
    pub(crate) rechecks: [TranslationRecheck; LINEAR_TRANSLATION_CACHE_SLOTS],
    #[cfg(jit_rechecks)]
    pub(crate) recheck_context: u64,
    #[cfg(jit_rechecks)]
    pub(crate) walk_root: u64,
}

// CPU dumps (CpuShutdown, run logs, the web console's diagnostics) show the
// caches' state, not their thousands of derived rows.
impl core::fmt::Debug for FetchCache {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FetchCache")
            .field("generation", &self.generation)
            .field("valid_count", &self.valid_count)
            .finish_non_exhaustive()
    }
}

impl core::fmt::Debug for LinearTranslationCache {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LinearTranslationCache")
            .field("state", &self.state)
            .field("ioram_active", &self.ioram_active)
            .finish_non_exhaustive()
    }
}

impl FetchCacheEntry {
    const EMPTY: Self = Self {
        backing_page: 0,
        phys_page: 0,
        tag: 0,
    };

    #[inline(always)]
    fn valid_for(self, generation: u64) -> bool {
        (self.tag & FETCH_CACHE_GENERATION_MASK) == generation
    }
}

impl LinearTranslationCache {
    /// The JIT adapter exclusively borrows these entries for one invocation.
    /// Native rechecks and the cold Rust refill may update derived cache rows;
    /// control/segment state stays fixed and live GPRs/flags are not observed.
    /// Tags and pointers use a C ABI, not Cpu or cache object layout.
    #[cfg(any(jit_rechecks, rv32_jit))]
    pub(crate) fn jit_view(&mut self) -> (*mut LinearTranslationCacheEntry, u64) {
        (self.entries.as_mut_ptr(), u64::from(self.state))
    }

    pub(crate) fn revoke_writable_aliases(&mut self, backing_page: u64) {
        #[cfg(chip_decode)]
        crate::chipjit::native::flush_data();
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        crate::chipinterp::native::flush();
        // This token names byte zero of the guest page. Pointer-based tokens
        // need not be host-page aligned.
        // Revoke all guest aliases of this RAM page without evicting unrelated
        // data writes when execution discovers a code page or page table.
        for entry in &mut self.entries {
            if entry
                .bias
                .wrapping_add(u64::from(entry.tag) & u64::from(LINEAR_TRANSLATION_PAGE_MASK))
                == backing_page
            {
                entry.write_tag = 0;
            }
        }
    }

    /// A reverse hint may name a reused row. Revoke only the original backing.
    #[cfg(any(a64_jit, rv32_jit, chip_jit))]
    pub(crate) fn revoke_writable_row(&mut self, slot: usize, backing_page: u64) {
        let entry = &mut self.entries[slot];
        if entry
            .bias
            .wrapping_add(u64::from(entry.tag) & u64::from(LINEAR_TRANSLATION_PAGE_MASK))
            == backing_page
        {
            entry.write_tag = 0;
        }
    }

    pub const fn new() -> Self {
        Self {
            state: LINEAR_TRANSLATION_GENERATION_STEP,
            entries: [LinearTranslationCacheEntry::EMPTY; LINEAR_TRANSLATION_CACHE_SLOTS],
            global_entries: [0; LINEAR_TRANSLATION_BITMAP_WORDS],
            ioram_entries: [0; LINEAR_TRANSLATION_BITMAP_WORDS],
            ioram_active: false,
            #[cfg(jit_rechecks)]
            rechecks: [TranslationRecheck::EMPTY; LINEAR_TRANSLATION_CACHE_SLOTS],
            #[cfg(jit_rechecks)]
            recheck_context: 1,
            #[cfg(jit_rechecks)]
            walk_root: 0,
        }
    }

    #[inline]
    pub fn invalidate(&mut self) {
        #[cfg(jit_rechecks)]
        {
            self.recheck_context = self.recheck_context.wrapping_add(1);
            if self.recheck_context == 0 {
                self.rechecks.fill(TranslationRecheck::EMPTY);
                self.recheck_context = 1;
            }
        }
        self.invalidate_for_cr3();
    }

    fn invalidate_for_cr3(&mut self) {
        self.global_entries.fill(0);
        self.advance_generation();
    }

    fn advance_generation(&mut self) {
        #[cfg(chip_decode)]
        crate::chipjit::native::flush_data();
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        crate::chipinterp::native::flush();
        #[cfg(jit_rechecks)]
        {
            self.walk_root = 0;
        }
        let user = self.state & LINEAR_TRANSLATION_USER;
        let next_generation = (self.state & LINEAR_TRANSLATION_GENERATION_MASK)
            .wrapping_add(LINEAR_TRANSLATION_GENERATION_STEP)
            & LINEAR_TRANSLATION_GENERATION_MASK;
        if next_generation == 0 {
            self.entries = [LinearTranslationCacheEntry::EMPTY; LINEAR_TRANSLATION_CACHE_SLOTS];
            self.state = LINEAR_TRANSLATION_GENERATION_STEP | user;
        } else {
            self.state = next_generation | user;
        }
    }

    fn invalidate_non_global(&mut self) {
        let old = self.state & LINEAR_TRANSLATION_GENERATION_MASK;
        self.advance_generation();
        let generation = self.state & LINEAR_TRANSLATION_GENERATION_MASK;
        // Most globals survive a CR3 reload. Prune stale bits in place
        // after INVLPG or generation wrap instead of rebuilding the bitmap.
        for (word, slots) in self.global_entries.iter_mut().enumerate() {
            let mut bits = *slots;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let entry = &mut self.entries[word * TRANSLATION_WORD_BITS + bit];
                if entry.tag & LINEAR_TRANSLATION_GENERATION_MASK == old {
                    entry.tag = generation | (entry.tag & !LINEAR_TRANSLATION_GENERATION_MASK);
                    if entry.write_tag != 0 {
                        entry.write_tag = entry.tag;
                    }
                } else {
                    *slots &= !(1 << bit);
                }
            }
        }
    }

    fn invalidate_linear_range(&mut self, base: u32, mask: u32) {
        #[cfg(chip_decode)]
        if mask == LINEAR_TRANSLATION_PAGE_MASK {
            crate::chipjit::native::invalidate_data(base);
        } else {
            crate::chipjit::native::flush_data();
        }
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        crate::chipinterp::native::flush();
        let entries = if mask == LINEAR_TRANSLATION_PAGE_MASK {
            let slot = Self::slot(LinearAddr(base));
            &mut self.entries[slot..slot + 1]
        } else {
            &mut self.entries[..]
        };
        for entry in entries {
            if entry.tag as u32 & mask == base {
                *entry = LinearTranslationCacheEntry::EMPTY;
            }
        }
        // A fill resets global and device membership before reusing a row.
    }

    #[inline]
    fn set_current_user(&mut self, user: bool) {
        #[cfg(all(chip_decode, feature = "tang-nano20k"))]
        if user != (self.state & LINEAR_TRANSLATION_USER != 0) {
            crate::chipjit::native::flush_data();
        }
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        if user != (self.state & LINEAR_TRANSLATION_USER != 0) {
            crate::chipinterp::native::disable_guest();
            crate::chipinterp::native::flush();
        }
        // Entries already include their access privilege in the tag. A CPL
        // transition selects that tag; it does not change any page mapping.
        // Supervisor entries remain unavailable to user accesses, including
        // their write tokens. Architectural mapping invalidation retires both.
        self.state = self.state_for(user);
    }

    #[inline(always)]
    fn state_for(&self, user: bool) -> TranslationTag {
        (self.state & LINEAR_TRANSLATION_GENERATION_MASK) | TranslationTag::from(user)
    }

    #[inline(always)]
    pub(crate) fn slot(linear: LinearAddr) -> usize {
        ((linear.0 >> 12) as usize) & (LINEAR_TRANSLATION_CACHE_SLOTS - 1)
    }

    #[inline(always)]
    pub(super) fn lookup(
        &self,
        linear: LinearAddr,
        user: bool,
        write: bool,
    ) -> Option<BackingToken> {
        self.lookup_state(linear, self.state_for(user), write)
    }

    #[inline(always)]
    fn lookup_current_read(&self, linear: LinearAddr) -> Option<BackingToken> {
        self.lookup_state(linear, self.state, false)
    }

    #[inline(always)]
    fn lookup_current_write(&self, linear: LinearAddr) -> Option<BackingToken> {
        self.lookup_state(linear, self.state, true)
    }

    #[inline(always)]
    fn lookup_state(
        &self,
        linear: LinearAddr,
        state: TranslationTag,
        write: bool,
    ) -> Option<BackingToken> {
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        if state == self.state {
            let hit = if write {
                crate::chipinterp::native::lookup::<true>(self, linear.0)
            } else {
                crate::chipinterp::native::lookup::<false>(self, linear.0)
            };
            if hit.is_some() {
                return hit;
            }
        }
        self.lookup_row(linear, linear.0, state, write)
    }

    #[inline(always)]
    fn lookup_row(
        &self,
        linear: LinearAddr,
        last: u32,
        state: TranslationTag,
        write: bool,
    ) -> Option<BackingToken> {
        let entry = self.entries[Self::slot(linear)];
        let expected = Self::tag(last & LINEAR_TRANSLATION_PAGE_MASK, state);
        let tag = if write { entry.write_tag } else { entry.tag };
        if tag != expected {
            return None;
        }
        let backing = BackingToken(entry.bias.wrapping_add(u64::from(linear.0)));
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        if state == self.state {
            crate::chipinterp::native::publish(
                self,
                linear.0,
                backing,
                entry.write_tag == expected,
            );
        }
        Some(backing)
    }

    #[inline(always)]
    fn fill(&mut self, linear: LinearAddr, backing: BackingToken, user: bool, write: bool) {
        let slot = Self::slot(linear);
        self.ioram_entries[slot / TRANSLATION_WORD_BITS] &=
            !(1usize << (slot % TRANSLATION_WORD_BITS));
        #[cfg(jit_rechecks)]
        {
            self.rechecks[slot] = TranslationRecheck::EMPTY;
        }
        self.global_entries[slot / TRANSLATION_WORD_BITS] &=
            !(1usize << (slot % TRANSLATION_WORD_BITS));
        let linear_page = linear.0 & LINEAR_TRANSLATION_PAGE_MASK;
        let bias = backing.0.wrapping_sub(u64::from(linear.0));
        let current = self.entries[slot];
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        crate::chipinterp::native::invalidate(current.tag as u32 & LINEAR_TRANSLATION_PAGE_MASK);
        // A hardware grant is a subset of its shared row. A software fill
        // (including an interpreted access) must evict the same collider.
        #[cfg(all(chip_jit, not(feature = "r86chip-native"), not(chip_decode)))]
        crate::chipjit::native::invalidate_data(linear.0);
        let expected_identity = Self::tag(linear_page, self.state_for(user));
        let preserve_write = current.write_tag == expected_identity && current.bias == bias;
        #[cfg(chip_decode)]
        if self.state == self.state_for(user) && bias & 4095 == 0 {
            crate::chipinterp::probe::publish(linear.0, backing, write || preserve_write);
        } else {
            crate::chipjit::native::invalidate_data(linear.0);
        }
        self.entries[slot] = LinearTranslationCacheEntry {
            bias,
            tag: expected_identity,
            write_tag: if write || preserve_write {
                expected_identity
            } else {
                0
            },
        };
    }

    /// Call only after matching the tag of a resident data translation.
    #[cfg(rv32_jit)]
    #[inline]
    pub(crate) fn is_ioram(&self, linear: LinearAddr) -> bool {
        let slot = Self::slot(linear);
        self.ioram_entries[slot / TRANSLATION_WORD_BITS]
            & (1usize << (slot % TRANSLATION_WORD_BITS))
            != 0
    }

    pub(crate) fn mark_ioram(&mut self, linear: LinearAddr) {
        self.ioram_active = true;
        let slot = Self::slot(linear);
        self.ioram_entries[slot / TRANSLATION_WORD_BITS] |=
            1usize << (slot % TRANSLATION_WORD_BITS);
        // Native resident rechecks only certify guest page tables. They must
        // not resurrect a device pointer without asking its owner again.
        #[cfg(jit_rechecks)]
        {
            self.rechecks[slot] = TranslationRecheck::EMPTY;
        }
    }

    pub(crate) fn invalidate_ioram(&mut self) {
        if !core::mem::take(&mut self.ioram_active) {
            return;
        }
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        crate::chipinterp::native::flush();
        // The chip can retain data grants between native invocations.
        #[cfg(all(chip_jit, not(feature = "r86chip-native")))]
        crate::chipjit::native::flush_data();
        for (word, slots) in self.ioram_entries.iter_mut().enumerate() {
            let mut bits = core::mem::take(slots);
            self.global_entries[word] &= !bits;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let slot = word * TRANSLATION_WORD_BITS + bit;
                self.entries[slot] = LinearTranslationCacheEntry::EMPTY;
                #[cfg(jit_rechecks)]
                {
                    self.rechecks[slot] = TranslationRecheck::EMPTY;
                }
            }
        }
    }

    #[inline(always)]
    const fn tag(linear_page: u32, state: TranslationTag) -> TranslationTag {
        (linear_page as TranslationTag) | state
    }
}

impl FetchCache {
    pub const fn new() -> Self {
        Self {
            entries: [FetchCacheEntry::EMPTY; FETCH_CACHE_SLOTS],
            phys_filter: [0; FETCH_PHYS_FILTER_WORDS],
            generation: FETCH_CACHE_GENERATION_STEP,
            valid_count: 0,
            global_entries: 0,
            #[cfg(jit_rechecks)]
            rechecks: [TranslationRecheck::EMPTY; FETCH_CACHE_SLOTS],
        }
    }

    #[inline]
    pub fn is_valid(&self) -> bool {
        self.valid_count != 0
    }

    #[inline]
    pub fn invalidate(&mut self) {
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        crate::chipinterp::native::flush();
        self.global_entries = 0;
        let next = self.generation.wrapping_add(FETCH_CACHE_GENERATION_STEP);
        if next == 0 {
            self.entries = [FetchCacheEntry::EMPTY; FETCH_CACHE_SLOTS];
            self.generation = FETCH_CACHE_GENERATION_STEP;
        } else {
            self.generation = next;
        }
        self.phys_filter = [0; FETCH_PHYS_FILTER_WORDS];
        self.valid_count = 0;
    }

    fn invalidate_non_global(&mut self) {
        let old = self.generation;
        let mut globals = self.global_entries;
        self.invalidate();
        while globals != 0 {
            let slot = globals.trailing_zeros() as usize;
            globals &= globals - 1;
            let entry = &mut self.entries[slot];
            if entry.valid_for(old) {
                entry.tag = self.generation | (entry.tag & !FETCH_CACHE_GENERATION_MASK);
                let phys = entry.phys_page;
                self.record_phys_page(phys);
                self.valid_count += 1;
                self.global_entries |= 1 << slot;
            }
        }
    }

    fn invalidate_linear_range(&mut self, base: u32, mask: u32) -> bool {
        let entries = if mask == FETCH_PAGE_MASK {
            let slot = Self::slot(LinearAddr(base));
            &mut self.entries[slot..slot + 1]
        } else {
            &mut self.entries[..]
        };
        let mut invalidated = false;
        for entry in entries {
            if entry.valid_for(self.generation) && entry.tag as u32 & mask == base {
                entry.tag = 0;
                self.valid_count -= 1;
                invalidated = true;
            }
        }
        // The physical filter may keep false positives, never false negatives.
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        if invalidated {
            crate::chipinterp::native::flush();
        }
        invalidated
    }

    #[inline(always)]
    fn slot(linear: LinearAddr) -> usize {
        ((linear.0 >> 12) as usize) & (FETCH_CACHE_SLOTS - 1)
    }

    #[inline]
    fn phys_filter_index(phys_page: u64) -> (usize, usize) {
        let bit = ((phys_page >> 12) & (FETCH_PHYS_FILTER_BITS - 1)) as usize;
        (
            bit / TRANSLATION_WORD_BITS,
            1 << (bit % TRANSLATION_WORD_BITS),
        )
    }

    #[inline]
    fn phys_filter_contains(&self, phys_page: u64) -> bool {
        let (word, bit) = Self::phys_filter_index(phys_page);
        (self.phys_filter[word] & bit) != 0
    }

    #[inline(always)]
    fn record_phys_page(&mut self, phys_page: u64) {
        let (word, bit) = Self::phys_filter_index(phys_page);
        self.phys_filter[word] |= bit;
    }

    #[inline(always)]
    fn lookup(&self, linear: LinearAddr) -> Option<FetchCacheHit> {
        let entry = self.entries[Self::slot(linear)];
        let linear_page = linear.0 & FETCH_PAGE_MASK;
        if entry.tag != self.generation | u64::from(linear_page) {
            return None;
        }
        let offset = u64::from(linear.0 & FETCH_PAGE_OFFSET_MASK);
        Some(FetchCacheHit {
            phys: PhysAddr(entry.phys_page | offset),
            backing: BackingToken(entry.backing_page.wrapping_add(offset)),
        })
    }

    #[inline(always)]
    fn fill(&mut self, linear: LinearAddr, phys: PhysAddr, backing: BackingToken, global: bool) {
        let phys_page = phys.0 & !u64::from(FETCH_PAGE_OFFSET_MASK);
        let backing_page = backing
            .0
            .wrapping_sub(phys.0 & u64::from(FETCH_PAGE_OFFSET_MASK));
        let slot = Self::slot(linear);
        #[cfg(all(
            chip_jit,
            not(feature = "r86chip-native"),
            not(feature = "tang-nano20k")
        ))]
        if self.entries[slot].valid_for(self.generation) {
            crate::chipjit::native::invalidate_data(linear.0);
        }
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        if self.entries[slot].valid_for(self.generation) {
            crate::chipinterp::native::invalidate(self.entries[slot].tag as u32 & FETCH_PAGE_MASK);
        }
        #[cfg(jit_rechecks)]
        {
            self.rechecks[slot] = TranslationRecheck::EMPTY;
        }
        self.global_entries = (self.global_entries & !(1 << slot)) | (u64::from(global) << slot);
        if !self.entries[slot].valid_for(self.generation) {
            self.valid_count = self.valid_count.saturating_add(1);
        }
        self.entries[slot] = FetchCacheEntry {
            backing_page,
            phys_page,
            tag: self.generation | u64::from(linear.0 & FETCH_PAGE_MASK),
        };
        self.record_phys_page(phys_page);
    }

    #[inline]
    fn invalidate_for_phys_write(&mut self, write: PhysWrite) -> bool {
        if write.len == 0 || self.valid_count == 0 {
            return false;
        }
        self.invalidate_for_phys_range(write.addr, u32::from(write.len))
    }

    #[inline]
    fn invalidate_for_phys_range(&mut self, addr: PhysAddr, len: u32) -> bool {
        if len == 0 || self.valid_count == 0 {
            return false;
        }
        let Some(end) = addr.0.checked_add(u64::from(len - 1)) else {
            let was_valid = self.is_valid();
            self.invalidate();
            return was_valid;
        };
        let start_page = addr.0 & !u64::from(FETCH_PAGE_OFFSET_MASK);
        let end_page = end & !u64::from(FETCH_PAGE_OFFSET_MASK);
        let page_count = ((end_page - start_page) >> 12) + 1;
        let mut maybe_touches_cached_page = page_count >= FETCH_PHYS_FILTER_BITS;
        if !maybe_touches_cached_page {
            let mut page = start_page;
            while page <= end_page {
                if self.phys_filter_contains(page) {
                    maybe_touches_cached_page = true;
                    break;
                }
                if page == end_page {
                    break;
                }
                page += 4096;
            }
        }
        if !maybe_touches_cached_page {
            return false;
        }
        let mut invalidated = false;
        let mut index = 0;
        while index < self.entries.len() {
            let entry = &mut self.entries[index];
            if entry.valid_for(self.generation) {
                let page_start = entry.phys_page;
                let page_end = page_start | u64::from(FETCH_PAGE_OFFSET_MASK);
                if addr.0 <= page_end && end >= page_start {
                    #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
                    crate::chipinterp::native::invalidate(entry.tag as u32 & FETCH_PAGE_MASK);
                    entry.tag = 0;
                    self.valid_count -= 1;
                    invalidated = true;
                }
            }
            index += 1;
        }
        invalidated
    }
}

impl FetchCursor {
    pub const fn new() -> Self {
        Self {
            window_len: 0,
            u16_start_count: 0,
            u32_start_count: 0,
            start_eip: 0,
            start_backing: 0,
        }
    }

    #[inline(always)]
    pub fn invalidate(&mut self) {
        self.window_len = 0;
        self.u16_start_count = 0;
        self.u32_start_count = 0;
        #[cfg(chip_jit)]
        crate::chipinterp::window::clear();
    }

    #[cfg(chip_jit)]
    #[inline(always)]
    pub(crate) fn publish(&self, default16: bool) {
        crate::chipinterp::window::publish(
            self.start_eip,
            self.start_backing as u32,
            self.window_len,
            default16,
        );
    }

    #[cfg(chip_decode)]
    #[inline(always)]
    pub(crate) fn save(&self, default16: bool) {
        crate::chipinterp::window::save(self.window_len, default16);
    }

    /// Used only by the active batch, after the caller publishes its cursor.
    #[inline(always)]
    pub(crate) fn lookup<const WIDTH: u32>(&self, eip: u32) -> Option<BackingToken> {
        #[cfg(chip_jit)]
        return crate::chipinterp::window::lookup::<WIDTH>(eip);
        #[cfg(not(chip_jit))]
        match WIDTH {
            0 => self.take_u8(eip),
            1 => self.take_u16(eip),
            2 => self.take_u32(eip),
            _ => unreachable!(),
        }
    }

    #[inline(always)]
    pub fn take(&self, eip: u32, len: u32) -> Option<BackingToken> {
        let offset = eip.checked_sub(self.start_eip)?;
        if len == 0 || offset.checked_add(len)? > u32::from(self.window_len) {
            return None;
        }
        Some(BackingToken(
            self.start_backing.wrapping_add(u64::from(offset)),
        ))
    }

    #[inline(always)]
    pub fn take_u8(&self, eip: u32) -> Option<BackingToken> {
        let offset = eip.wrapping_sub(self.start_eip);
        if offset >= u32::from(self.window_len) {
            return None;
        }
        Some(BackingToken(
            self.start_backing.wrapping_add(u64::from(offset)),
        ))
    }

    #[inline(always)]
    pub fn take_u16(&self, eip: u32) -> Option<BackingToken> {
        let offset = eip.wrapping_sub(self.start_eip);
        if offset >= u32::from(self.u16_start_count) {
            return None;
        }
        Some(BackingToken(
            self.start_backing.wrapping_add(u64::from(offset)),
        ))
    }

    #[inline(always)]
    pub fn take_u32(&self, eip: u32) -> Option<BackingToken> {
        let offset = eip.wrapping_sub(self.start_eip);
        if offset >= u32::from(self.u32_start_count) {
            return None;
        }
        Some(BackingToken(
            self.start_backing.wrapping_add(u64::from(offset)),
        ))
    }

    #[inline(always)]
    pub fn fill_after(&mut self, eip: u32, backing: BackingToken, len: u32, window_len: u32) {
        if len == 0 || window_len < len || window_len > 4096 {
            self.invalidate();
            return;
        }
        self.window_len = window_len as u16;
        self.u16_start_count = window_len.saturating_sub(1) as u16;
        self.u32_start_count = window_len.saturating_sub(3) as u16;
        self.start_eip = eip;
        self.start_backing = backing.0;
    }
}

impl Cpu {
    pub const fn new() -> Self {
        let null_seg = SegmentCache::new(0, 0, 0, 0);
        // Bochs init.cc initializes real caches as present, accessed RW data.
        let real_seg = SegmentCache::new(0, 0, 0xffff, 0x0093);
        Self {
            #[cfg(all(a64_jit, feature = "jit-profile"))]
            jit_eligible_interpreted: 0,
            #[cfg(all(a64_jit, feature = "jit-profile"))]
            jit_interpreted_modes: [0; 5],
            regs: [0; 8],
            eip: 0,
            eflags: 0x0000_0002,
            lazy_flags: LazyFlags::NONE,
            cr0: 0,
            cr2: 0,
            cr3: 0,
            cr4: 0,
            pae_pdptrs: [0; 4],
            dr: [0; 8],
            gdtr: TableReg::empty(),
            idtr: TableReg::empty(),
            ldtr: 0,
            ldtr_cache: null_seg,
            tr: 0,
            tr_cache: null_seg,
            msr_apic_base: 0,
            msr_test_ctl: 0,
            msr_bios_update_trigger: 0,
            msr_bbl_cr_data: [0; 4],
            msr_bbl_cr_addr: 0,
            msr_bbl_cr_decc: 0,
            msr_bbl_cr_ctl: 0,
            msr_bbl_cr_trig: 0,
            msr_bbl_cr_busy: 0,
            msr_bbl_cr_ctl3: 0,
            msr_misc_enable: 0,
            msr_perfctr: [0; 2],
            msr_evntsel: [0; 2],
            msr_mtrr_phys: [0; 16],
            msr_mtrr_fix64k_00000: 0,
            msr_mtrr_fix16k: [0; 2],
            msr_mtrr_fix4k: [0; 8],
            msr_mtrr_def_type: 0,
            msr_pat: 0x0007_0406_0007_0406,
            msr_mcg_ctl: 0,
            msr_mca_ctl: [0; 5],
            msr_sysenter_cs: 0,
            msr_sysenter_esp: 0,
            msr_sysenter_eip: 0,
            tsc_base: 0,
            fpu: FpuState::new(),
            segment_override: None,
            segments: [real_seg; 6],
            flat_segment_read_mask: 0,
            flat_segment_write_mask: 0,
            #[cfg(feature = "jit")]
            jit_based_read_mask: 0,
            #[cfg(feature = "jit")]
            jit_based_write_mask: 0,
            code_default16: true,
            cached_cpl: 0,
            halted: false,
            interrupt_shadow: false,
            interrupt_attention: false,
            fetch_cache: FetchCache::new(),
            fetch_cursor: FetchCursor::new(),
            translation_cache: LinearTranslationCache::new(),
            large_translation_regions: [0; 16],
            #[cfg(feature = "jit")]
            jit_mapping_epoch: 0,
            #[cfg(feature = "jit")]
            jit_global_epoch: 0,
            #[cfg(chip_jit)]
            chip_jump_pages: 0,
            #[cfg(any(rv32_jit, chip_jit))]
            jit_changed_segments: 0x3f,
            #[cfg(arm32_pm16)]
            arm_pm16_segments: [[0; 4]; 6],
            #[cfg(feature = "jit")]
            jit_invalidated_range: None,
            cache_stats: CpuCacheStats::new(),
            xmm: [[0; 2]; 8],
            #[cfg(feature = "r86chip")]
            chip_counts: crate::chipinterp::Counts::ZERO,
        }
    }

    pub fn reset_bios(&mut self) {
        let null_seg = SegmentCache::new(0, 0, 0, 0);
        let real_seg = SegmentCache::new(0, 0, 0xffff, 0x0093);
        self.regs = [0; 8];
        self.eip = 0x0000_fff0;
        self.eflags = 0x0000_0002;
        self.lazy_flags = LazyFlags::NONE;
        self.cr0 = 0x0000_0010;
        self.cr2 = 0;
        self.cr3 = 0;
        self.cr4 = 0;
        self.pae_pdptrs = [0; 4];
        self.dr = [0; 8];
        self.gdtr = TableReg::empty();
        // The reset IVT is usable before firmware executes LIDT.
        self.idtr = TableReg {
            base: 0,
            limit: 0xffff,
        };
        self.ldtr = 0;
        self.ldtr_cache = null_seg;
        self.tr = 0;
        self.tr_cache = null_seg;
        self.msr_apic_base = 0;
        self.msr_test_ctl = 0;
        self.msr_bios_update_trigger = 0;
        self.msr_bbl_cr_data = [0; 4];
        self.msr_bbl_cr_addr = 0;
        self.msr_bbl_cr_decc = 0;
        self.msr_bbl_cr_ctl = 0;
        self.msr_bbl_cr_trig = 0;
        self.msr_bbl_cr_busy = 0;
        self.msr_bbl_cr_ctl3 = 0;
        self.msr_misc_enable = 0;
        self.msr_perfctr = [0; 2];
        self.msr_evntsel = [0; 2];
        self.msr_mtrr_phys = [0; 16];
        self.msr_mtrr_fix64k_00000 = 0;
        self.msr_mtrr_fix16k = [0; 2];
        self.msr_mtrr_fix4k = [0; 8];
        self.msr_mtrr_def_type = 0;
        self.msr_pat = 0x0007_0406_0007_0406;
        self.msr_mcg_ctl = 0;
        self.msr_mca_ctl = [0; 5];
        self.msr_sysenter_cs = 0;
        self.msr_sysenter_esp = 0;
        self.msr_sysenter_eip = 0;
        self.set_tsc(0);
        self.fpu = FpuState::new();
        self.xmm = [[0; 2]; 8];
        self.segment_override = None;
        self.segments = [real_seg; 6];
        #[cfg(chip_decode)]
        for seg in [
            SegmentReg::Es,
            SegmentReg::Ss,
            SegmentReg::Ds,
            SegmentReg::Fs,
            SegmentReg::Gs,
        ] {
            crate::chipinterp::probe::segment(seg, real_seg);
        }
        #[cfg(arm32_pm16)]
        {
            self.arm_pm16_segments = [[0; 4]; 6];
        }
        self.flat_segment_read_mask = 0;
        self.flat_segment_write_mask = 0;
        #[cfg(feature = "jit")]
        {
            self.jit_based_read_mask = 0;
            self.jit_based_write_mask = 0;
        }
        self.set_seg_cache(
            SegmentReg::Cs,
            SegmentCache::new(0xf000, 0x000f_0000, 0xffff, 0x0093),
        );
        self.halted = false;
        self.interrupt_shadow = false;
        self.interrupt_attention = false;
        self.cache_stats = CpuCacheStats::default();
        self.fetch_cursor.invalidate();
        self.invalidate_translation_context();
    }

    pub fn enter_protected_flat(&mut self, eip: u32, boot_params: u32) {
        let null_seg = SegmentCache::new(0, 0, 0, 0);
        self.regs = [0; 8];
        self.regs[Reg32::Esi as usize] = boot_params;
        self.regs[Reg32::Esp as usize] = 0x0009_0000;
        self.eip = eip;
        self.eflags = 0x0000_0002;
        self.lazy_flags = LazyFlags::NONE;
        self.cr0 = CR0_PE;
        self.cr2 = 0;
        self.cr3 = 0;
        self.cr4 = 0;
        self.dr = [0; 8];
        self.gdtr = TableReg::empty();
        self.idtr = TableReg::empty();
        self.ldtr = 0;
        self.ldtr_cache = null_seg;
        self.tr = 0;
        self.tr_cache = null_seg;
        self.msr_apic_base = 0;
        self.msr_test_ctl = 0;
        self.msr_bios_update_trigger = 0;
        self.msr_bbl_cr_data = [0; 4];
        self.msr_bbl_cr_addr = 0;
        self.msr_bbl_cr_decc = 0;
        self.msr_bbl_cr_ctl = 0;
        self.msr_bbl_cr_trig = 0;
        self.msr_bbl_cr_busy = 0;
        self.msr_bbl_cr_ctl3 = 0;
        self.msr_misc_enable = 0;
        self.msr_perfctr = [0; 2];
        self.msr_evntsel = [0; 2];
        self.msr_mtrr_phys = [0; 16];
        self.msr_mtrr_fix64k_00000 = 0;
        self.msr_mtrr_fix16k = [0; 2];
        self.msr_mtrr_fix4k = [0; 8];
        self.msr_mtrr_def_type = 0;
        self.msr_pat = 0x0007_0406_0007_0406;
        self.msr_mcg_ctl = 0;
        self.msr_mca_ctl = [0; 5];
        self.msr_sysenter_cs = 0;
        self.msr_sysenter_esp = 0;
        self.msr_sysenter_eip = 0;
        self.set_tsc(0);
        self.fpu = FpuState::new();
        self.xmm = [[0; 2]; 8];
        self.segment_override = None;
        self.set_seg_cache(SegmentReg::Cs, SegmentCache::flat(0x10, 0xc09a));
        for seg in [
            SegmentReg::Ds,
            SegmentReg::Es,
            SegmentReg::Ss,
            SegmentReg::Fs,
            SegmentReg::Gs,
        ] {
            self.set_seg_cache(seg, SegmentCache::flat(0x18, 0xc092));
        }
        self.halted = false;
        self.interrupt_shadow = false;
        self.interrupt_attention = false;
        self.cache_stats = CpuCacheStats::default();
        self.fetch_cursor.invalidate();
        self.invalidate_translation_context();
    }

    #[inline(always)]
    pub fn reg(&self, reg: Reg32) -> u32 {
        self.regs[reg as usize]
    }

    #[inline(always)]
    pub fn set_reg(&mut self, reg: Reg32, value: u32) {
        self.regs[reg as usize] = value;
    }

    #[inline(always)]
    pub fn seg(&self, seg: SegmentReg) -> SegmentCache {
        self.segments[seg as usize]
    }

    pub fn segments(&self) -> &[SegmentCache; 6] {
        &self.segments
    }

    #[inline(always)]
    pub fn cpl(&self) -> u8 {
        self.cached_cpl
    }

    /// Deterministic guest time at the current observation boundary.
    #[inline(always)]
    pub fn tsc(&self) -> u64 {
        self.tsc_base
    }

    #[inline(always)]
    pub fn set_tsc(&mut self, value: u64) {
        self.tsc_base = value;
    }

    #[inline(always)]
    pub fn advance_tsc(&mut self, elapsed: u64) {
        self.tsc_base = self.tsc_base.wrapping_add(elapsed);
    }

    /// CPL after loading CS with `selector`. It is CS.RPL only in protected
    /// mode: real mode runs at CPL 0 and virtual-8086 mode at CPL 3, whatever
    /// the selector's low bits. Setting CR0.PE keeps CPL 0 until the next CS
    /// load, so real-mode code at an odd paragraph (CS=0x029E) can still run
    /// LGDT/LLDT and load selectors before its far jump. IRET to V86 loads CS
    /// before VM is set and an interrupt from V86 loads CS before VM clears;
    /// replace_eflags recomputes CPL when VM changes.
    fn mode_cpl(&self, selector: u16) -> u8 {
        if self.cr0 & CR0_PE == 0 {
            0
        } else if self.eflags & CACHE_CONTEXT_EFLAGS_VM != 0 {
            3
        } else {
            (selector & 3) as u8
        }
    }

    #[inline(always)]
    fn select_data_privilege(&mut self, cpl: u8) {
        let user = cpl == 3;
        #[cfg(all(chip_decode, not(feature = "tang-nano20k")))]
        if user != (self.translation_cache.state & LINEAR_TRANSLATION_USER != 0) {
            crate::chipinterp::probe::select_cpl(cpl);
            // Even a round trip completed in the interpreter must reinstall
            // all segment grants before the next translated instruction.
            self.jit_changed_segments = 0x3f;
        }
        self.translation_cache.set_current_user(user);
    }

    /// During task entry, an invalid incoming SS requires a stack switch if
    /// qualification faults. This transient CPL is independent of visible
    /// CS.RPL until SS has been loaded; ordinary CS loads restore the invariant.
    pub(super) fn task_switch_cpl(&mut self, cpl: u8) {
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        crate::chipinterp::native::disable_guest();
        // A qualification fault can enter a handler before the final CS load.
        if (self.cached_cpl == 3) != (cpl == 3) {
            self.invalidate_fetch_translations();
            self.select_data_privilege(cpl);
        }
        self.cached_cpl = cpl;
    }

    /// Commits a segment-cache update together with all derived execution state.
    /// Direct segment mutation would leave permission and fetch caches stale.
    #[inline(always)]
    pub fn set_seg_cache(&mut self, seg: SegmentReg, cache: SegmentCache) {
        #[cfg(any(
            all(
                feature = "jit",
                not(any(
                    a64_jit,
                    rv32_jit,
                    feature = "tang-nano20k",
                    all(feature = "jit-t32", target_arch = "arm")
                ))
            ),
            all(feature = "r86chip-native", target_arch = "riscv32")
        ))]
        let previous = self.segments[seg as usize];
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        if previous != cache {
            crate::chipinterp::native::disable_guest();
        }
        self.segments[seg as usize] = cache;
        #[cfg(chip_decode)]
        crate::chipinterp::probe::segment(seg, cache);
        #[cfg(any(rv32_jit, all(chip_jit, not(feature = "tang-nano20k"))))]
        {
            self.jit_changed_segments |= 1 << seg as u8;
        }
        #[cfg(arm32_pm16)]
        {
            let (rights, base, low, high) = self.jit_data_segment_range(seg);
            self.arm_pm16_segments[seg as usize] = [rights, base, low, high];
        }
        // The interpreter probes the current segment first. The translator
        // takes the change mask above and reinstalls its own grants at entry.
        #[cfg(not(chip_decode))]
        self.update_flat_segment_mask(seg);
        if matches!(seg, SegmentReg::Cs) {
            let was_user = self.cached_cpl == 3;
            self.cached_cpl = self.mode_cpl(cache.selector);
            self.code_default16 = (cache.flags & SEGMENT_FLAG_DEFAULT_BIG) == 0;
            // Fetch translations are linear, not CS-relative. Rebuild the
            // cursor below for the new base/limit; keep translations across
            // INT/IRET/far branches at the same paging privilege. Unlike data
            // translations, fetch entries have no user/supervisor tag.
            if was_user != (self.cached_cpl == 3) {
                self.invalidate_fetch_translations();
            }
            // A64 qualifies CS base/D and checks the live limit. Thumb-2
            // qualifies the base in its context and admits only 32-bit, 4 GiB CS.
            #[cfg(all(
                feature = "jit",
                not(any(
                    a64_jit,
                    rv32_jit,
                    feature = "tang-nano20k",
                    all(feature = "jit-t32", target_arch = "arm")
                ))
            ))]
            if previous.base != cache.base
                || previous.limit != cache.limit
                || (previous.flags ^ cache.flags) & !0x60 != 0
            {
                self.invalidate_jit_fetch_context();
            }
            self.fetch_cursor.invalidate();
            self.select_data_privilege(self.cached_cpl);
        }
    }

    #[inline(always)]
    pub(crate) fn code_default16(&self) -> bool {
        self.code_default16
    }

    #[cfg(any(a64_jit, chip_jit))]
    #[inline(always)]
    pub(crate) fn jit_code_eligible(&self) -> bool {
        let stack32 = self.seg(SegmentReg::Ss).flags & SEGMENT_FLAG_DEFAULT_BIG != 0;
        let supported = if cfg!(chip_jit) {
            !self.code_default16 && stack32
        } else {
            !self.code_default16 || !stack32
        };
        !self.halted
            && self.cr0 & CR0_PE != 0
            && self.eflags & ((1 << 8) | (1 << 17)) == 0
            && supported
    }

    #[cfg(all(a64_jit, feature = "jit-profile"))]
    pub(crate) fn jit_profile_interpreted(&mut self) {
        let eligible = self.jit_code_eligible();
        self.jit_eligible_interpreted += u64::from(eligible);
        let mode = if self.cr0 & CR0_PE == 0 {
            0
        } else if self.eflags & (1 << 17) != 0 {
            1
        } else if self.code_default16 {
            2
        } else if eligible {
            3
        } else {
            4
        };
        self.jit_interpreted_modes[mode] += 1;
    }

    #[inline(always)]
    pub(crate) fn flat_segment_access(&self, seg: SegmentReg, write: bool) -> bool {
        if cfg!(chip_decode) {
            return flat_data_segment(self.seg(seg), write);
        }
        let mask = if write {
            self.flat_segment_write_mask
        } else {
            self.flat_segment_read_mask
        };
        (mask & (1u8 << seg as u8)) != 0
    }

    #[cfg(any(not(chip_decode), test))]
    #[inline(always)]
    pub(crate) fn flat_32bit_stack(&self) -> bool {
        (self.flat_segment_write_mask & FLAT_32BIT_STACK_MASK) != 0
    }

    #[cfg(any(rv32_jit, chip_jit))]
    pub(crate) fn take_jit_changed_segments(&mut self) -> u8 {
        core::mem::take(&mut self.jit_changed_segments)
    }

    #[cfg(feature = "jit")]
    pub(crate) fn jit_segment_masks(&self) -> (u32, u32) {
        // The frame view uses bit 6 for SS's flat 32-bit stack qualification.
        (
            u32::from(self.flat_segment_read_mask)
                | (u32::from(self.flat_segment_write_mask & FLAT_32BIT_STACK_MASK) >> 1),
            u32::from(self.flat_segment_write_mask & 0x3f),
        )
    }

    #[cfg(feature = "jit")]
    pub(crate) fn jit_based_segments(&self) -> ([u32; 2], [u32; 2], u32, u32) {
        (
            [self.seg(SegmentReg::Fs).base, self.seg(SegmentReg::Gs).base],
            [
                self.seg(SegmentReg::Fs).limit,
                self.seg(SegmentReg::Gs).limit,
            ],
            u32::from(self.jit_based_read_mask),
            u32::from(self.jit_based_write_mask),
        )
    }

    /// Checked JIT data access: read/write permission, base, inclusive bounds.
    /// Empty expand-down ranges and unsupported descriptors get no permission.
    #[cfg(any(
        feature = "jit-t32",
        feature = "jit-rv32",
        all(feature = "r86chip", target_arch = "riscv32"),
        all(feature = "jit-arm32-pm16", target_arch = "arm")
    ))]
    pub(crate) fn jit_data_segment_range(&self, seg: SegmentReg) -> (u32, u32, u32, u32) {
        let cache = self.seg(seg);
        let access = cache.flags & 0xff;
        let (low, high) = if access & 0x1c == 0x14 {
            let high = if cache.flags & SEGMENT_FLAG_DEFAULT_BIG != 0 {
                u32::MAX
            } else {
                0xffff
            };
            if cache.limit >= high {
                return (0, cache.base, 0, 0);
            }
            (cache.limit + 1, high)
        } else {
            (0, cache.limit)
        };
        let rights = if seg != SegmentReg::Cs && cache.selector & !3 != 0 && access & 0x18 == 0x10 {
            1 | (access & 2)
        } else {
            0
        };
        (u32::from(rights), cache.base, low, high)
    }

    #[cfg(not(chip_decode))]
    #[cfg_attr(not(any(rv32_jit, chip_jit)), inline(never))]
    #[cfg_attr(any(rv32_jit, chip_jit), inline(always))]
    fn update_flat_segment_mask(&mut self, seg: SegmentReg) {
        let bit = 1u8 << seg as u8;
        self.flat_segment_read_mask &= !bit;
        self.flat_segment_write_mask &= !bit;
        if seg == SegmentReg::Ss {
            self.flat_segment_write_mask &= !FLAT_32BIT_STACK_MASK;
        }
        let cache = self.segments[seg as usize];
        #[cfg(feature = "jit")]
        if cfg!(a64_jit) || matches!(seg, SegmentReg::Fs | SegmentReg::Gs) {
            // Segment loads own qualification, just as for the flat masks.
            // Rechecking descriptors at each native entry duplicates work;
            // emitted scalar accesses still check offset+width before base.
            self.jit_based_read_mask &= !bit;
            self.jit_based_write_mask &= !bit;
            let mut based = cache;
            based.base = 0;
            // Native based accesses check their actual bounds before paging.
            based.limit = u32::MAX;
            #[cfg(a64_jit)]
            {
                based.flags &= !4;
            }
            if flat_data_segment(based, false) {
                self.jit_based_read_mask |= bit;
                if flat_data_segment(based, true) {
                    self.jit_based_write_mask |= bit;
                }
            } else if cfg!(a64_jit)
                && seg == SegmentReg::Cs
                && cache.selector & !3 != 0
                && cache.flags & 0x1a == 0x1a
            {
                // A readable code override is never writable.
                self.jit_based_read_mask |= bit;
            }
        }
        if flat_data_segment(cache, false) {
            self.flat_segment_read_mask |= bit;
        }
        if flat_data_segment(cache, true) {
            self.flat_segment_write_mask |= bit;
            if seg == SegmentReg::Ss && (cache.flags & SEGMENT_FLAG_DEFAULT_BIG) != 0 {
                self.flat_segment_write_mask |= FLAT_32BIT_STACK_MASK;
            }
        }
    }

    #[inline(always)]
    pub fn fetch_cache_lookup(&mut self, linear: LinearAddr) -> Option<FetchCacheHit> {
        let hit = self.fetch_cache.lookup(linear);
        #[cfg(test)]
        if hit.is_some() {
            self.cache_stats.fetch_translation_hits =
                self.cache_stats.fetch_translation_hits.wrapping_add(1);
        }
        hit
    }

    #[inline(always)]
    pub fn fetch_cache_phys(&mut self, linear: LinearAddr) -> Option<PhysAddr> {
        self.fetch_cache_lookup(linear).map(|hit| hit.phys)
    }

    #[inline(always)]
    pub fn fetch_cursor_backing(&mut self, eip: u32, len: u32) -> Option<BackingToken> {
        self.fetch_cursor.take(eip, len)
    }

    #[inline(always)]
    pub fn fetch_cursor_backing_u8(&self, eip: u32) -> Option<BackingToken> {
        self.fetch_cursor.take_u8(eip)
    }

    #[inline(always)]
    pub fn fetch_cursor_backing_u16(&self, eip: u32) -> Option<BackingToken> {
        self.fetch_cursor.take_u16(eip)
    }

    #[inline(always)]
    pub fn fetch_cursor_backing_u32(&self, eip: u32) -> Option<BackingToken> {
        self.fetch_cursor.take_u32(eip)
    }

    #[inline(always)]
    pub fn fill_fetch_cursor_after(
        &mut self,
        eip: u32,
        backing: BackingToken,
        len: u32,
        window_len: u32,
    ) {
        // The chip's HostBus qualifies the entire linear page. Include
        // earlier branch targets on it without extending past CS offset 0.
        #[cfg(chip_jit)]
        let (eip, backing, window_len) = {
            let back = eip.min(self.seg(SegmentReg::Cs).base.wrapping_add(eip) & 4095);
            (
                eip - back,
                BackingToken(backing.0 - u64::from(back)),
                window_len + back,
            )
        };
        self.fetch_cursor.fill_after(eip, backing, len, window_len);
        #[cfg(chip_jit)]
        self.fetch_cursor.publish(self.code_default16());
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        crate::chipinterp::native::publish_fetch(self, eip, backing);
    }

    #[inline(always)]
    pub fn fill_fetch_cache(&mut self, linear: LinearAddr, phys: PhysAddr) {
        self.fill_fetch_cache_with_backing(linear, phys, BackingToken(phys.0), false);
    }

    #[inline(always)]
    pub fn fill_fetch_cache_with_backing(
        &mut self,
        linear: LinearAddr,
        phys: PhysAddr,
        backing: BackingToken,
        global: bool,
    ) {
        // A compiled transfer can bypass lookup, but it cannot extend
        // the lifetime of a paged fetch past a conflicting fill. The next
        // visit may have to set A again. Drop the old cursor as well.
        #[cfg(feature = "jit")]
        if self.cr0 & CR0_PG != 0 {
            let old = self.fetch_cache.entries[FetchCache::slot(linear)];
            if old.valid_for(self.fetch_cache.generation)
                && (old.tag as u32 ^ linear.0) & FETCH_PAGE_MASK != 0
            {
                self.fetch_cursor.invalidate();
                // Chip lookup can resume bank 1 immediately. The jump
                // table and return stack share one flush instruction.
                #[cfg(chip_jit)]
                crate::chipjit::native::invalidate_jumps(self, old.tag as u32, FETCH_PAGE_MASK);
                #[cfg(not(chip_jit))]
                self.invalidate_jit_fetch_range(old.tag as u32, FETCH_PAGE_MASK);
            }
        }
        self.fetch_cache.fill(linear, phys, backing, global);
        #[cfg(test)]
        {
            self.cache_stats.fetch_translation_fills =
                self.cache_stats.fetch_translation_fills.wrapping_add(1);
        }
    }

    #[inline]
    pub fn invalidate_fetch_cache(&mut self) {
        #[cfg(feature = "jit")]
        self.invalidate_jit_fetch_context();
        self.invalidate_fetch_translations();
    }

    #[cfg(feature = "jit")]
    #[inline]
    fn invalidate_jit_fetch_context(&mut self) {
        self.jit_invalidated_range = None;
        self.jit_mapping_epoch = self
            .jit_mapping_epoch
            .checked_add(1)
            .expect("JIT mapping epoch exhausted");
        self.jit_global_epoch = self.jit_mapping_epoch;
    }

    #[cfg(feature = "jit")]
    fn invalidate_jit_fetch_range(&mut self, base: u32, mask: u32) {
        let range = (base, mask);
        match self.jit_invalidated_range {
            None => self.jit_invalidated_range = Some(range),
            Some(previous) if previous == range => {}
            // Coalesce several pending link invalidations without
            // evicting unrelated interpreter fetch translations.
            Some(_) => self.invalidate_jit_fetch_context(),
        }
    }

    #[inline]
    fn invalidate_fetch_translations(&mut self) {
        if self.fetch_cache.is_valid() {
            #[cfg(test)]
            {
                self.cache_stats.fetch_translation_invalidations = self
                    .cache_stats
                    .fetch_translation_invalidations
                    .wrapping_add(1);
            }
            self.fetch_cache.invalidate();
        }
        // An interpreter-only ROM cursor has no fetch-cache row.
        self.fetch_cursor.invalidate();
    }

    #[cfg(any(
        rv32_jit,
        all(feature = "jit", target_arch = "arm"),
        all(feature = "r86chip", target_arch = "riscv32"),
        any(all(feature = "wasm-jit", target_arch = "wasm32"), a64_jit)
    ))]
    pub(crate) fn jit_mapping_epoch(&self) -> u64 {
        self.jit_mapping_epoch
    }

    #[cfg(any(rv32_jit, all(feature = "jit", target_arch = "arm"), a64_jit))]
    pub(crate) fn jit_global_epoch(&self) -> u64 {
        self.jit_global_epoch
    }

    #[cfg(any(
        rv32_jit,
        all(feature = "jit", target_arch = "arm"),
        all(feature = "wasm-jit", target_arch = "wasm32"),
        a64_jit
    ))]
    pub(crate) fn fetch_translation_is_global(&self, linear: LinearAddr) -> bool {
        self.fetch_cache.global_entries & (1 << FetchCache::slot(linear)) != 0
    }

    #[cfg(any(
        rv32_jit,
        all(feature = "jit", target_arch = "arm"),
        all(feature = "r86chip", target_arch = "riscv32"),
        any(all(feature = "wasm-jit", target_arch = "wasm32"), a64_jit)
    ))]
    pub(crate) fn take_jit_invalidated_range(&mut self) -> Option<(u32, u32)> {
        self.jit_invalidated_range.take()
    }

    #[inline]
    pub fn invalidate_fetch_cache_for_phys_write(&mut self, write: PhysWrite) {
        if self.fetch_cache.invalidate_for_phys_write(write) {
            self.fetch_cursor.invalidate();
            #[cfg(test)]
            {
                self.cache_stats.fetch_translation_invalidations = self
                    .cache_stats
                    .fetch_translation_invalidations
                    .wrapping_add(1);
            }
        }
    }

    #[inline]
    pub fn invalidate_fetch_cache_for_phys_range(&mut self, addr: PhysAddr, len: u32) {
        if self.fetch_cache.invalidate_for_phys_range(addr, len) {
            self.fetch_cursor.invalidate();
            #[cfg(test)]
            {
                self.cache_stats.fetch_translation_invalidations = self
                    .cache_stats
                    .fetch_translation_invalidations
                    .wrapping_add(1);
            }
        }
    }

    #[inline(always)]
    pub fn cached_read_translation(
        &mut self,
        linear: LinearAddr,
        user: bool,
    ) -> Option<BackingToken> {
        let backing = self.translation_cache.lookup(linear, user, false);
        #[cfg(test)]
        if backing.is_some() {
            self.cache_stats.linear_translation_hits =
                self.cache_stats.linear_translation_hits.wrapping_add(1);
        }
        backing
    }

    // A JIT service queries both rights before publishing the final grant.
    // Leave the hardware row untouched during these software lookups.
    #[cfg(any(test, chip_jit))]
    #[inline(always)]
    pub(crate) fn cached_current_read_translation(
        &self,
        linear: LinearAddr,
    ) -> Option<BackingToken> {
        self.translation_cache.lookup_current_read(linear)
    }

    #[inline(always)]
    pub(crate) fn cached_current_write_translation(
        &self,
        linear: LinearAddr,
    ) -> Option<BackingToken> {
        self.translation_cache.lookup_current_write(linear)
    }

    #[inline(always)]
    pub(super) fn cached_current_scalar(
        &mut self,
        linear: LinearAddr,
        len: u32,
        write: bool,
    ) -> Option<BackingToken> {
        debug_assert!(matches!(len, 1 | 2 | 4));
        let cache = &self.translation_cache;
        let backing =
            if cfg!(any(feature = "neststation", chip_jit)) && !cfg!(feature = "r86chip-native") {
                // Index by the first byte and compare the last byte's page.
                // Adjacent pages use distinct slots even at a 32-bit wrap.
                let last = linear.0.wrapping_add(len - 1);
                cache.lookup_row(linear, last, cache.state, write)
            } else if (linear.0 & 4095) + len > 4096 {
                None
            } else if write {
                cache.lookup_current_write(linear)
            } else {
                cache.lookup_current_read(linear)
            };
        // A privilege transition may clear the chip table while this
        // software row stays live. Only restore current-CPL scalar hits.
        #[cfg(chip_decode)]
        if let Some(token) = backing {
            let row = cache.entries[LinearTranslationCache::slot(linear)];
            if row.bias & 4095 == 0 {
                crate::chipinterp::probe::publish(linear.0, token, row.write_tag == row.tag);
            }
        }
        #[cfg(test)]
        if backing.is_some() {
            self.cache_stats.linear_translation_hits =
                self.cache_stats.linear_translation_hits.wrapping_add(1);
        }
        backing
    }

    #[inline(always)]
    pub fn cached_write_translation(
        &mut self,
        linear: LinearAddr,
        user: bool,
    ) -> Option<BackingToken> {
        let backing = self.translation_cache.lookup(linear, user, true);
        #[cfg(test)]
        if backing.is_some() {
            self.cache_stats.linear_translation_hits =
                self.cache_stats.linear_translation_hits.wrapping_add(1);
        }
        backing
    }

    #[inline(always)]
    pub fn fill_cached_read_translation(
        &mut self,
        linear: LinearAddr,
        backing: BackingToken,
        user: bool,
    ) {
        self.translation_cache.fill(linear, backing, user, false);
        #[cfg(test)]
        {
            self.cache_stats.linear_translation_fills =
                self.cache_stats.linear_translation_fills.wrapping_add(1);
        }
    }

    #[inline(always)]
    pub fn fill_cached_write_translation(
        &mut self,
        linear: LinearAddr,
        backing: BackingToken,
        user: bool,
    ) {
        self.translation_cache.fill(linear, backing, user, true);
        #[cfg(test)]
        {
            self.cache_stats.linear_translation_fills =
                self.cache_stats.linear_translation_fills.wrapping_add(1);
        }
    }

    #[inline]
    pub fn invalidate_translation_cache(&mut self) {
        #[cfg(test)]
        {
            self.cache_stats.linear_translation_invalidations = self
                .cache_stats
                .linear_translation_invalidations
                .wrapping_add(1);
        }
        self.translation_cache.invalidate();
    }

    #[inline(never)]
    pub fn invalidate_translation_context(&mut self) {
        #[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
        crate::chipinterp::native::disable_guest();
        self.invalidate_fetch_cache();
        self.invalidate_translation_cache();
        self.large_translation_regions.fill(0);
    }

    pub(crate) fn invalidate_ioram_translations(&mut self) {
        // Device data grants never certify instruction fetch. Retire their
        // shared rows, resident rechecks and any hardware data grants.
        // Keep execute links qualified. Changes to executable backing (PAM,
        // PCI decode, A20) use invalidate_translation_context instead.
        self.translation_cache.invalidate_ioram();
    }

    /// CR3 reload retires nonglobal translations. Preserve global rows by
    /// retagging the small recorded set here, keeping ordinary hits unchanged.
    /// INVLPG, CR0 paging/permission changes and CR4 paging changes still expire
    /// globals. v86 agrees: cpu.rs keeps globals on CR3 and flushes them on CR0
    /// PG/WP; instructions_0f.rs flushes them on CR4 PGE/PSE/PAE changes.
    pub(crate) fn invalidate_non_global_translations(&mut self) {
        if self.cr4 & CR4_PGE == 0 {
            self.invalidate_fetch_cache();
            self.translation_cache.invalidate_for_cr3();
            self.large_translation_regions.fill(0);
            return;
        }
        #[cfg(feature = "jit")]
        {
            self.jit_mapping_epoch = self
                .jit_mapping_epoch
                .checked_add(1)
                .expect("JIT mapping epoch exhausted");
        }
        self.fetch_cache.invalidate_non_global();
        self.fetch_cursor.invalidate();
        self.translation_cache.invalidate_non_global();
        // Keep large-page hints: globals can still contain cached pieces.
    }

    pub(crate) fn mark_cached_translation_global(&mut self, linear: LinearAddr, global: bool) {
        let slot = LinearTranslationCache::slot(linear);
        if global {
            self.translation_cache.global_entries[slot / TRANSLATION_WORD_BITS] |=
                1 << (slot % TRANSLATION_WORD_BITS);
        }
    }

    #[cfg(jit_rechecks)]
    pub(crate) fn record_translation_recheck(
        &mut self,
        linear: LinearAddr,
        pte_token: BackingToken,
        words: [u32; 2],
    ) {
        self.translation_cache.rechecks[LinearTranslationCache::slot(linear)] =
            TranslationRecheck {
                context: self.translation_cache.recheck_context,
                pte_token: pte_token.0,
                pde: words[0],
                pte: words[1],
            };
    }

    #[cfg(jit_rechecks)]
    pub(crate) fn record_fetch_recheck(
        &mut self,
        linear: LinearAddr,
        pte_token: BackingToken,
        words: [u32; 2],
    ) {
        self.fetch_cache.rechecks[FetchCache::slot(linear)] = TranslationRecheck {
            context: self.translation_cache.recheck_context,
            pte_token: pte_token.0,
            pde: words[0],
            pte: words[1],
        };
    }

    #[cfg(a64_jit)]
    pub(crate) fn fetch_recheck(&self, linear: LinearAddr) -> TranslationRecheck {
        self.fetch_cache.rechecks[FetchCache::slot(linear)]
    }

    /// The JIT adapter has already validated this exact execute page/context.
    /// Restore its ordinary fetch entry without a second walk or new A/D work.
    #[cfg(a64_jit)]
    pub(crate) fn restore_fetch_translation(
        &mut self,
        linear: LinearAddr,
        hit: FetchCacheHit,
        global: bool,
        recheck: TranslationRecheck,
    ) {
        self.fill_fetch_cache_with_backing(linear, hit.phys, hit.backing, global);
        self.fetch_cache.rechecks[FetchCache::slot(linear)] = recheck;
    }

    pub(crate) fn note_large_translation(&mut self, linear: LinearAddr) {
        let region = (linear.0 >> 22) as usize;
        self.large_translation_regions[region >> 6] |= 1 << (region & 63);
    }

    /// INVLPG expires the addressed translation, including all cached pieces
    /// of a large page. Unrelated pages retain their checked mappings. v86
    /// cpu.rs invlpg clears only the addressed 4 KiB slot.
    pub fn invalidate_translation_page(&mut self, linear: LinearAddr) {
        let region = (linear.0 >> 22) as usize;
        let large = self.large_translation_regions[region >> 6] & (1 << (region & 63)) != 0;
        let mask = if large { 0xffc0_0000 } else { FETCH_PAGE_MASK };
        let base = linear.0 & mask;
        self.large_translation_regions[region >> 6] &= !(1 << (region & 63));
        let _invalidated = self.fetch_cache.invalidate_linear_range(base, mask);
        self.fetch_cursor.invalidate();
        self.translation_cache.invalidate_linear_range(base, mask);
        #[cfg(test)]
        {
            self.cache_stats.linear_translation_invalidations += 1;
            self.cache_stats.fetch_translation_invalidations += u64::from(_invalidated);
        }
        #[cfg(feature = "jit")]
        self.invalidate_jit_fetch_range(base, mask);
    }

    #[inline(always)]
    pub fn flag(&self, mask: u32) -> bool {
        #[cfg(not(all(feature = "r86chip-flags", target_arch = "riscv32")))]
        if self.lazy_flags.pending() && (mask & EFLAGS_STATUS_MASK) != 0 {
            if mask.count_ones() == 1 {
                return self.lazy_flags.flag(self.eflags, mask);
            }
            return (self.effective_eflags() & mask) != 0;
        }
        (self.eflags & mask) != 0
    }

    #[inline(always)]
    pub fn effective_eflags(&self) -> u32 {
        #[cfg(all(feature = "r86chip-flags", target_arch = "riscv32"))]
        {
            return self.eflags | 2;
        }
        #[cfg(not(all(feature = "r86chip-flags", target_arch = "riscv32")))]
        if self.lazy_flags.pending() {
            self.lazy_flags.materialized(self.eflags)
        } else {
            self.eflags | 0x0000_0002
        }
    }

    #[inline]
    pub fn materialize_flags(&mut self) {
        #[cfg(not(all(feature = "r86chip-flags", target_arch = "riscv32")))]
        if self.lazy_flags.pending() {
            self.eflags = self.lazy_flags.materialized(self.eflags);
            self.lazy_flags = LazyFlags::NONE;
        }
    }

    #[inline]
    pub fn replace_eflags(&mut self, value: u32) {
        let was_interruptible = self.maskable_interrupts_enabled();
        let vm_changed = ((self.eflags ^ value) & CACHE_CONTEXT_EFLAGS_VM) != 0;
        self.eflags = value | 0x0000_0002;
        self.lazy_flags = LazyFlags::NONE;
        if !was_interruptible && self.maskable_interrupts_enabled() {
            self.interrupt_attention = true;
        }
        if vm_changed {
            self.cached_cpl = self.mode_cpl(self.segments[SegmentReg::Cs as usize].selector);
            self.select_data_privilege(self.cached_cpl);
            self.invalidate_translation_context();
        }
    }

    /// Native blocks may commit POPF/CLI/STI but never change VM. A64's quiet
    /// invocation may continue after IF rises; other cases exit for attention.
    /// The adapter consumes any STI shadow exit before the machine observes IF.
    #[cfg(feature = "jit")]
    #[inline]
    pub(crate) fn jit_commit_flags(&mut self, value: u32) {
        debug_assert_eq!((self.eflags ^ value) & CACHE_CONTEXT_EFLAGS_VM, 0);
        if self.eflags & EFLAGS_IF == 0 && value & EFLAGS_IF != 0 {
            self.interrupt_attention = true;
        }
        self.eflags = value | 2;
        self.lazy_flags = LazyFlags::NONE;
    }

    #[inline]
    pub fn set_flag(&mut self, mask: u32, set: bool) {
        debug_assert_eq!(mask & CACHE_CONTEXT_EFLAGS_VM, 0);
        let track_interruptibility = (mask & EFLAGS_IF) != 0;
        let was_interruptible = track_interruptibility && self.maskable_interrupts_enabled();
        if (mask & EFLAGS_STATUS_MASK) != 0 {
            self.materialize_flags();
        }
        if set {
            self.eflags |= mask;
        } else {
            self.eflags &= !mask;
        }
        self.eflags |= 0x0000_0002;
        if track_interruptibility && !was_interruptible && self.maskable_interrupts_enabled() {
            self.interrupt_attention = true;
        }
    }

    /// Pass pending arithmetic through the Wasm ABI without computing flags
    /// which its first instruction may overwrite.
    #[cfg(all(feature = "wasm-jit", any(test, target_arch = "wasm32")))]
    #[inline]
    pub(crate) fn jit_arithmetic(&self) -> (u32, u32, u32, u32) {
        (
            self.eflags | 2,
            self.lazy_flags.lhs,
            self.lazy_flags.result,
            self.lazy_flags.kind,
        )
    }

    /// Import the same compact lazy record used by the shared interpreter.
    /// Generated code has already width-masked lhs/result and cannot change VM.
    /// No operand-width switch or temporary materialization is needed here.
    #[cfg(all(feature = "wasm-jit", any(test, target_arch = "wasm32")))]
    #[inline]
    pub(crate) fn jit_commit_arithmetic(&mut self, flags: u32, lhs: u32, result: u32, kind: u32) {
        debug_assert_eq!((self.eflags ^ flags) & CACHE_CONTEXT_EFLAGS_VM, 0);
        debug_assert!(
            kind == 0
                || (matches!(kind >> 8, 7 | 15 | 31)
                    && matches!(kind & 31, 1..=6 | 18 | 20)
                    && kind & !0x1f5f == 0)
        );
        if self.eflags & EFLAGS_IF == 0 && flags & EFLAGS_IF != 0 {
            self.interrupt_attention = true;
        }
        self.eflags = flags | 2;
        self.lazy_flags = LazyFlags { lhs, result, kind };
    }

    #[inline(always)]
    pub fn maskable_interrupts_enabled(&self) -> bool {
        self.flag(EFLAGS_IF) && !self.interrupt_shadow
    }

    #[inline(always)]
    pub fn interrupt_shadow(&self) -> bool {
        self.interrupt_shadow
    }

    #[inline(always)]
    pub fn restore_interrupt_shadow(&mut self, inhibited: bool) {
        self.interrupt_shadow = inhibited;
        self.interrupt_attention = false;
    }

    #[inline(always)]
    pub(crate) fn begin_instruction(&mut self) {
        self.interrupt_attention = self.interrupt_shadow && (self.eflags & EFLAGS_IF) != 0;
        self.interrupt_shadow = false;
    }

    #[inline(always)]
    pub(crate) fn inhibit_maskable_interrupts(&mut self) {
        self.interrupt_shadow = true;
        self.interrupt_attention = false;
    }

    #[inline(always)]
    pub(crate) fn was_interruptible_before_instruction(&self) -> bool {
        !self.interrupt_attention && self.maskable_interrupts_enabled()
    }

    /// The x86 semantic caller chooses the commit point (after a successful
    /// faultable write for memory ALU operations). Chip status calculation is
    /// eager; Cpu remains the sole authoritative EFLAGS owner. No handler ABI
    /// or live hardware flag value crosses a Rust call.
    #[inline(always)]
    fn install_flags(&mut self, flags: LazyFlags) {
        self.install_alu_flags(flags, 0);
    }

    // XALU takes the original operands. Lazy hosts recover rhs from the
    // truncated result only when a flag reader actually needs it.
    #[inline(always)]
    fn install_alu_flags(&mut self, flags: LazyFlags, _rhs: u32) {
        #[cfg(not(all(feature = "r86chip-flags", target_arch = "riscv32")))]
        {
            self.lazy_flags = flags;
        }
        #[cfg(all(feature = "r86chip-flags", target_arch = "riscv32"))]
        {
            self.eflags = flags.chip_eflags(self.eflags | 2, _rhs);
        }
    }

    #[inline(always)]
    pub fn set_logic_flags8(&mut self, result: u8) {
        self.install_flags(LazyFlags::new(LazyFlags::LOGIC, 8, 0, result as u32, 0));
    }

    #[inline(always)]
    pub fn set_logic_flags16(&mut self, result: u16) {
        self.install_flags(LazyFlags::new(LazyFlags::LOGIC, 16, 0, result as u32, 0));
    }

    #[inline(always)]
    pub fn set_logic_flags32(&mut self, result: u32) {
        self.install_flags(LazyFlags::new(LazyFlags::LOGIC, 32, 0, result as u32, 0));
    }

    #[inline(always)]
    pub fn set_add_flags8(&mut self, lhs: u8, rhs: u8, result: u8) {
        let flags = LazyFlags::new(LazyFlags::ADD, 8, lhs as u32, result as u32, 0);
        self.install_alu_flags(flags, rhs as u32);
    }

    #[inline(always)]
    pub fn set_add_flags16(&mut self, lhs: u16, rhs: u16, result: u16) {
        let flags = LazyFlags::new(LazyFlags::ADD, 16, lhs as u32, result as u32, 0);
        self.install_alu_flags(flags, rhs as u32);
    }

    #[inline(always)]
    pub fn set_add_flags32(&mut self, lhs: u32, rhs: u32, result: u32) {
        let flags = LazyFlags::new(LazyFlags::ADD, 32, lhs, result, 0);
        self.install_alu_flags(flags, rhs);
    }

    #[inline(always)]
    pub fn set_adc_flags8(&mut self, lhs: u8, rhs: u8, carry: u8, result: u8) {
        let flags = LazyFlags::new(LazyFlags::ADC, 8, lhs as u32, result as u32, carry as u32);
        self.install_alu_flags(flags, rhs as u32);
    }

    #[inline(always)]
    pub fn set_adc_flags16(&mut self, lhs: u16, rhs: u16, carry: u16, result: u16) {
        let flags = LazyFlags::new(LazyFlags::ADC, 16, lhs as u32, result as u32, carry as u32);
        self.install_alu_flags(flags, rhs as u32);
    }

    #[inline(always)]
    pub fn set_adc_flags32(&mut self, lhs: u32, rhs: u32, carry: u32, result: u32) {
        let flags = LazyFlags::new(LazyFlags::ADC, 32, lhs, result, carry);
        self.install_alu_flags(flags, rhs);
    }

    #[inline(always)]
    pub fn set_sub_flags8(&mut self, lhs: u8, rhs: u8, result: u8) {
        let flags = LazyFlags::new(LazyFlags::SUB, 8, lhs as u32, result as u32, 0);
        self.install_alu_flags(flags, rhs as u32);
    }

    #[inline(always)]
    pub fn set_sub_flags16(&mut self, lhs: u16, rhs: u16, result: u16) {
        let flags = LazyFlags::new(LazyFlags::SUB, 16, lhs as u32, result as u32, 0);
        self.install_alu_flags(flags, rhs as u32);
    }

    #[inline(always)]
    pub fn set_sub_flags32(&mut self, lhs: u32, rhs: u32, result: u32) {
        let flags = LazyFlags::new(LazyFlags::SUB, 32, lhs, result, 0);
        self.install_alu_flags(flags, rhs);
    }

    #[inline(always)]
    pub fn set_sbb_flags8(&mut self, lhs: u8, rhs: u8, carry: u8, result: u8) {
        let flags = LazyFlags::new(LazyFlags::SBB, 8, lhs as u32, result as u32, carry as u32);
        self.install_alu_flags(flags, rhs as u32);
    }

    #[inline(always)]
    pub fn set_sbb_flags16(&mut self, lhs: u16, rhs: u16, carry: u16, result: u16) {
        let flags = LazyFlags::new(LazyFlags::SBB, 16, lhs as u32, result as u32, carry as u32);
        self.install_alu_flags(flags, rhs as u32);
    }

    #[inline(always)]
    pub fn set_sbb_flags32(&mut self, lhs: u32, rhs: u32, carry: u32, result: u32) {
        let flags = LazyFlags::new(LazyFlags::SBB, 32, lhs, result, carry);
        self.install_alu_flags(flags, rhs);
    }

    #[inline(always)]
    pub fn set_shift_flags8(&mut self, result: u8, carry: bool, overflow: bool) {
        self.install_flags(LazyFlags::new(
            LazyFlags::SHIFT,
            8,
            overflow as u32,
            result as u32,
            carry as u32,
        ));
    }

    #[inline(always)]
    pub fn set_shift_flags16(&mut self, result: u16, carry: bool, overflow: bool) {
        self.install_flags(LazyFlags::new(
            LazyFlags::SHIFT,
            16,
            overflow as u32,
            result as u32,
            carry as u32,
        ));
    }

    #[inline(always)]
    pub fn set_shift_flags32(&mut self, result: u32, carry: bool, overflow: bool) {
        self.install_flags(LazyFlags::new(
            LazyFlags::SHIFT,
            32,
            overflow as u32,
            result as u32,
            carry as u32,
        ));
    }

    #[inline(always)]
    pub fn set_inc_flags8(&mut self, lhs: u8, result: u8) {
        // Only carry survives; the next arithmetic record owns other status bits.
        self.eflags = (self.eflags & !EFLAGS_CF) | u32::from(self.flag(EFLAGS_CF));
        self.install_flags(LazyFlags::new(
            LazyFlags::ADD | LazyFlags::KEEP_CF,
            8,
            lhs as u32,
            result as u32,
            0,
        ));
    }

    #[inline(always)]
    pub fn set_inc_flags16(&mut self, lhs: u16, result: u16) {
        // Only carry survives; the next arithmetic record owns other status bits.
        self.eflags = (self.eflags & !EFLAGS_CF) | u32::from(self.flag(EFLAGS_CF));
        self.install_flags(LazyFlags::new(
            LazyFlags::ADD | LazyFlags::KEEP_CF,
            16,
            lhs as u32,
            result as u32,
            0,
        ));
    }

    #[inline(always)]
    pub fn set_inc_flags32(&mut self, lhs: u32, result: u32) {
        // Only carry survives; the next arithmetic record owns other status bits.
        self.eflags = (self.eflags & !EFLAGS_CF) | u32::from(self.flag(EFLAGS_CF));
        self.install_flags(LazyFlags::new(
            LazyFlags::ADD | LazyFlags::KEEP_CF,
            32,
            lhs as u32,
            result as u32,
            0,
        ));
    }

    #[inline(always)]
    pub fn set_dec_flags8(&mut self, lhs: u8, result: u8) {
        // Only carry survives; the next arithmetic record owns other status bits.
        self.eflags = (self.eflags & !EFLAGS_CF) | u32::from(self.flag(EFLAGS_CF));
        self.install_flags(LazyFlags::new(
            LazyFlags::SUB | LazyFlags::KEEP_CF,
            8,
            lhs as u32,
            result as u32,
            0,
        ));
    }

    #[inline(always)]
    pub fn set_dec_flags16(&mut self, lhs: u16, result: u16) {
        // Only carry survives; the next arithmetic record owns other status bits.
        self.eflags = (self.eflags & !EFLAGS_CF) | u32::from(self.flag(EFLAGS_CF));
        self.install_flags(LazyFlags::new(
            LazyFlags::SUB | LazyFlags::KEEP_CF,
            16,
            lhs as u32,
            result as u32,
            0,
        ));
    }

    #[inline(always)]
    pub fn set_dec_flags32(&mut self, lhs: u32, result: u32) {
        // Only carry survives; the next arithmetic record owns other status bits.
        self.eflags = (self.eflags & !EFLAGS_CF) | u32::from(self.flag(EFLAGS_CF));
        self.install_flags(LazyFlags::new(
            LazyFlags::SUB | LazyFlags::KEEP_CF,
            32,
            lhs as u32,
            result as u32,
            0,
        ));
    }
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn flat_data_segment(cache: SegmentCache, write: bool) -> bool {
    let access = (cache.flags & 0x00ff) as u8;
    // A full-limit expand-down segment is empty, not flat RAM, so it stays on
    // the checked segment path (v86 cpu.rs get_seg models no expand-down bounds).
    let data = (access & 0x1c) == 0x10;
    let writable = (access & 0x02) != 0;
    cache.base == 0
        && cache.limit == u32::MAX
        && (cache.selector & !3) != 0
        && data
        && (!write || writable)
}

#[inline(always)]
#[cfg(not(all(feature = "r86chip-flags", target_arch = "riscv32")))]
fn parity8(value: u8) -> bool {
    let folded = value ^ (value >> 4);
    ((0x9669u16 >> (folded & 0x0f)) & 1) != 0
}

#[inline]
#[cfg(not(all(feature = "r86chip-flags", target_arch = "riscv32")))]
fn flag_bit(mask: u32, set: bool) -> u32 {
    mask & 0u32.wrapping_sub(set as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flag(cpu: &Cpu, mask: u32) -> bool {
        cpu.flag(mask)
    }

    fn status_flags() -> u32 {
        EFLAGS_CF | EFLAGS_PF | EFLAGS_AF | EFLAGS_ZF | EFLAGS_SF | EFLAGS_OF
    }

    #[test]
    fn fetch_cache_range_invalidation_covers_middle_pages() {
        let mut cpu = Cpu::new();

        cpu.fill_fetch_cache(LinearAddr(0x0000), PhysAddr(0x0000));
        cpu.fill_fetch_cache(LinearAddr(0x1000), PhysAddr(0x1000));
        cpu.fill_fetch_cache(LinearAddr(0x2000), PhysAddr(0x2000));
        cpu.fill_fetch_cache(LinearAddr(0x3000), PhysAddr(0x3000));

        cpu.invalidate_fetch_cache_for_phys_range(PhysAddr(0x1800), 0x1800);

        assert_eq!(
            cpu.fetch_cache_phys(LinearAddr(0x0000)),
            Some(PhysAddr(0x0000))
        );
        assert_eq!(cpu.fetch_cache_phys(LinearAddr(0x1000)), None);
        assert_eq!(cpu.fetch_cache_phys(LinearAddr(0x2000)), None);
        assert_eq!(
            cpu.fetch_cache_phys(LinearAddr(0x3000)),
            Some(PhysAddr(0x3000))
        );
    }

    #[test]
    fn fetch_cache_keeps_opaque_backing_token_alignment() {
        let mut cpu = Cpu::new();
        let linear = LinearAddr(0x1234);
        let phys = PhysAddr(0x5234);
        let backing = BackingToken(0x1000_0077);

        cpu.fill_fetch_cache_with_backing(linear, phys, backing, false);

        let hit = cpu.fetch_cache_lookup(LinearAddr(0x13ab)).unwrap();
        assert_eq!(hit.phys, PhysAddr(0x53ab));
        assert_eq!(hit.backing, BackingToken(0x1000_01ee));
    }

    #[test]
    fn fetch_cache_filter_alias_needs_an_exact_physical_match() {
        let mut cpu = Cpu::new();
        let low = 0x3f000;
        let high = low + (FETCH_PHYS_FILTER_BITS << 12);
        cpu.fill_fetch_cache(LinearAddr(0x1000), PhysAddr(low));
        cpu.fill_fetch_cache(LinearAddr(0x2000), PhysAddr(high));
        cpu.invalidate_fetch_cache_for_phys_range(PhysAddr(low + 4095), 1);
        assert_eq!(cpu.fetch_cache_phys(LinearAddr(0x1000)), None);
        assert_eq!(
            cpu.fetch_cache_phys(LinearAddr(0x2000)),
            Some(PhysAddr(high))
        );
        cpu.invalidate_fetch_cache_for_phys_range(PhysAddr(high), 1);
        assert_eq!(cpu.fetch_cache_phys(LinearAddr(0x2000)), None);
    }

    #[test]
    fn fetch_cache_invalidation_rejects_old_mapping() {
        let mut cache = FetchCache::new();
        let linear = LinearAddr(0x1234);
        cache.fill(linear, PhysAddr(0x5234), BackingToken(0x1000_0077), false);
        assert_eq!(cache.lookup(linear).unwrap().phys, PhysAddr(0x5234));

        cache.invalidate();

        assert_eq!(cache.lookup(linear), None);
    }

    #[test]
    fn fetch_cache_replacement_preserves_invalidation_of_current_mapping() {
        let mut cache = FetchCache::new();
        let first_linear = LinearAddr(0x1234);
        let colliding_linear = LinearAddr(0x1234 + ((FETCH_CACHE_SLOTS as u32) << 12));
        let first_phys = PhysAddr(0x5234);
        let second_phys = PhysAddr(0x9234);

        cache.fill(first_linear, first_phys, BackingToken(0x10_0234), false);
        cache.fill(
            colliding_linear,
            second_phys,
            BackingToken(0x20_0234),
            false,
        );

        assert_eq!(cache.lookup(first_linear), None);
        assert!(cache.lookup(colliding_linear).is_some());
        assert!(!cache.invalidate_for_phys_range(PhysAddr(0x5000), 1));
        assert!(cache.lookup(colliding_linear).is_some());
        assert!(cache.invalidate_for_phys_range(PhysAddr(0x9000), 1));
        assert_eq!(cache.lookup(colliding_linear), None);
    }

    #[test]
    fn vm86_flag_change_invalidates_translation_context() {
        let mut cpu = Cpu::new();
        let linear = LinearAddr(0x1234);
        cpu.fill_fetch_cache(linear, PhysAddr(0x5234));
        cpu.fill_cached_read_translation(linear, BackingToken(0x9234), false);

        cpu.replace_eflags(cpu.eflags | CACHE_CONTEXT_EFLAGS_VM);

        assert_eq!(cpu.fetch_cache_lookup(linear), None);
        assert_eq!(cpu.cached_read_translation(linear, false), None);
    }

    #[test]
    fn scalar_translation_rejects_split_and_wrapping_ranges() {
        let mut cpu = Cpu::new();
        for page in [0x1000u32, 0xffff_f000] {
            let next = page.wrapping_add(4096);
            cpu.fill_cached_write_translation(LinearAddr(page), BackingToken(0x8000), false);
            cpu.fill_cached_write_translation(LinearAddr(next), BackingToken(0x9000), false);
            for len in [2, 4] {
                for write in [false, true] {
                    let at = LinearAddr(page + (4096 - len));
                    assert_eq!(
                        cpu.cached_current_scalar(at, len, write),
                        Some(BackingToken(0x9000 - u64::from(len))),
                    );
                    assert_eq!(
                        cpu.cached_current_scalar(LinearAddr(at.0 + 1), len, write),
                        None
                    );
                }
            }
        }
    }

    #[test]
    fn fetch_cursor_reuses_non_consuming_window_for_loops() {
        let mut cursor = FetchCursor::new();
        cursor.fill_after(0x1200, BackingToken(0x8000), 1, 0x100);

        assert_eq!(cursor.take(0x1201, 4), Some(BackingToken(0x8001)));
        assert_eq!(cursor.take(0x1200, 2), Some(BackingToken(0x8000)));
        assert_eq!(cursor.take(0x12ff, 1), Some(BackingToken(0x80ff)));
        assert_eq!(cursor.take(0x12ff, 2), None);
        assert_eq!(cursor.take(0x11ff, 1), None);
        assert_eq!(cursor.take_u8(0x1200), Some(BackingToken(0x8000)));
        assert_eq!(cursor.take_u8(0x11ff), None);
        assert_eq!(cursor.take_u16(0x12fe), Some(BackingToken(0x80fe)));
        assert_eq!(cursor.take_u16(0x12ff), None);
        assert_eq!(cursor.take_u32(0x12fc), Some(BackingToken(0x80fc)));
        assert_eq!(cursor.take_u32(0x12fd), None);

        cursor.fill_after(0xffff_fffe, BackingToken(0x9000), 1, 2);
        assert_eq!(cursor.take(0xffff_ffff, 1), Some(BackingToken(0x9001)));
        assert_eq!(cursor.take(0, 1), None);
        assert_eq!(cursor.take_u8(0), None);
        assert_eq!(cursor.take_u16(0), None);
        assert_eq!(cursor.take_u32(0), None);
    }

    #[test]
    fn protected_flat_segments_allow_data_access_and_32bit_stack() {
        let mut cpu = Cpu::new();
        cpu.enter_protected_flat(0, 0);

        assert!(cpu.flat_segment_access(SegmentReg::Ds, false));
        assert!(cpu.flat_segment_access(SegmentReg::Ds, true));
        assert!(!cpu.flat_segment_access(SegmentReg::Cs, false));
        assert!(cpu.flat_32bit_stack());
    }

    #[test]
    fn flat_segment_masks_track_read_only_and_nonflat_updates() {
        let mut cpu = Cpu::new();
        cpu.set_seg_cache(SegmentReg::Ds, SegmentCache::flat(0x18, 0xc090));
        assert!(cpu.flat_segment_access(SegmentReg::Ds, false));
        assert!(!cpu.flat_segment_access(SegmentReg::Ds, true));

        cpu.set_seg_cache(SegmentReg::Ds, SegmentCache::new(0x18, 1, u32::MAX, 0xc092));
        assert!(!cpu.flat_segment_access(SegmentReg::Ds, false));
        assert!(!cpu.flat_segment_access(SegmentReg::Ds, true));
    }

    #[test]
    fn flat_32bit_stack_metadata_tracks_stack_cache_updates() {
        let mut cpu = Cpu::new();
        cpu.set_seg_cache(SegmentReg::Ss, SegmentCache::flat(0x18, 0xc092));
        assert!(cpu.flat_32bit_stack());

        cpu.set_seg_cache(SegmentReg::Ss, SegmentCache::flat(0x18, 0x0092));
        assert!(!cpu.flat_32bit_stack());

        cpu.set_seg_cache(SegmentReg::Ss, SegmentCache::new(0x18, 1, u32::MAX, 0xc092));
        assert!(!cpu.flat_32bit_stack());
    }

    #[test]
    fn linear_translation_cache_invalidation_rejects_old_mapping() {
        let mut cache = LinearTranslationCache::new();
        let linear = LinearAddr(0x1234_5678);
        let phys = PhysAddr(0x000a_b678);

        let backing = BackingToken(phys.0);
        cache.fill(linear, backing, false, false);
        assert_eq!(cache.lookup(linear, false, false), Some(backing));

        cache.invalidate();

        assert_eq!(cache.lookup(linear, false, false), None);
    }

    #[test]
    fn linear_translation_write_permissions_follow_entry_identity() {
        let mut cache = LinearTranslationCache::new();
        let linear = LinearAddr(0x3456);
        let backing = BackingToken(0x7456);

        cache.fill(linear, backing, false, false);
        assert_eq!(cache.lookup(linear, false, true), None);

        cache.fill(linear, backing, false, true);
        assert_eq!(cache.lookup(linear, false, true), Some(backing));
        cache.fill(linear, backing, false, false);
        assert_eq!(cache.lookup(linear, false, true), Some(backing));

        let remapped = BackingToken(0x9456);
        cache.fill(linear, remapped, false, false);
        assert_eq!(cache.lookup_current_read(linear), Some(remapped));
        assert_eq!(cache.lookup_current_write(linear), None);

        cache.fill(linear, backing, false, true);
        cache.fill(linear, backing, true, false);
        assert_eq!(cache.lookup(linear, true, false), Some(backing));
        assert_eq!(cache.lookup(linear, true, true), None);
        assert_eq!(cache.lookup_current_write(linear), None);

        cache.fill(linear, backing, false, true);
        cache.invalidate();
        cache.fill(linear, backing, false, false);
        assert_eq!(cache.lookup(linear, false, true), None);
    }

    #[test]
    fn invlpg_keeps_unrelated_read_write_and_execute_translations() {
        let mut cpu = Cpu::new();
        for page in [0x1000, 0x402000] {
            let address = LinearAddr(page);
            cpu.fill_cached_write_translation(address, BackingToken(u64::from(page)), false);
            cpu.fill_fetch_cache(address, PhysAddr(u64::from(page)));
        }
        cpu.invalidate_translation_page(LinearAddr(0x1fff));
        assert_eq!(
            cpu.cached_current_read_translation(LinearAddr(0x1000)),
            None
        );
        assert_eq!(
            cpu.cached_current_write_translation(LinearAddr(0x1000)),
            None
        );
        assert!(cpu.fetch_cache_lookup(LinearAddr(0x1000)).is_none());
        assert_eq!(
            cpu.cached_current_write_translation(LinearAddr(0x402123)),
            Some(BackingToken(0x402123))
        );
        assert_eq!(
            cpu.fetch_cache_lookup(LinearAddr(0x402123)).unwrap().phys,
            PhysAddr(0x402123)
        );
        // Publishing a later read-only mapping in the retired slot cannot
        // inherit the write permission of the old cached mapping.
        cpu.fill_cached_read_translation(LinearAddr(0x1000), BackingToken(0x7000), false);
        assert_eq!(
            cpu.cached_current_write_translation(LinearAddr(0x1000)),
            None
        );
    }

    #[test]
    fn invlpg_expires_all_cached_pieces_of_a_large_translation() {
        let mut cpu = Cpu::new();
        for page in [0x1000, 0x202000, 0x3ff000, 0x403000] {
            let address = LinearAddr(page);
            cpu.fill_cached_write_translation(address, BackingToken(u64::from(page)), false);
            cpu.fill_fetch_cache(address, PhysAddr(u64::from(page)));
        }
        cpu.note_large_translation(LinearAddr(0x202000));
        // This particular 4 KiB piece was never cached. It still names the
        // same large translation as all three cached pieces below 4 MiB.
        cpu.invalidate_translation_page(LinearAddr(0x204000));
        for page in [0x1000, 0x202000, 0x3ff000] {
            assert_eq!(cpu.cached_current_write_translation(LinearAddr(page)), None);
            assert!(cpu.fetch_cache_lookup(LinearAddr(page)).is_none());
        }
        assert_eq!(
            cpu.cached_current_write_translation(LinearAddr(0x403000)),
            Some(BackingToken(0x403000))
        );
        assert!(cpu.fetch_cache_lookup(LinearAddr(0x403000)).is_some());
    }

    #[cfg(feature = "jit")]
    #[test]
    fn multiple_unconsumed_invlpgs_expire_native_context_with_empty_fetch_cache() {
        let mut cpu = Cpu::new();
        let epoch = cpu.jit_mapping_epoch;
        cpu.invalidate_translation_page(LinearAddr(0x1234));
        cpu.invalidate_translation_page(LinearAddr(0x1abc));
        assert_eq!(cpu.jit_mapping_epoch, epoch);
        assert_eq!(cpu.jit_invalidated_range, Some((0x1000, 0xffff_f000)));
        cpu.invalidate_translation_page(LinearAddr(0x4567));
        assert_ne!(cpu.jit_mapping_epoch, epoch);
        assert_eq!(cpu.jit_invalidated_range, None);
    }

    #[cfg(feature = "jit")]
    #[test]
    fn coalescing_link_invalidations_keeps_unrelated_fetch_translations() {
        let mut cpu = Cpu::new();
        cpu.cr0 |= CR0_PG;
        cpu.fill_fetch_cache(LinearAddr(0x2000), PhysAddr(0x8000));
        cpu.invalidate_translation_page(LinearAddr(0x1000));
        cpu.invalidate_translation_page(LinearAddr(0x4000));
        assert_eq!(
            cpu.fetch_cache_phys(LinearAddr(0x2012)),
            Some(PhysAddr(0x8012))
        );
    }

    #[test]
    fn jit_code_promotion_revokes_physical_aliases_only() {
        let mut cache = LinearTranslationCache::new();
        // RAM need not begin on a host page boundary. Both virtual pages alias
        // the same backing page, while the third holds unrelated writable data.
        let backing = 0x1234_5010;
        for (linear, page) in [
            (0x1000, backing),
            (0x4000, backing),
            (0x2000, backing + 4096),
        ] {
            cache.fill(LinearAddr(linear), BackingToken(page), false, true);
        }
        cache.revoke_writable_aliases(backing);
        for linear in [0x1000, 0x4000] {
            assert_eq!(cache.lookup_current_write(LinearAddr(linear)), None);
            assert_eq!(
                cache.lookup_current_read(LinearAddr(linear)),
                Some(BackingToken(backing))
            );
            assert_eq!(
                cache.entries[LinearTranslationCache::slot(LinearAddr(linear))].write_tag,
                0
            );
        }
        assert_eq!(
            cache.lookup_current_write(LinearAddr(0x2000)),
            Some(BackingToken(backing + 4096))
        );
        assert_eq!(
            cache.entries[LinearTranslationCache::slot(LinearAddr(0x2000))].write_tag,
            cache.entries[LinearTranslationCache::slot(LinearAddr(0x2000))].tag
        );
    }

    #[test]
    fn cr3_reload_keeps_only_live_global_write_grants() {
        let mut cpu = Cpu::new();
        cpu.cr4 = CR4_PGE;
        let code = LinearAddr(0x1000);
        let data = LinearAddr(0x2000);
        let local = LinearAddr(0x3000);
        for linear in [code, data, local] {
            cpu.fill_cached_write_translation(linear, BackingToken(u64::from(linear.0)), false);
            cpu.mark_cached_translation_global(linear, linear != local);
        }
        cpu.translation_cache.revoke_writable_aliases(0x1000);
        cpu.invalidate_non_global_translations();
        assert_eq!(
            cpu.cached_current_read_translation(code),
            Some(BackingToken(0x1000))
        );
        assert_eq!(cpu.cached_current_write_translation(code), None);
        assert_eq!(
            cpu.cached_current_write_translation(data),
            Some(BackingToken(0x2000))
        );
        assert_eq!(cpu.cached_current_write_translation(local), None);
        cpu.invalidate_translation_page(data);
        cpu.invalidate_non_global_translations();
        assert_eq!(cpu.cached_current_read_translation(data), None);
        assert_eq!(
            cpu.cached_current_read_translation(code),
            Some(BackingToken(0x1000))
        );
        assert_eq!(cpu.cached_current_write_translation(code), None);
        cpu.fill_cached_write_translation(data, BackingToken(0x9000), false);
        cpu.invalidate_non_global_translations();
        assert_eq!(cpu.cached_current_write_translation(data), None);
    }

    #[test]
    fn linear_translation_generation_wrap_clears_old_entries() {
        let mut cache = LinearTranslationCache::new();
        let linear = LinearAddr(0x2000);
        let phys = PhysAddr(0x5000);
        cache.state = LINEAR_TRANSLATION_GENERATION_MASK;
        cache.fill(linear, BackingToken(phys.0), false, false);

        cache.invalidate();

        assert_eq!(cache.lookup(linear, false, false), None);
        cache.fill(linear, BackingToken(0x9000), false, false);
        assert_eq!(
            cache.lookup(linear, false, false),
            Some(BackingToken(0x9000))
        );
    }

    #[cfg(feature = "jit")]
    #[test]
    fn repeated_context_changes_never_revive_read_or_write_permissions() {
        for user in [false, true] {
            let mut cache = LinearTranslationCache::new();
            cache.set_current_user(user);
            let linear = LinearAddr(0xffff_f123);
            let old = BackingToken(0x8123);
            let new = BackingToken(0x9123);
            cache.fill(linear, old, user, true);
            for _ in 0..4096 {
                cache.invalidate_non_global();
                assert_eq!(cache.lookup_current_read(linear), None);
                assert_eq!(cache.lookup_current_write(linear), None);
            }
            cache.fill(linear, new, user, false);
            assert_eq!(cache.lookup_current_read(linear), Some(new));
            assert_eq!(cache.lookup_current_write(linear), None);
            cache.set_current_user(!user);
            assert_eq!(cache.lookup_current_read(linear), None);
            assert_eq!(cache.lookup_current_write(linear), None);
        }
    }

    #[test]
    fn current_read_tag_tracks_code_privilege_without_stale_hits() {
        let mut cache = LinearTranslationCache::new();
        let linear = LinearAddr(0x2345);
        let supervisor = BackingToken(0x7345);
        let user = BackingToken(0x9345);

        cache.fill(linear, supervisor, false, false);
        assert_eq!(cache.lookup_current_read(linear), Some(supervisor));

        cache.set_current_user(true);
        assert_eq!(cache.lookup_current_read(linear), None);
        cache.set_current_user(false);
        assert_eq!(cache.lookup_current_read(linear), Some(supervisor));
        cache.set_current_user(true);
        cache.fill(linear, user, true, false);
        assert_eq!(cache.lookup_current_read(linear), Some(user));

        cache.set_current_user(false);
        assert_eq!(cache.lookup_current_read(linear), None);
    }

    #[test]
    fn code_segment_reload_keeps_linear_mappings_but_rechecks_fetch_window() {
        let mut cpu = Cpu::new();
        cpu.enter_protected_flat(0x3000, 0);
        let code = SegmentCache::flat(0x18, 0xc09b);
        cpu.set_seg_cache(SegmentReg::Cs, code);
        let linear = LinearAddr(0x3000);
        let phys = PhysAddr(0x7000);
        let backing = BackingToken(phys.0);
        cpu.fill_fetch_cache(linear, phys);
        cpu.fill_cached_read_translation(linear, backing, false);
        assert_eq!(cpu.fetch_cache_phys(linear), Some(phys));
        assert_eq!(cpu.cached_read_translation(linear, false), Some(backing));

        #[cfg(any(a64_jit, all(feature = "jit-t32", target_arch = "arm")))]
        let epochs = (cpu.jit_mapping_epoch(), cpu.jit_global_epoch());
        for code in [
            code,
            SegmentCache::new(0x18, 0x100, u32::MAX, 0xc09b),
            SegmentCache::new(0x18, 0x100, 0xfff, 0xc09b),
            SegmentCache::new(0x18, 0x100, 0xfff, 0x009b),
            SegmentCache::new(0x18, 0x100, 0xfff, 0xc099),
        ] {
            cpu.fill_fetch_cursor_after(0x3000, backing, 1, 16);
            cpu.set_seg_cache(SegmentReg::Cs, code);

            assert_eq!(cpu.fetch_cursor_backing_u8(0x3001), None);
            assert_eq!(cpu.fetch_cache_phys(linear), Some(phys));
            assert_eq!(cpu.cached_read_translation(linear, false), Some(backing));
            #[cfg(any(a64_jit, all(feature = "jit-t32", target_arch = "arm")))]
            assert_eq!((cpu.jit_mapping_epoch(), cpu.jit_global_epoch()), epochs);
        }
    }

    #[test]
    fn task_entry_privilege_change_selects_user_data_and_expires_supervisor_fetch() {
        let mut cpu = Cpu::new();
        cpu.cr0 |= CR0_PE;
        let linear = LinearAddr(0x3000);
        cpu.fill_fetch_cache(linear, PhysAddr(0x7000));
        let backing = BackingToken(0x7000);
        cpu.fill_cached_write_translation(linear, backing, false);
        cpu.task_switch_cpl(3);
        assert_eq!(cpu.cached_current_read_translation(linear), None);
        assert_eq!(cpu.cached_current_write_translation(linear), None);
        assert_eq!(cpu.cached_read_translation(linear, false), Some(backing));
        // A user handler entered on a qualification fault sees CPL3 already.
        cpu.set_seg_cache(
            SegmentReg::Cs,
            SegmentCache {
                selector: 3,
                ..cpu.seg(SegmentReg::Cs)
            },
        );
        assert_eq!(cpu.fetch_cache_phys(linear), None);
        cpu.task_switch_cpl(0);
        assert_eq!(cpu.cached_current_write_translation(linear), Some(backing));
    }

    #[test]
    fn restoring_user_code_segment_cannot_use_supervisor_translations() {
        let mut cpu = Cpu::new();
        cpu.cr0 |= CR0_PE; // CS.RPL is the CPL only in protected mode.
        let linear = LinearAddr(0x3000);
        let phys = PhysAddr(0x7000);
        cpu.fill_fetch_cache(linear, phys);
        cpu.fill_cached_write_translation(linear, BackingToken(phys.0), false);
        cpu.set_seg_cache(
            SegmentReg::Cs,
            SegmentCache {
                selector: 3,
                ..cpu.seg(SegmentReg::Cs)
            },
        );

        assert_eq!(cpu.fetch_cache_phys(linear), None);
        assert_eq!(cpu.cached_current_read_translation(linear), None);
        assert_eq!(cpu.cached_current_write_translation(linear), None);
        // Explicit supervisor accesses (e.g. descriptor loads) keep their
        // separately tagged permission; ordinary CPL3 accesses cannot use it.
        assert_eq!(
            cpu.cached_read_translation(linear, false),
            Some(BackingToken(phys.0))
        );
        cpu.fill_cached_read_translation(linear, BackingToken(phys.0), true);
        assert_eq!(
            cpu.cached_current_read_translation(linear),
            Some(BackingToken(phys.0))
        );
        assert_eq!(cpu.cached_current_write_translation(linear), None);
    }

    #[test]
    fn arithmetic_flags_agree_before_and_after_materialization() {
        let mut cpu = Cpu::new();
        cpu.eflags = EFLAGS_OF | EFLAGS_DF | 0x0000_0002;

        cpu.set_add_flags8(0xff, 1, 0);

        assert!(cpu.flag(EFLAGS_CF));
        assert!(cpu.flag(EFLAGS_AF));
        assert!(cpu.flag(EFLAGS_ZF));
        assert!(cpu.flag(EFLAGS_PF));
        assert!(!cpu.flag(EFLAGS_SF));
        assert!(!cpu.flag(EFLAGS_OF));
        let effective = cpu.effective_eflags();

        cpu.materialize_flags();

        assert_eq!(cpu.eflags, effective);
        assert_ne!(cpu.eflags & EFLAGS_DF, 0);
    }

    #[test]
    fn byte_adc_and_sbb_lazy_flags_match_exhaustive_reference() {
        let mut cpu = Cpu::new();
        for lhs in 0u16..=u8::MAX as u16 {
            for rhs in 0u16..=u8::MAX as u16 {
                for carry in 0u16..=1 {
                    let adc_wide = lhs + rhs + carry;
                    let adc = adc_wide as u8;
                    cpu.set_adc_flags8(lhs as u8, rhs as u8, carry as u8, adc);
                    let adc_expected = flag_bit(EFLAGS_CF, adc_wide > u8::MAX as u16)
                        | flag_bit(EFLAGS_PF, parity8(adc))
                        | flag_bit(EFLAGS_AF, (lhs & 0xf) + (rhs & 0xf) + carry > 0xf)
                        | flag_bit(EFLAGS_ZF, adc == 0)
                        | flag_bit(EFLAGS_SF, adc & 0x80 != 0)
                        | flag_bit(EFLAGS_OF, (!(lhs ^ rhs) & (lhs ^ adc as u16) & 0x80) != 0);
                    assert_eq!(cpu.effective_eflags() & EFLAGS_STATUS_MASK, adc_expected);

                    let sbb = (lhs as u8)
                        .wrapping_sub(rhs as u8)
                        .wrapping_sub(carry as u8);
                    cpu.set_sbb_flags8(lhs as u8, rhs as u8, carry as u8, sbb);
                    let sbb_expected = flag_bit(EFLAGS_CF, lhs < rhs + carry)
                        | flag_bit(EFLAGS_PF, parity8(sbb))
                        | flag_bit(EFLAGS_AF, (lhs & 0xf) < (rhs & 0xf) + carry)
                        | flag_bit(EFLAGS_ZF, sbb == 0)
                        | flag_bit(EFLAGS_SF, sbb & 0x80 != 0)
                        | flag_bit(EFLAGS_OF, ((lhs ^ rhs) & (lhs ^ sbb as u16) & 0x80) != 0);
                    assert_eq!(cpu.effective_eflags() & EFLAGS_STATUS_MASK, sbb_expected);
                }
            }
        }
    }

    #[test]
    fn wide_arithmetic_flags_match_signed_and_unsigned_boundaries() {
        let mut cpu = Cpu::new();
        for bits in [16, 32] {
            let modulus = 1i64 << bits;
            let sign = modulus / 2;
            let mask = modulus - 1;
            let values = [0, 1, 15, 16, sign - 1, sign, mask - 1, mask];
            let signed = |v| if v < sign { v } else { v - modulus };
            for lhs in values {
                for rhs in values {
                    for carry in [0, 1] {
                        for subtract in [false, true] {
                            let (wide, signed_wide, auxiliary) = if subtract {
                                (
                                    lhs - rhs - carry,
                                    signed(lhs) - signed(rhs) - carry,
                                    (lhs & 15) < (rhs & 15) + carry,
                                )
                            } else {
                                (
                                    lhs + rhs + carry,
                                    signed(lhs) + signed(rhs) + carry,
                                    (lhs & 15) + (rhs & 15) + carry >= 16,
                                )
                            };
                            let result = (wide & mask) as u32;
                            match (bits, subtract) {
                                (16, false) => cpu.set_adc_flags16(
                                    lhs as u16,
                                    rhs as u16,
                                    carry as u16,
                                    result as u16,
                                ),
                                (16, true) => cpu.set_sbb_flags16(
                                    lhs as u16,
                                    rhs as u16,
                                    carry as u16,
                                    result as u16,
                                ),
                                (32, false) => cpu.set_adc_flags32(
                                    lhs as u32,
                                    rhs as u32,
                                    carry as u32,
                                    result,
                                ),
                                (32, true) => cpu.set_sbb_flags32(
                                    lhs as u32,
                                    rhs as u32,
                                    carry as u32,
                                    result,
                                ),
                                _ => unreachable!(),
                            }
                            let expected = flag_bit(EFLAGS_CF, wide < 0 || wide >= modulus)
                                | flag_bit(EFLAGS_PF, (result as u8).count_ones() & 1 == 0)
                                | flag_bit(EFLAGS_AF, auxiliary)
                                | flag_bit(EFLAGS_ZF, result == 0)
                                | flag_bit(EFLAGS_SF, i64::from(result) >= sign)
                                | flag_bit(EFLAGS_OF, signed_wide < -sign || signed_wide >= sign);
                            assert_eq!(cpu.effective_eflags() & EFLAGS_STATUS_MASK, expected);
                            for flag in [
                                EFLAGS_CF, EFLAGS_PF, EFLAGS_AF, EFLAGS_ZF, EFLAGS_SF, EFLAGS_OF,
                            ] {
                                assert_eq!(cpu.flag(flag), expected & flag != 0);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn shift_lazy_flags_preserve_explicit_carry_and_overflow() {
        let mut cpu = Cpu::new();
        for result in 0u16..=u8::MAX as u16 {
            for carry in [false, true] {
                for overflow in [false, true] {
                    cpu.set_shift_flags8(result as u8, carry, overflow);
                    let expected = flag_bit(EFLAGS_CF, carry)
                        | flag_bit(EFLAGS_PF, parity8(result as u8))
                        | flag_bit(EFLAGS_ZF, result == 0)
                        | flag_bit(EFLAGS_SF, result & 0x80 != 0)
                        | flag_bit(EFLAGS_OF, overflow);
                    assert_eq!(cpu.effective_eflags() & EFLAGS_STATUS_MASK, expected);
                }
            }
        }
    }

    #[test]
    fn replacing_eflags_discards_pending_arithmetic() {
        let mut cpu = Cpu::new();
        cpu.set_sub_flags32(0, 1, u32::MAX);

        cpu.replace_eflags(EFLAGS_DF | EFLAGS_ZF);

        assert_eq!(cpu.effective_eflags(), EFLAGS_DF | EFLAGS_ZF | 0x0000_0002);
    }

    #[test]
    fn inc_and_dec_preserve_carry_and_update_other_status_flags() {
        let mut cpu = Cpu::new();
        cpu.set_add_flags8(0xff, 1, 0);
        cpu.set_inc_flags8(0x7f, 0x80);

        assert!(cpu.flag(EFLAGS_CF));
        assert!(cpu.flag(EFLAGS_AF));
        assert!(cpu.flag(EFLAGS_SF));
        assert!(cpu.flag(EFLAGS_OF));
        assert!(!cpu.flag(EFLAGS_ZF));

        cpu.set_logic_flags32(1);
        cpu.set_dec_flags32(0x8000_0000, 0x7fff_ffff);

        assert!(!cpu.flag(EFLAGS_CF));
        assert!(cpu.flag(EFLAGS_AF));
        assert!(!cpu.flag(EFLAGS_SF));
        assert!(cpu.flag(EFLAGS_OF));
        assert!(!cpu.flag(EFLAGS_ZF));
    }

    #[test]
    fn logic_flag_helpers_clear_auxiliary_like_reference_logic_ops() {
        let mut cpu = Cpu::new();
        cpu.eflags = status_flags() | 0x0000_0002;

        cpu.set_logic_flags8(0x80);
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_OF));
        assert!(!flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_ZF));
        assert!(flag(&cpu, EFLAGS_SF));
        assert!(!flag(&cpu, EFLAGS_PF));
        assert!(flag(&cpu, 0x0000_0002));

        cpu.eflags = status_flags() | 0x0000_0002;
        cpu.set_logic_flags16(0x0000);
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_OF));
        assert!(!flag(&cpu, EFLAGS_AF));
        assert!(flag(&cpu, EFLAGS_ZF));
        assert!(!flag(&cpu, EFLAGS_SF));
        assert!(flag(&cpu, EFLAGS_PF));
        assert!(flag(&cpu, 0x0000_0002));

        cpu.eflags = status_flags() | 0x0000_0002;
        cpu.set_logic_flags32(0x8000_0001);
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_OF));
        assert!(!flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_ZF));
        assert!(flag(&cpu, EFLAGS_SF));
        assert!(!flag(&cpu, EFLAGS_PF));
        assert!(flag(&cpu, 0x0000_0002));
    }

    #[test]
    fn add_flag_helpers_set_auxiliary_carry_for_nibble_carry() {
        let mut cpu = Cpu::new();

        cpu.set_add_flags8(0x0f, 0x01, 0x10);
        assert!(flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_ZF));
        assert!(!flag(&cpu, EFLAGS_SF));
        assert!(!flag(&cpu, EFLAGS_OF));

        cpu.set_add_flags16(0x00ff, 0x0001, 0x0100);
        assert!(flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_ZF));
        assert!(!flag(&cpu, EFLAGS_SF));
        assert!(!flag(&cpu, EFLAGS_OF));

        cpu.set_add_flags32(0x7fff_ffff, 0x0000_0001, 0x8000_0000);
        assert!(flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_ZF));
        assert!(flag(&cpu, EFLAGS_SF));
        assert!(flag(&cpu, EFLAGS_OF));
    }

    #[test]
    fn add_flag_helpers_clear_auxiliary_carry_without_low_nibble_carry() {
        let mut cpu = Cpu::new();
        cpu.eflags = EFLAGS_AF | EFLAGS_CF | EFLAGS_OF | 0x0000_0002;

        cpu.set_add_flags8(0x01, 0x02, 0x03);
        assert!(!flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_OF));

        cpu.eflags = EFLAGS_AF | EFLAGS_CF | EFLAGS_OF | 0x0000_0002;
        cpu.set_add_flags16(0x0101, 0x0202, 0x0303);
        assert!(!flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_OF));

        cpu.eflags = EFLAGS_AF | EFLAGS_CF | EFLAGS_OF | 0x0000_0002;
        cpu.set_add_flags32(0x0101_0101, 0x0202_0202, 0x0303_0303);
        assert!(!flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_OF));
    }

    #[test]
    fn sub_flag_helpers_set_auxiliary_carry_for_low_nibble_borrow() {
        let mut cpu = Cpu::new();

        cpu.set_sub_flags8(0x10, 0x01, 0x0f);
        assert!(flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_ZF));
        assert!(!flag(&cpu, EFLAGS_SF));
        assert!(!flag(&cpu, EFLAGS_OF));

        cpu.set_sub_flags16(0x0100, 0x0001, 0x00ff);
        assert!(flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_ZF));
        assert!(!flag(&cpu, EFLAGS_SF));
        assert!(!flag(&cpu, EFLAGS_OF));

        cpu.set_sub_flags32(0x8000_0000, 0x0000_0001, 0x7fff_ffff);
        assert!(flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_ZF));
        assert!(!flag(&cpu, EFLAGS_SF));
        assert!(flag(&cpu, EFLAGS_OF));
    }

    #[test]
    fn sub_flag_helpers_clear_auxiliary_carry_without_low_nibble_borrow() {
        let mut cpu = Cpu::new();
        cpu.eflags = EFLAGS_AF | EFLAGS_CF | EFLAGS_OF | 0x0000_0002;

        cpu.set_sub_flags8(0x03, 0x01, 0x02);
        assert!(!flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_OF));

        cpu.eflags = EFLAGS_AF | EFLAGS_CF | EFLAGS_OF | 0x0000_0002;
        cpu.set_sub_flags16(0x0303, 0x0101, 0x0202);
        assert!(!flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_OF));

        cpu.eflags = EFLAGS_AF | EFLAGS_CF | EFLAGS_OF | 0x0000_0002;
        cpu.set_sub_flags32(0x0303_0303, 0x0101_0101, 0x0202_0202);
        assert!(!flag(&cpu, EFLAGS_AF));
        assert!(!flag(&cpu, EFLAGS_CF));
        assert!(!flag(&cpu, EFLAGS_OF));
    }
}
