//! i386 -> RV32 block lowering.
//!
//! Every guest access requires a software TLB grant. RISC-V has no flags
//! register, so the backend carries the operands of pending flags.
//!
//! Registers: x8..x10 are the probe's scratch, because most 16-bit encodings
//! reach only x8..x15. EAX, ECX, EDX, ESI and EDI take the rest of that range;
//! EBX, ESP and EBP live outside it. The invocation budget, TLB and dispatch
//! table bases stay in registers. A native invocation keeps validated stack
//! spans on its own host stack. The [`Frame`] holds segments and system state.
//!
//! Flags are deferred. A writer whose flags are needed saves its left operand
//! and result (`LHS`, `RESULT`, plus `EXTRA` for a carry-in, a shift count or
//! individually replaced flags); the compiler tracks which operation they came
//! from. `KIND` holds that fact in a register only where blocks meet. A
//! conditional branch can compare saved operands directly. Full consumers
//! use the shared stubs or [`status`] for less common operations.
//!
//! A TLB miss, unsupported segment or other slow case leaves before the
//! instruction, with the flag record of that point. Native code writes guest
//! RAM only through write-tag hits, which exclude watched code pages, so
//! compiled bytes cannot change during an invocation.
//!
//! Undefined flag values follow the shared interpreter, the differential
//! oracle: logic and shifts clear AF; SHLD/SHRD keep AF, and OF unless the
//! count is one; MUL/IMUL write only CF/OF; BSF/BSR write only ZF and keep the
//! destination for a zero source.

use super::asm::{Assembler, Bin, Cond, Label, RA, Reg, SP, Unary, ZERO};
use crate::x86::cpu::{LINEAR_TRANSLATION_CACHE_BITS, LinearTranslationCacheEntry, SegmentReg};
use crate::x86::jit::compile::{STATUS, flag_requirements};
use crate::x86::jit::decode::{
    Address, Alu, Block, BranchCondition, ExchangeOp, Op, Register, StringOp, Value,
};
use alloc::vec::Vec;
use core::mem::{offset_of, size_of};

/// Scratch used by every guard; T0 also carries the next EIP to the dispatcher.
const T0: Reg = Reg(8);
/// The host address after a guard.
const T1: Reg = Reg(9);
const T2: Reg = Reg(10);
const T3: Reg = Reg(5);
/// Scratch preserved by scalar guards and flag evaluation.
const T4: Reg = Reg(6);
const T5: Reg = Reg(7);
/// EAX, ECX, EDX, EBX, ESP, EBP, ESI, EDI.
const GUESTS: [Reg; 8] = [
    Reg(11),
    Reg(12),
    Reg(13),
    Reg(18),
    Reg(19),
    Reg(20),
    Reg(14),
    Reg(15),
];
const ESP: Reg = GUESTS[4];
const EBP: Reg = GUESTS[5];
/// Address of the dispatcher; the other shared stubs are at fixed distances.
const DISPATCH: Reg = Reg(16);
const BUDGET: Reg = Reg(21);
const TLB: Reg = Reg(22);
const TLB_STATE: Reg = Reg(23);
/// 0xfffff000.
const PAGE: Reg = Reg(24);
/// Selects a TLB row's byte offset from `linear >> 8`.
const ROW: Reg = Reg(25);
const LHS: Reg = Reg(26);
const RESULT: Reg = Reg(27);
const EXTRA: Reg = Reg(28);
const KIND: Reg = Reg(29);
const TABLE: Reg = Reg(30);
const FRAME: Reg = Reg(31);

/// Block fact: SS is a flat, writable 32-bit stack.
pub const STACK_FACT: u32 = 1 << 6;
/// Block fact: SS has a 32-bit stack pointer; accesses still need checking.
pub const STACK32_FACT: u32 = 1 << 7;
/// A 16-bit protected-mode code segment with a 16-bit stack. Bits 16..31 then
/// hold the segment's inclusive limit and no other fact is set.
pub const CODE16: u32 = 1 << 15;

/// The chain returned at a block boundary: dispatch miss or end of budget.
pub const EXIT_BOUNDARY: u32 = 0;
/// The chain stopped before an instruction that needs the interpreter.
pub const EXIT_INTERPRET: u32 = 1;
/// The last instruction completed and may have enabled an interrupt.
pub const EXIT_ATTENTION: u32 = 2;
/// STI completed with IF previously clear; the runtime must install its shadow.
pub const EXIT_SHADOW: u32 = 3;

/// log2 of the dispatch table entries per privilege plane.
pub const TABLE_BITS: u8 = 13;

// ----- Deferred flags -----

// Bits 0..1 count the bytes below a top-aligned result. Bits 2..5
// identify the operation. Signs, carries and zero tests need no width.
/// RESULT holds the status bits themselves.
const EXPLICIT: u32 = 0;
const LOGIC: u32 = 1;
const ADD: u32 = 2;
const SUB: u32 = 3;
/// EXTRA is the carry-in.
const ADC: u32 = 4;
const SBB: u32 = 5;
/// EXTRA is the count, 1..31. LHS is the old value: top-aligned for SHL,
/// zero-extended for SHR, sign-extended for SAR.
const SHL: u32 = 6;
const SHR: u32 = 7;
const SAR: u32 = 8;
/// EXTRA bit 0, 1 or 2 replaces CF, OF or ZF. Only for LOGIC, ADD and SUB.
const REPLACED: u32 = 6;
const NEW_CF: u32 = 1 << REPLACED;
const NEW_OF: u32 = NEW_CF << 1;
const NEW_ZF: u32 = NEW_CF << 2;

const CF: u32 = 1;
const AF: u32 = 0x10;
const ZF: u32 = 0x40;
const SF: u32 = 0x80;
const OF: u32 = 0x800;

const fn kind(operation: u32, bits: u8) -> u32 {
    operation << 2 | ((32 - bits as u32) >> 3)
}

const fn operation(kind: u32) -> u32 {
    (kind >> 2) & 15
}

/// How far a narrow value is shifted towards bit 31.
const fn alignment(kind: u32) -> u8 {
    ((kind & 3) << 3) as u8
}

/// EFLAGS status bits of a flag record.
pub extern "C" fn status(lhs: u32, result: u32, extra: u32, kind: u32) -> u32 {
    let operation = operation(kind);
    if operation == EXPLICIT {
        return result & STATUS;
    }
    let align = alignment(kind);
    let last_out = |value: u32, by: u32| value >> (by & 31) & 1 != 0;
    let (carry, overflow, auxiliary) = match operation {
        ADD | ADC => {
            let carry = u32::from(operation == ADC) & extra;
            let rhs = result.wrapping_sub(lhs).wrapping_sub(carry);
            (
                result < lhs || (carry != 0 && result == lhs),
                (lhs ^ result) & (rhs ^ result) & 1 << 31 != 0,
                lhs ^ rhs ^ result,
            )
        }
        SUB | SBB => {
            let carry = u32::from(operation == SBB) & extra;
            let rhs = lhs.wrapping_sub(result).wrapping_sub(carry);
            (
                lhs < result || (carry != 0 && result == lhs),
                (lhs ^ rhs) & (lhs ^ result) & 1 << 31 != 0,
                lhs ^ rhs ^ result,
            )
        }
        SHL => {
            let carry = last_out(lhs, 32 - (extra & 31));
            (carry, carry != (result >> 31 != 0), 0)
        }
        SHR => (
            last_out(lhs, extra.wrapping_sub(1)),
            extra == 1 && lhs << align >> 31 != 0,
            0,
        ),
        SAR => (last_out(lhs, extra.wrapping_sub(1)), false, 0),
        _ => (false, false, 0),
    };
    let choose = |replaced: u32, bit: u32, value: bool| {
        if kind & replaced != 0 {
            extra >> bit & 1 != 0
        } else {
            value
        }
    };
    let even = ((result >> align) as u8).count_ones() & 1 == 0;
    u32::from(choose(NEW_CF, 0, carry))
        | u32::from(even) << 2
        | (auxiliary >> align & AF)
        | u32::from(choose(NEW_ZF, 2, result == 0)) << 6
        | result >> 31 << 7
        | u32::from(choose(NEW_OF, 1, overflow)) << 11
}

// ----- Invocation state -----

/// Native invocation state. Generated code uses only these explicit offsets.
#[repr(C, align(8))]
#[derive(Clone, Debug)]
pub struct Frame {
    pub eip: u32,
    /// The flag record at entry and exit; see [`status`].
    pub lhs: u32,
    pub result: u32,
    pub extra: u32,
    pub kind: u32,
    /// Non-status EFLAGS. CLD/STD update DF here.
    pub eflags: u32,
    /// Why the chain returned; `eip` always names the next instruction.
    pub exit: u32,
    /// Instructions the chain may still complete, at most `i32::MAX`. Each
    /// block reserves its full length on entry; a precise exit refunds the
    /// unexecuted rest.
    pub remaining: u32,
    /// Dispatch table for the current privilege: [eip, code] pairs.
    pub table: u32,
    /// In 16-bit code the code segment's tag, in bits 16..31. The dispatch
    /// table's rows and T0 at the dispatcher then hold `tag | IP`.
    pub tag: u32,
    pub tlb_state: u32,
    pub tlb: u32,
    pub dispatch: u32,
    /// Address of [`status`] for generated code.
    pub status: u32,
    /// `extern "C" fn(*mut Frame, segment, selector) -> u32` refreshes a
    /// data segment and its view here, or returns zero without changing it.
    pub load_segment: u32,
    /// The shared entry and exit load and store Cpu::regs directly.
    /// Segment helpers may borrow the CPU but never observe those registers.
    pub cpu: u32,
    pub bus: u32,
    pub bases: [u32; 6],
    /// Inclusive [low, high] offsets by SegmentReg, for reads and then
    /// writes. [1, 0] admits no access.
    pub bounds: [[[u32; 2]; 6]; 2],
    /// Exclusive ends for 16-bit offsets in 16-bit code. Zero admits no
    /// access. A 67h override uses both bounds, including expand-down ranges.
    pub ends: [[u32; 6]; 2],
    /// Shared interpreter's POPFD writable bits; bit 9 also qualifies CLI/STI.
    pub popf_mask: u32,
    /// Segment selectors, indexed by SegmentReg; PUSH stores only their low word.
    pub selectors: [u32; 6],
    /// HostBus::batch_interrupts_quiet() at entry. Native code performs no
    /// device access, so this remains constant throughout the invocation.
    pub quiet: u32,
}

impl Default for Frame {
    fn default() -> Self {
        Self {
            eip: 0,
            lhs: 0,
            result: 0,
            extra: 0,
            kind: 0,
            eflags: 0,
            exit: 0,
            remaining: 0,
            table: 0,
            tag: 0,
            tlb_state: 0,
            tlb: 0,
            dispatch: 0,
            status: status as *const () as usize as u32,
            load_segment: 0,
            cpu: 0,
            bus: 0,
            bases: [0; 6],
            bounds: [[[1, 0]; 6]; 2],
            ends: [[0; 6]; 2],
            popf_mask: 0,
            selectors: [0; 6],
            quiet: 0,
        }
    }
}

macro_rules! field {
    ($name:ident) => {
        offset_of!(Frame, $name) as i32
    };
}

// One 16-byte row: the low word of the bias, then the read and write tags.
const _: () = assert!(size_of::<LinearTranslationCacheEntry>() == 16);
const _: () = assert!(LINEAR_TRANSLATION_CACHE_BITS <= 11);
const ROW_MASK: u32 = ((1 << LINEAR_TRANSLATION_CACHE_BITS) - 1) << 4;
const TAG: i32 = 8;
const WRITE_TAG: i32 = 12;

impl Frame {
    /// Refresh only segments whose cached descriptor changed.
    pub(super) fn set_segments(&mut self, cpu: &crate::x86::Cpu, mut changed: u8) {
        while changed != 0 {
            let segment = SegmentReg::from_modrm_reg(changed.trailing_zeros() as u8);
            self.set_segment(cpu, segment);
            changed &= changed - 1;
        }
    }

    #[inline(always)]
    pub(super) fn set_segment(&mut self, cpu: &crate::x86::Cpu, segment: SegmentReg) {
        let index = segment as usize;
        let cache = cpu.seg(segment);
        self.selectors[index] = u32::from(cache.selector);
        let (rights, base, low, high) = if segment == SegmentReg::Cs {
            // A CS override may read a present, readable code segment.
            // Execute-only code and all writes go to the interpreter.
            let read = cache.selector & !3 != 0 && cache.flags & 0x9a == 0x9a;
            (u32::from(read), cache.base, 0, cache.limit)
        } else {
            cpu.jit_data_segment_range(segment)
        };
        self.bases[index] = base;
        for access in 0..2 {
            let allowed = rights >> access & 1 != 0;
            self.bounds[access][index] = if allowed { [low, high] } else { [1, 0] };
            self.ends[access][index] = if allowed && low == 0 {
                high.saturating_add(1)
            } else {
                0
            };
        }
    }

    pub fn set_eflags(&mut self, eflags: u32) {
        self.kind = EXPLICIT;
        self.result = eflags & STATUS;
        self.eflags = eflags & !STATUS;
    }

    pub fn eflags(&self) -> u32 {
        self.eflags | status(self.lhs, self.result, self.extra, self.kind)
    }
}

// ----- Shared code -----

/// Shared code: `entry(frame, block)` at offset 0, then the dispatcher at
/// `Shared::dispatch`. A table entry is [eip, code]; empty entries name
/// `Shared::miss`, which returns for the runtime to resolve `eip`. Blocks
/// probe the slot of a static target themselves and use the dispatcher only
/// for other targets. `dispatch` and `miss` are halfword offsets into `code`.
pub struct Shared {
    pub code: Vec<u16>,
    pub dispatch: usize,
    pub miss: usize,
}

const STACK_WORDS: usize = 32;

// Byte distances from DISPATCH, checked by `shared`.
const STACK_POP: i32 = -24;
const STACK_PUSH: i32 = STACK_POP - 28;
const SPLIT_STORE: i32 = STACK_PUSH - 2;
/// Return at a block boundary; T0 is the next EIP.
const MISS: i32 = 22;
/// Return with T0 as the next EIP and T1 as the exit code.
const LEAVE: i32 = MISS + 2;
/// T0 = status bits of the record in LHS/RESULT/EXTRA/KIND. Changes only T0
/// and RA.
const EVALUATE: i32 = LEAVE + 86;
/// Load the selector in T5 into the segment in T4; T0 = 0 if the interpreter
/// must do it. Changes only T0 and RA.
const LOAD_SEGMENT: i32 = EVALUATE + 86;
/// Evaluate only bit 0 for an unmodified carry from a preceding block.
const CARRY: i32 = LOAD_SEGMENT + 84;
/// Consume the lazy record, returning the status bits in T0.
const MATERIALIZE: i32 = CARRY + 42;

const SAVED: [Reg; 13] = [
    RA,
    Reg(8),
    Reg(9),
    Reg(18),
    Reg(19),
    Reg(20),
    Reg(21),
    Reg(22),
    Reg(23),
    Reg(24),
    Reg(25),
    Reg(26),
    Reg(27),
];

/// Registers a chain owns between entry and return, with their frame slots.
const RECORD: [(Reg, i32); 5] = [
    (LHS, field!(lhs)),
    (RESULT, field!(result)),
    (EXTRA, field!(extra)),
    (KIND, field!(kind)),
    (BUDGET, field!(remaining)),
];

// Private to one native invocation. The host ABI keeps SP 16-byte
// aligned. Saved registers start at SP and helper calls grow below it.
#[repr(C, align(16))]
struct NativeStack {
    saved: [u32; SAVED.len()],
    spans: [StackSpan; 2],
    split: [u32; STACK_WORDS],
}

// Reads and writes have independent grants. The split bounds are exact.
#[repr(C)]
struct StackSpan {
    page: u32,
    bias: u32,
    low: u32,
    high: u32,
    bases: [u32; 4],
}

const NATIVE_BYTES: i32 = size_of::<NativeStack>() as i32;
const SPLIT_BUFFER: i32 = offset_of!(NativeStack, split) as i32;

// A short split uses a low base, two interior bases and a high base.
// Equal outer bases let the generated block use T1 for the whole run.
const STACK_BASES: [Reg; 4] = [T2, T1, T4, T3];
const SCATTER: [Reg; 4] = [T0, T2, T3, T4];

const fn span_offset(push: bool) -> i32 {
    offset_of!(NativeStack, spans) as i32 + push as i32 * size_of::<StackSpan>() as i32
}

fn stack_fields(a: &mut Assembler, span: i32, regs: [Reg; 4], store: bool) {
    for (i, reg) in regs.into_iter().enumerate() {
        let slot = span + offset_of!(StackSpan, bases) as i32 + i as i32 * 4;
        if store {
            a.sw(reg, SP, slot);
        } else {
            a.lw(reg, SP, slot);
        }
    }
}

// T0 holds the low end for a PUSH or the last byte for a POP. A hit
// covers every byte on the same page, even when the stack is moving.
fn stack_hit(a: &mut Assembler, push: bool, split: Label, probe: Label) {
    let span = span_offset(push);
    let base = if push { T0 } else { ESP };
    a.lw(T4, SP, span + offset_of!(StackSpan, page) as i32);
    let last = if push {
        a.addi(T3, ESP, -1);
        T3
    } else {
        T0
    };
    a.bin(Bin::And, T2, base, PAGE);
    a.bin(Bin::And, T3, last, PAGE);
    a.branch(Cond::Ne, T2, T3, split);
    a.branch(Cond::Ne, T2, T4, probe);
    a.lw(T1, SP, span + offset_of!(StackSpan, bias) as i32);
    a.bin(Bin::Add, T1, T1, base);
    a.jr(RA, 0);
}

// Check the requested permission and return the current page bias.
fn stack_page(a: &mut Assembler, page: Reg, bias: Reg, tag: Reg, write: bool, miss: Label) {
    a.srli(bias, page, 8);
    a.bin(Bin::And, bias, bias, ROW);
    a.bin(Bin::Add, bias, bias, TLB);
    a.lw(tag, bias, if write { WRITE_TAG } else { TAG });
    a.lw(bias, bias, 0);
    a.bin(Bin::Xor, tag, tag, TLB_STATE);
    a.branch(Cond::Ne, tag, page, miss);
}

// Enter with the pages of the first and last bytes in T2 and T3.
// No access occurs until both tags and permissions are known.
fn stack_probe(a: &mut Assembler, push: bool, split: Label, probe: Label) {
    let (base, end) = if push { (T0, ESP) } else { (ESP, T0) };
    let span = span_offset(push);
    // Only a split uses both bounds. Its high end is exclusive.
    let low = span + offset_of!(StackSpan, low) as i32;
    let high = span + offset_of!(StackSpan, high) as i32;
    let miss = a.label();
    let second = a.label();
    let buffer = a.label();
    let cache = a.label();
    a.bind(split);
    if !push {
        a.addi(T0, T0, 1);
    }
    a.lw(T1, SP, low);
    a.branch(Cond::Ne, T1, base, probe);
    a.lw(T5, SP, high);
    a.branch(Cond::Ne, T5, end, probe);
    stack_fields(a, span, STACK_BASES, false);
    a.jr(RA, 0);

    a.bind(probe);
    stack_page(a, T2, T1, T4, push, miss);
    a.branch(Cond::Ne, T2, T3, second);
    a.sw(T2, SP, span + offset_of!(StackSpan, page) as i32);
    a.sw(T1, SP, span + offset_of!(StackSpan, bias) as i32);
    a.bin(Bin::Add, T1, T1, base);
    a.jr(RA, 0);

    a.bind(miss);
    // Long runs check T1. Short runs require unequal outer bases and
    // a null low pointer. Equal zero tags are a valid hit on page zero.
    a.li(T1, 0);
    a.li(T2, 0);
    a.li(T3, 1);
    a.jr(RA, 0);

    a.bind(second);
    let valid = a.label();
    // A wrap between dwords is valid. An individual dword extending
    // beyond the SS limit still needs the interpreter's fault checks.
    a.branch(Cond::Ne, T3, ZERO, valid);
    a.andi(T4, ESP, 3);
    a.branch(Cond::Ne, T4, ZERO, miss);
    a.bind(valid);
    stack_page(a, T3, T4, T2, push, miss);
    a.bin(Bin::Add, T1, T1, base);
    a.bin(Bin::Add, T4, T4, base);
    let apart = a.label();
    a.branch(Cond::Ne, T1, T4, apart);
    a.mv(T2, T1);
    a.mv(T3, T1);
    a.jump_near(cache);
    a.bind(apart);
    a.andi(T5, ESP, 3);
    a.branch(Cond::Ne, T5, ZERO, buffer);
    a.bin(Bin::Sub, T5, end, base);
    a.sltiu(T5, T5, STACK_BASES.len() as i32 * 4 + 1);
    a.branch(Cond::Eq, T5, ZERO, buffer);
    // Noncontiguous, aligned and at most four words. Choose the bases
    // of offsets 4 and 8 according to the size of the low span.
    a.addi(T5, base, 8);
    a.bin(Bin::Sub, T5, T5, T3);
    a.mv(T2, T1);
    a.mv(T3, T4);
    let first = a.label();
    a.branch(Cond::Eq, T5, ZERO, cache);
    a.branch(Cond::Lt, ZERO, T5, first);
    a.mv(T4, T1);
    a.jump_near(cache);
    a.bind(first);
    a.mv(T1, T4);
    a.bind(cache);
    a.sw(base, SP, low);
    a.sw(end, SP, high);
    stack_fields(a, span, STACK_BASES, true);
    a.jr(RA, 0);

    // Only a long or unaligned split across separate host spans needs
    // scratch. Even aliases of one page use disjoint byte ranges.
    a.bind(buffer);
    a.bin(Bin::Sub, T2, T3, base);
    a.bin(Bin::Sub, T3, T3, end);
    a.bin(Bin::Add, T0, T4, T2);
    a.mv(T4, T1);
    a.addi(T1, SP, SPLIT_BUFFER);
    if push {
        // Low cannot be zero for a split. Reuse its four slots to
        // record the pending scatter. ESP in T0 requests writeback.
        a.sw(ZERO, SP, low);
        stack_fields(a, span, SCATTER, true);
        a.mv(T0, ESP);
        a.mv(T3, T2);
        a.jr(RA, 0);
    } else {
        copy_stack(a, false);
    }
}

// T4 and T0 address the two RAM spans. T2 is the positive length of the
// first, T3 the negative length of the second. T1 walks the scratch space.
fn copy_stack(a: &mut Assembler, push: bool) {
    let bytes = a.label();
    let done = a.label();
    a.andi(T5, ESP, 3);
    a.branch(Cond::Ne, T5, ZERO, bytes);
    for size in [4, 1] {
        if size == 1 {
            a.bind(bytes);
        }
        for (page, remaining, step) in [(T4, T2, -size), (T0, T3, size)] {
            let next = a.label();
            a.bind(next);
            let (src, dst) = if push { (T1, page) } else { (page, T1) };
            a.load(8 * size as u8, false, T5, src, 0);
            a.store(8 * size as u8, T5, dst, 0);
            a.addi(page, page, size);
            a.addi(T1, T1, size);
            a.addi(remaining, remaining, step);
            a.branch(Cond::Ne, remaining, ZERO, next);
        }
        if size == 4 {
            a.jump_near(done);
        }
    }
    a.bind(done);
    if !push {
        // Both counters are zero, selecting direct loads from T1.
        a.addi(T1, SP, SPLIT_BUFFER);
    }
    a.jr(RA, 0);
}

pub fn shared() -> Shared {
    let mut a = Assembler::new();
    a.addi(SP, SP, -NATIVE_BYTES);
    for (slot, reg) in SAVED.into_iter().enumerate() {
        a.sw(reg, SP, slot as i32 * 4);
    }
    a.mv(FRAME, Reg(10));
    a.mv(T3, Reg(11));
    const REGS: i32 = core::mem::offset_of!(crate::x86::Cpu, regs) as i32;
    a.lw(T2, FRAME, field!(cpu));
    for (index, reg) in GUESTS.into_iter().enumerate() {
        a.lw(reg, T2, REGS + index as i32 * 4);
    }
    for (reg, slot) in RECORD {
        a.lw(reg, FRAME, slot);
    }
    a.lw(TLB, FRAME, field!(tlb));
    a.lw(TLB_STATE, FRAME, field!(tlb_state));
    // The interpreter can revoke or replace any row between entries.
    for push in [false, true] {
        let span = span_offset(push);
        // The TLB generation has nonzero low bits. A split cannot start at zero.
        a.sw(TLB_STATE, SP, span + offset_of!(StackSpan, page) as i32);
        a.sw(ZERO, SP, span + offset_of!(StackSpan, low) as i32);
    }
    a.lw(TABLE, FRAME, field!(table));
    a.lw(DISPATCH, FRAME, field!(dispatch));
    a.lui(PAGE, -1);
    a.li(ROW, ROW_MASK);
    a.jr(T3, 0);

    let push = a.label();
    let pop = a.label();
    let store = a.label();
    let split_push = a.label();
    let split_pop = a.label();
    stack_probe(&mut a, true, split_push, push);
    stack_probe(&mut a, false, split_pop, pop);
    a.bind(store);
    stack_fields(&mut a, span_offset(true), SCATTER, false);
    copy_stack(&mut a, true);
    let scatter = a.offset();
    a.jump_near(store);
    let pushes = a.offset();
    stack_hit(&mut a, true, split_push, push);
    let pops = a.offset();
    stack_hit(&mut a, false, split_pop, pop);

    // T0 = next EIP; the flag record is complete in its registers.
    let dispatch = a.offset();
    assert_eq!((scatter as i32 - dispatch as i32) * 2, SPLIT_STORE);
    assert_eq!((pushes as i32 - dispatch as i32) * 2, STACK_PUSH);
    assert_eq!((pops as i32 - dispatch as i32) * 2, STACK_POP);
    let miss = a.label();
    a.srli(T1, T0, 12);
    a.bin(Bin::Xor, T1, T1, T0);
    a.slli(T1, T1, 32 - TABLE_BITS);
    a.srli(T1, T1, 29 - TABLE_BITS);
    a.bin(Bin::Add, T1, T1, TABLE);
    a.lw(T2, T1, 0);
    a.lw(T1, T1, 4);
    a.branch(Cond::Ne, T2, T0, miss);
    a.jr(T1, 0);
    a.bind(miss);
    let miss = a.offset();
    let distance = |a: &Assembler| (a.offset() - dispatch) as i32 * 2;
    assert_eq!(distance(&a), MISS);
    a.li(T1, EXIT_BOUNDARY);
    assert_eq!(distance(&a), LEAVE);
    a.sw(T0, FRAME, field!(eip));
    a.sw(T1, FRAME, field!(exit));
    a.lw(T2, FRAME, field!(cpu));
    for (index, reg) in GUESTS.into_iter().enumerate() {
        a.sw(reg, T2, REGS + index as i32 * 4);
    }
    for (reg, slot) in RECORD {
        a.sw(reg, FRAME, slot);
    }
    for (slot, reg) in SAVED.into_iter().enumerate() {
        a.lw(reg, SP, slot as i32 * 4);
    }
    a.addi(SP, SP, NATIVE_BYTES);
    a.jr(RA, 0);
    assert_eq!(distance(&a), EVALUATE);

    // A C call may change every caller-saved register a block holds.
    let live = [1, 5, 6, 7, 10, 11, 12, 13, 14, 15, 16, 28, 29, 30, 31].map(Reg);
    let call = |a: &mut Assembler, function: i32, arguments: &[Reg]| {
        a.addi(SP, SP, -64);
        for (slot, reg) in live.into_iter().enumerate() {
            a.sw(reg, SP, slot as i32 * 4);
        }
        a.lw(T3, FRAME, function);
        for (index, &reg) in arguments.iter().enumerate() {
            a.mv(Reg(10 + index as u8), reg);
        }
        a.call(T3, 0);
        a.mv(T0, Reg(10));
        for (slot, reg) in live.into_iter().enumerate() {
            a.lw(reg, SP, slot as i32 * 4);
        }
        a.addi(SP, SP, 64);
        a.jr(RA, 0);
    };
    let evaluate = a.label();
    a.bind(evaluate);
    call(&mut a, field!(status), &[LHS, RESULT, EXTRA, KIND]);
    assert_eq!(distance(&a), LOAD_SEGMENT);
    call(&mut a, field!(load_segment), &[FRAME, T4, T5]);

    // The caller already handled NEW_CF. Only T0 and RA may change.
    assert_eq!(distance(&a), CARRY);
    let explicit = a.label();
    let arithmetic = a.label();
    let subtract = a.label();
    a.branch(Cond::Eq, KIND, ZERO, explicit);
    a.sltiu(T0, KIND, kind(ADD, 32) as i32);
    a.branch_near(Cond::Eq, T0, ZERO, arithmetic);
    a.li(T0, 0);
    a.jr(RA, 0);
    a.bind(explicit);
    a.mv(T0, RESULT);
    a.jr(RA, 0);
    a.bind(arithmetic);
    a.sltiu(T0, KIND, kind(SUB, 32) as i32);
    a.branch_near(Cond::Eq, T0, ZERO, subtract);
    a.bin(Bin::Sltu, T0, RESULT, LHS);
    a.jr(RA, 0);
    a.bind(subtract);
    a.sltiu(T0, KIND, kind(ADC, 32) as i32);
    a.branch(Cond::Eq, T0, ZERO, evaluate);
    a.bin(Bin::Sltu, T0, LHS, RESULT);
    a.jr(RA, 0);

    // Explicit consumers release the old record. Reuse it as scratch for
    // plain LOGIC, ADD and SUB instead of spilling the caller's registers.
    assert_eq!(distance(&a), MATERIALIZE);
    let logic = a.label();
    let sub = a.label();
    let arithmetic_flags = a.label();
    let common = a.label();
    a.sltiu(T0, KIND, kind(ADC, 32) as i32);
    a.branch(Cond::Eq, T0, ZERO, evaluate);
    a.sltiu(T0, KIND, kind(ADD, 32) as i32);
    a.branch_near(Cond::Ne, T0, ZERO, logic);
    a.sltiu(T0, KIND, kind(SUB, 32) as i32);
    a.branch_near(Cond::Eq, T0, ZERO, sub);
    a.bin(Bin::Sub, EXTRA, RESULT, LHS);
    a.bin(Bin::Sltu, T0, RESULT, LHS);
    a.jump_near(arithmetic_flags);
    a.bind(sub);
    a.bin(Bin::Sub, EXTRA, LHS, RESULT);
    a.bin(Bin::Sltu, T0, LHS, RESULT);
    a.bind(arithmetic_flags);
    // LHS ^ RHS ^ RESULT gives the carry or borrow into each bit. Its
    // high bit differs from CF on signed overflow, bit 4 gives AF.
    a.bin(Bin::Xor, LHS, LHS, RESULT);
    a.bin(Bin::Xor, LHS, LHS, EXTRA);
    a.srli(EXTRA, LHS, 31);
    a.bin(Bin::Xor, EXTRA, EXTRA, T0);
    a.slli(EXTRA, EXTRA, 11);
    a.bin(Bin::Or, T0, T0, EXTRA);
    // RV32 register shifts use the low five bits, hence (kind & 3) * 8.
    a.slli(KIND, KIND, 3);
    a.bin(Bin::Srl, LHS, LHS, KIND);
    a.andi(LHS, LHS, AF as i32);
    a.bin(Bin::Or, T0, T0, LHS);
    a.jump_near(common);
    a.bind(logic);
    a.li(T0, 0);
    a.slli(KIND, KIND, 3);
    a.bind(common);
    a.sltiu(EXTRA, RESULT, 1);
    a.slli(EXTRA, EXTRA, 6);
    a.bin(Bin::Or, T0, T0, EXTRA);
    a.srli(EXTRA, RESULT, 24);
    a.andi(EXTRA, EXTRA, SF as i32);
    a.bin(Bin::Or, T0, T0, EXTRA);
    a.bin(Bin::Srl, RESULT, RESULT, KIND);
    a.andi(RESULT, RESULT, 255);
    a.unary(Unary::Cpop, RESULT, RESULT);
    a.andi(RESULT, RESULT, 1);
    a.sltiu(RESULT, RESULT, 1);
    a.slli(RESULT, RESULT, 2);
    a.bin(Bin::Or, T0, T0, RESULT);
    a.jr(RA, 0);
    Shared {
        code: a.finish(),
        dispatch,
        miss,
    }
}

/// Table slot for `eip`, matching the dispatcher's hash.
pub fn table_slot(eip: u32) -> usize {
    ((eip ^ (eip >> 12)) as usize) & ((1 << TABLE_BITS) - 1)
}

// ----- Blocks -----

pub struct Compiled {
    pub code: Vec<u16>,
    pub instructions: u32,
    /// Guest bytes the native code depends on, from the block start.
    pub bytes: usize,
}

impl Compiled {
    /// The arena reserves the source and native code separately, both word aligned.
    pub fn arena_bytes(&self) -> usize {
        self.bytes.next_multiple_of(4) + (self.code.len() * 2).next_multiple_of(4)
    }
}

/// Compile the longest supported prefix of `block`. Every entry must match
/// the flat-segment and stack-size proofs in `facts`.
pub fn block(block: &Block, facts: u32) -> Option<Compiled> {
    let count = block
        .instructions
        .iter()
        .position(|instruction| !supported(instruction.op, facts))
        .unwrap_or(block.instructions.len());
    if count == 0 {
        return None;
    }
    let prefix = Block {
        instructions: block.instructions[..count].to_vec(),
        byte_len: 0,
    };
    let first = prefix.instructions[0].eip;
    let end = prefix.instructions[count - 1].next_eip;
    Some(Compiled {
        code: Lower::new(facts, first).emit(&prefix),
        instructions: count as u32,
        bytes: end.wrapping_sub(first) as usize,
    })
}

fn supported(op: Op, facts: u32) -> bool {
    let code16 = facts & CODE16 != 0;
    // The stack address size is the code's own, for either operand size.
    let stack = |bits| code16 || bits == 32 && facts & (STACK_FACT | STACK32_FACT) != 0;
    // 32-bit blocks specialize DS/ES/SS. FS and GS always use the live
    // base and permissions in the frame, even when currently flat.
    let load_segment = |seg| match seg {
        SegmentReg::Fs | SegmentReg::Gs => true,
        SegmentReg::Ds | SegmentReg::Es => code16,
        _ => false,
    };
    let near = |target: u32| !code16 || target <= facts >> 16;
    let writable = |value: Value| match value {
        Value::Memory { address, .. } => address.segment != SegmentReg::Cs,
        _ => true,
    };
    match op {
        Op::Nop
        | Op::ByteSwap { .. }
        | Op::Carry { .. }
        | Op::Direction { .. }
        | Op::Lea { .. }
        | Op::SignExtendPair { .. }
        | Op::IncDec { .. }
        | Op::Not { .. }
        | Op::Negate { .. }
        | Op::ClearInterrupt
        | Op::SetInterrupt => true,
        Op::Branch { target, .. } | Op::Loop { target, .. } => near(target),
        Op::Mov { .. } | Op::Extend { .. } | Op::Compare { .. } => true,
        Op::Store { address, .. } => address.segment != SegmentReg::Cs,
        Op::Alu { kind, dst, .. } => dst.bits == 32 || !matches!(kind, Alu::Adc | Alu::Sbb),
        Op::MemoryAlu {
            kind,
            address,
            bits,
            ..
        } => {
            (bits == 32 || !matches!(kind, Alu::Adc | Alu::Sbb))
                && address.segment != SegmentReg::Cs
        }
        Op::Shift { dst, kind, count } => {
            matches!(
                count,
                Value::Immediate(_)
                    | Value::Register(Register {
                        index: 1,
                        bits: 8,
                        shift: 0
                    })
            ) && match dst {
                Value::Register(_) => kind <= 4 || (kind <= 6 && count == Value::Immediate(1)),
                Value::Memory { .. } => kind <= 2 && writable(dst),
                Value::Immediate(_) => false,
            }
        }
        Op::DoubleShift { dst, src, .. } => dst.bits == 32 && src.bits == 32,
        Op::Imul { dst, .. } | Op::ConditionalMove { dst, .. } | Op::BitScan { dst, .. } => {
            dst.bits == 32
        }
        Op::Multiply { bits: 32, .. } | Op::Divide { bits: 32, .. } => true,
        Op::Exchange { kind, dst, src } => {
            (src.bits == 32 || kind == ExchangeOp::Swap) && writable(dst)
        }
        Op::SetCondition { dst, .. } => writable(dst),
        Op::BitTest { src, kind, .. } => match src {
            Value::Register(_) => true,
            Value::Memory { .. } => kind == 0 || writable(src),
            Value::Immediate(_) => false,
        },
        Op::Movs { repeat: false, .. }
        | Op::String {
            kind: StringOp::Load | StringOp::Store,
            repeat: None,
            ..
        } => true,
        Op::ReadSegment { dst, .. } => writable(dst),
        Op::LoadSegment { segment, .. } => load_segment(segment),
        Op::PopSegment { segment, bits } => load_segment(segment) && stack(bits),
        #[cfg(rv32_jit)]
        Op::Xlat { .. } => true,
        Op::Push { bits, .. } => stack(bits),
        Op::Pop { dst } => stack(dst.bits),
        Op::PushAll { bits: 32 }
        | Op::PopAll { bits: 32 }
        | Op::PushFlags { bits: 32 }
        | Op::PopFlags { bits: 32 } => !code16 && stack(32),
        Op::PushSegment { bits, .. } | Op::Return { bits, .. } | Op::Leave { bits } => stack(bits),
        Op::Call {
            target: Value::Immediate(target),
            bits,
        } => stack(bits) && near(target),
        Op::Call { bits, .. } => stack(bits),
        Op::IndirectJump { src } => {
            let (Value::Register(Register { bits, .. }) | Value::Memory { bits, .. }) = src else {
                return false;
            };
            bits == 32 || code16
        }
        _ => false,
    }
}

#[derive(Clone, Copy)]
enum Src {
    /// The low bits of a register; higher bits may be unrelated.
    Reg(Reg),
    /// Bits 8..15 of a guest register (AH..BH).
    High(Reg),
    Imm(u32),
}

/// The low half of a guest register.
const fn word(index: u8) -> Register {
    Register {
        index,
        shift: 0,
        bits: 16,
    }
}

const fn guest(index: u8) -> Reg {
    GUESTS[index as usize]
}

fn register(register: Register) -> Src {
    if register.shift == 8 {
        Src::High(guest(register.index))
    } else {
        Src::Reg(guest(register.index))
    }
}

/// A condition as a compare-and-branch.
#[derive(Clone, Copy)]
struct Test(Cond, Reg, Reg);

impl Test {
    const fn invert(self) -> Self {
        Self(self.0.invert(), self.1, self.2)
    }
}

struct Lower {
    a: Assembler,
    facts: u32,
    /// The block's first EIP and native entry, for loops to itself.
    first: u32,
    entry: Label,
    /// The current flag record's kind; None when only KIND knows it.
    kind: Option<u32>,
    /// What KIND is known to contain.
    held: Option<u32>,
    /// A 32-bit compare's right operand register, for the instruction with
    /// this index: it follows the compare, so the register is unchanged.
    compared: Option<(usize, Reg)>,
    /// Guard failures: label, instruction, and the kind to put in KIND.
    misses: Vec<(Label, usize, Option<u32>)>,
    control_exits: Vec<(Label, u32, u32)>,
}

impl Lower {
    fn new(facts: u32, first: u32) -> Self {
        let mut a = Assembler::new();
        let entry = a.label();
        Self {
            a,
            facts,
            first,
            entry,
            kind: None,
            held: None,
            compared: None,
            misses: Vec::new(),
            control_exits: Vec::new(),
        }
    }

    fn emit(mut self, block: &Block) -> Vec<u16> {
        let needed = flag_requirements(block);
        let count = block.instructions.len() as i32;
        // Reserve the whole block, or return before its first instruction.
        let budget = self.a.label();
        self.a.bind(self.entry);
        self.a.addi(BUDGET, BUDGET, -count);
        self.a.branch(Cond::Lt, BUDGET, ZERO, budget);
        let mut terminated = false;
        let mut index = 0;
        while index < block.instructions.len() {
            if self.facts & STACK_FACT != 0
                && let Some((run, end)) = self.stack_run(block, index)
            {
                index += run;
                terminated = end;
                continue;
            }
            let instruction = &block.instructions[index];
            terminated =
                self.instruction(index, instruction.op, instruction.next_eip, needed[index]);
            index += 1;
        }
        if !terminated {
            self.exit_to(block.instructions.last().unwrap().next_eip);
        }
        let misses = core::mem::take(&mut self.misses);
        let tail = self.a.label();
        for &(label, index, kind) in &misses {
            self.a.bind(label);
            if let Some(kind) = kind {
                self.a.li(KIND, kind);
            }
            self.a.addi(BUDGET, BUDGET, count - index as i32);
            self.a
                .li(T0, block.instructions[index].eip.wrapping_sub(self.first));
            self.a.jump_near(tail);
        }
        self.a.bind(tail);
        if !misses.is_empty() {
            self.a.li(T1, self.first);
            self.a.bin(Bin::Add, T0, T0, T1);
            self.a.li(T1, EXIT_INTERPRET);
            self.a.jr(DISPATCH, LEAVE);
        }
        for (label, completed, exit) in core::mem::take(&mut self.control_exits) {
            // Unlike a miss, the control instruction has already committed.
            self.a.bind(label);
            self.a.addi(BUDGET, BUDGET, count - completed as i32);
            self.a
                .li(T0, block.instructions[completed as usize - 1].next_eip);
            self.a.li(T1, exit);
            self.a.jr(DISPATCH, LEAVE);
        }
        self.a.bind(budget);
        self.a.addi(BUDGET, BUDGET, count);
        self.a.li(T0, self.first);
        self.a.jr(DISPATCH, MISS);
        self.a.finish()
    }

    /// The precise exit before instruction `index`, shared by its guards.
    fn miss(&mut self, index: usize) -> Label {
        let kind = self.kind.filter(|_| self.held != self.kind);
        if let Some(&(label, i, k)) = self.misses.last() {
            if i == index && k == kind {
                return label;
            }
        }
        let label = self.a.label();
        self.misses.push((label, index, kind));
        label
    }

    /// A control instruction completed; only its successors are refunded. The
    /// caller has stored the flag kind.
    fn control_exit(&mut self, index: usize, exit: u32) -> Label {
        let label = self.a.label();
        self.control_exits.push((label, index as u32 + 1, exit));
        label
    }

    /// Continue at a static `eip`, probing its table slot inline.
    fn exit_to(&mut self, eip: u32) {
        self.store_kind();
        if eip == self.first {
            // This block is valid for the whole invocation, and its entry
            // reserves the next pass from the budget.
            return self.a.jump(self.entry);
        }
        self.a.li(T0, eip);
        if self.code16() {
            return self.dispatch();
        }
        let offset = table_slot(eip) as i32 * 8;
        let high = (offset + 0x800) >> 12;
        let low = offset - (high << 12);
        let row = if high == 0 {
            TABLE
        } else {
            self.a.lui(T1, high);
            self.a.bin(Bin::Add, T1, T1, TABLE);
            T1
        };
        let other = self.a.label();
        self.a.lw(T2, row, low);
        self.a.lw(T1, row, low + 4);
        self.a.branch(Cond::Ne, T2, T0, other);
        self.a.jr(T1, 0);
        self.a.bind(other);
        self.a.jr(DISPATCH, MISS);
    }

    /// Load the selector in T5, or leave before instruction `index`.
    fn load_segment(&mut self, segment: SegmentReg, index: usize) {
        let miss = self.miss(index);
        self.a.li(T4, segment as u32);
        self.a.call(DISPATCH, LOAD_SEGMENT);
        self.a.branch(Cond::Eq, T0, ZERO, miss);
    }

    /// Continue at the EIP in T0.
    fn exit(&mut self) {
        self.store_kind();
        self.dispatch();
    }

    fn dispatch(&mut self) {
        if self.code16() {
            self.a.lw(T1, FRAME, field!(tag));
            self.a.bin(Bin::Or, T0, T0, T1);
        }
        self.a.jr(DISPATCH, 0);
    }

    fn code16(&self) -> bool {
        self.facts & CODE16 != 0
    }

    /// Leave before instruction `index` unless the near target is in the segment.
    fn near(&mut self, target: Reg, index: usize) {
        let limit = self.facts >> 16;
        if self.code16() && limit < 0xffff {
            let miss = self.miss(index);
            self.a.li(T3, limit);
            self.a.branch(Cond::Ltu, T3, target, miss);
        }
    }

    // ----- Flag record -----

    fn set_kind(&mut self, kind: u32) {
        self.kind = Some(kind);
    }

    /// Make KIND current, as every successor block expects.
    fn store_kind(&mut self) {
        if let Some(kind) = self.kind.filter(|_| self.held != self.kind) {
            self.a.li(KIND, kind);
            self.held = Some(kind);
        }
    }

    /// Consume the old record. Changes T0, RA and the flag registers.
    fn explicit(&mut self) {
        if self.kind != Some(EXPLICIT) {
            self.store_kind();
            let done = self.a.label();
            if self.kind.is_none() {
                self.a.branch(Cond::Eq, KIND, ZERO, done);
            }
            self.a.call(DISPATCH, MATERIALIZE);
            self.held = None;
            self.a.mv(RESULT, T0);
            self.a.bind(done);
            self.kind = Some(EXPLICIT);
        }
    }

    /// dst = CF as 0 or 1. Changes T0 and RA. `dst` may be EXTRA only when the
    /// kind is known.
    fn carry(&mut self, dst: Reg) {
        let a = &mut self.a;
        let Some(kind) = self.kind else {
            // Loops ending in INC or DEC arrive with CF in EXTRA.
            assert_ne!(dst, EXTRA);
            let done = a.label();
            a.andi(dst, EXTRA, 1);
            a.slli(T0, KIND, 31 - NEW_CF.trailing_zeros() as u8);
            a.branch(Cond::Lt, T0, ZERO, done);
            a.call(DISPATCH, CARRY);
            a.andi(dst, T0, 1);
            a.bind(done);
            return;
        };
        if kind & NEW_CF != 0 {
            return a.andi(dst, EXTRA, 1);
        }
        match operation(kind) {
            EXPLICIT => a.andi(dst, RESULT, 1),
            ADD => a.bin(Bin::Sltu, dst, RESULT, LHS),
            SUB => a.bin(Bin::Sltu, dst, LHS, RESULT),
            op @ (ADC | SBB) => {
                a.bin(Bin::Xor, T0, LHS, RESULT);
                a.sltiu(T0, T0, 1);
                a.bin(Bin::And, T0, T0, EXTRA);
                if op == ADC {
                    a.bin(Bin::Sltu, dst, RESULT, LHS);
                } else {
                    a.bin(Bin::Sltu, dst, LHS, RESULT);
                }
                a.bin(Bin::Or, dst, dst, T0);
            }
            op @ (SHL | SHR | SAR) => {
                // Shifts use the low five bits, so -count is 32 - count.
                if op == SHL {
                    a.bin(Bin::Sub, T0, ZERO, EXTRA);
                } else {
                    a.addi(T0, EXTRA, -1);
                }
                a.bin(Bin::Srl, dst, LHS, T0);
                a.andi(dst, dst, 1);
            }
            _ => a.li(dst, 0),
        }
    }

    /// Move CF to EXTRA, before an instruction that replaces the other flags.
    /// Changes T0, T3 and RA.
    fn keep_carry(&mut self) {
        match self.kind {
            Some(kind) if kind & NEW_CF != 0 => {}
            Some(_) => self.carry(EXTRA),
            None => {
                self.carry(T3);
                self.a.mv(EXTRA, T3);
            }
        }
    }

    /// Replace CF, OF or ZF by 0/1 registers (not T0), keeping all other
    /// flags. Changes T0 and RA.
    fn replace(&mut self, carry: Option<Reg>, overflow: Option<Reg>, zero: Option<Reg>) {
        if !self
            .kind
            .is_some_and(|k| matches!(operation(k), EXPLICIT | LOGIC | ADD | SUB))
        {
            self.explicit();
        }
        let kind = self.kind.unwrap();
        let a = &mut self.a;
        if operation(kind) == EXPLICIT {
            let mut mask = 0;
            for (value, flag) in [(carry, CF), (overflow, OF), (zero, ZF)] {
                if value.is_some() {
                    mask |= flag;
                }
            }
            // RESULT holds only status bits; either form fits 12 bits.
            let keep = if mask & OF != 0 {
                (STATUS & !mask) as i32
            } else {
                !(mask as i32)
            };
            a.andi(RESULT, RESULT, keep);
            for (value, flag) in [(carry, CF), (overflow, OF), (zero, ZF)] {
                if let Some(value) = value {
                    a.slli(T0, value, flag.trailing_zeros() as u8);
                    a.bin(Bin::Or, RESULT, RESULT, T0);
                }
            }
            return;
        }
        let mut new = 0;
        for (bit, value) in [carry, overflow, zero].into_iter().enumerate() {
            let Some(value) = value else { continue };
            if new == 0 {
                a.slli(T0, value, bit as u8);
            } else {
                a.bin([Bin::Add, Bin::Sh1add, Bin::Sh2add][bit], T0, value, T0);
            }
            new |= 1 << bit;
        }
        let others = (kind >> REPLACED) & !new;
        if others != 0 {
            a.andi(EXTRA, EXTRA, others as i32);
            a.bin(Bin::Or, EXTRA, EXTRA, T0);
        } else {
            a.mv(EXTRA, T0);
        }
        self.set_kind(kind | new << REPLACED);
    }
}

// ----- Conditions -----

impl Lower {
    /// Evaluate x86 condition `cc` for instruction `index` as a comparison.
    /// Changes T0, T3 and RA.
    fn condition(&mut self, cc: u8, index: usize) -> Test {
        if self.kind.is_none() {
            // Test the incoming record without forcing the other flags.
            match cc >> 1 {
                1 => {
                    self.carry(T3);
                    return Test(if cc & 1 == 0 { Cond::Ne } else { Cond::Eq }, T3, ZERO);
                }
                2 | 4 => {
                    let a = &mut self.a;
                    let done = a.label();
                    let lazy = a.label();
                    let zero = cc >> 1 == 2;
                    a.branch(Cond::Ne, KIND, ZERO, lazy);
                    a.andi(T0, RESULT, if zero { ZF } else { SF } as i32);
                    a.jump_near(done);
                    a.bind(lazy);
                    if zero {
                        a.sltiu(T0, RESULT, 1);
                        a.slli(T3, KIND, 31 - NEW_ZF.trailing_zeros() as u8);
                        a.branch(Cond::Ge, T3, ZERO, done);
                        a.andi(T0, EXTRA, 4);
                    } else {
                        a.srli(T0, RESULT, 31);
                    }
                    a.bind(done);
                    return Test(if cc & 1 == 0 { Cond::Ne } else { Cond::Eq }, T0, ZERO);
                }
                _ => self.explicit(),
            }
        }
        let kind = self.kind.unwrap();
        let compared = self
            .compared
            .filter(|&(user, _)| user == index)
            .map(|(_, reg)| reg);
        let test = self.even_condition(cc >> 1, kind, compared);
        if cc & 1 == 0 { test } else { test.invert() }
    }

    fn even_condition(&mut self, cc: u8, kind: u32, compared: Option<Reg>) -> Test {
        let op = operation(kind);
        if op == EXPLICIT {
            let mask = match cc {
                0 => return Test(Cond::Lt, self.overflow_sign(kind), ZERO),
                1 => CF,
                2 => ZF,
                3 => CF | ZF,
                4 => SF,
                5 => 4,
                _ => {
                    // SF ^ OF in the sign bit, then ZF for LE.
                    let a = &mut self.a;
                    a.slli(T0, RESULT, 24);
                    a.slli(T3, RESULT, 20);
                    a.bin(Bin::Xor, T0, T0, T3);
                    if cc == 6 {
                        return Test(Cond::Lt, T0, ZERO);
                    }
                    a.srli(T0, T0, 31);
                    a.andi(T3, RESULT, ZF as i32);
                    a.bin(Bin::Or, T0, T0, T3);
                    return Test(Cond::Ne, T0, ZERO);
                }
            };
            self.a.andi(T0, RESULT, mask as i32);
            return Test(Cond::Ne, T0, ZERO);
        }
        // A subtraction without the replaced flags compares its operands.
        let mut operands = |replaced: u32| {
            if op != SUB || kind & replaced != 0 {
                return None;
            }
            Some(compared.unwrap_or_else(|| {
                self.a.bin(Bin::Sub, T0, LHS, RESULT);
                T0
            }))
        };
        match cc {
            3 => {
                if let Some(rhs) = operands(NEW_CF | NEW_ZF) {
                    return Test(Cond::Geu, rhs, LHS);
                }
            }
            6 => {
                if let Some(rhs) = operands(NEW_OF) {
                    return Test(Cond::Lt, LHS, rhs);
                }
            }
            7 => {
                if let Some(rhs) = operands(NEW_OF | NEW_ZF) {
                    return Test(Cond::Ge, rhs, LHS);
                }
            }
            _ => {}
        }
        match cc {
            0 => Test(Cond::Lt, self.overflow_sign(kind), ZERO),
            1 if kind & NEW_CF == 0 && op == ADD => Test(Cond::Ltu, RESULT, LHS),
            1 if kind & NEW_CF == 0 && op == SUB => Test(Cond::Ltu, LHS, RESULT),
            1 => {
                self.carry(T3);
                Test(Cond::Ne, T3, ZERO)
            }
            2 if kind & NEW_ZF == 0 => Test(Cond::Eq, RESULT, ZERO),
            2 => {
                self.zero(kind, T0);
                Test(Cond::Ne, T0, ZERO)
            }
            3 => {
                self.carry(T3);
                self.zero(kind, T0);
                self.a.bin(Bin::Or, T0, T0, T3);
                Test(Cond::Ne, T0, ZERO)
            }
            4 => Test(Cond::Lt, RESULT, ZERO),
            5 => {
                self.a.srli(T0, RESULT, alignment(kind));
                self.a.andi(T0, T0, 255);
                self.a.unary(Unary::Cpop, T0, T0);
                self.a.andi(T0, T0, 1);
                Test(Cond::Eq, T0, ZERO)
            }
            _ => {
                let overflow = self.overflow_sign(kind);
                self.a.bin(Bin::Xor, T0, overflow, RESULT);
                if cc == 6 {
                    return Test(Cond::Lt, T0, ZERO);
                }
                self.a.srli(T0, T0, 31);
                self.zero(kind, T3);
                self.a.bin(Bin::Or, T0, T0, T3);
                Test(Cond::Ne, T0, ZERO)
            }
        }
    }

    /// dst = nonzero when ZF is set.
    fn zero(&mut self, kind: u32, dst: Reg) {
        if kind & NEW_ZF != 0 {
            self.a.andi(dst, EXTRA, 4);
        } else {
            self.a.sltiu(dst, RESULT, 1);
        }
    }

    /// A register whose sign bit is OF. Changes T0, T3 and RA.
    fn overflow_sign(&mut self, kind: u32) -> Reg {
        if kind & NEW_OF != 0 {
            self.a.slli(T0, EXTRA, 30);
            return T0;
        }
        let op = operation(kind);
        if op == SHL {
            self.carry(T3);
        }
        let a = &mut self.a;
        match op {
            EXPLICIT => a.slli(T0, RESULT, 20),
            ADD | ADC => {
                a.bin(Bin::Sub, T3, RESULT, LHS);
                if op == ADC {
                    a.bin(Bin::Sub, T3, T3, EXTRA);
                }
                a.bin(Bin::Xor, T3, T3, RESULT);
                a.bin(Bin::Xor, T0, LHS, RESULT);
                a.bin(Bin::And, T0, T0, T3);
            }
            SUB | SBB => {
                a.bin(Bin::Sub, T3, LHS, RESULT);
                if op == SBB {
                    a.bin(Bin::Sub, T3, T3, EXTRA);
                }
                a.bin(Bin::Xor, T3, T3, LHS);
                a.bin(Bin::Xor, T0, LHS, RESULT);
                a.bin(Bin::And, T0, T0, T3);
            }
            SHL => {
                // CF ^ SF for every count.
                a.slli(T3, T3, 31);
                a.bin(Bin::Xor, T0, T3, RESULT);
            }
            SHR => {
                // The old sign for a count of one, otherwise clear.
                a.addi(T3, EXTRA, -1);
                a.sltiu(T3, T3, 1);
                a.bin(Bin::Sub, T3, ZERO, T3);
                a.slli(T0, LHS, alignment(kind));
                a.bin(Bin::And, T0, T0, T3);
            }
            _ => return ZERO,
        }
        T0
    }

    /// dst = 1 if `test` holds, else 0.
    fn truth(&mut self, test: Test, dst: Reg) {
        let Test(cond, x, y) = test;
        let a = &mut self.a;
        match cond {
            Cond::Eq | Cond::Ne => {
                let value = if y == ZERO {
                    x
                } else {
                    a.bin(Bin::Xor, dst, x, y);
                    dst
                };
                if cond == Cond::Eq {
                    a.sltiu(dst, value, 1);
                } else {
                    a.bin(Bin::Sltu, dst, ZERO, value);
                }
            }
            Cond::Lt | Cond::Ge => a.bin(Bin::Slt, dst, x, y),
            Cond::Ltu | Cond::Geu => a.bin(Bin::Sltu, dst, x, y),
        }
        if matches!(cond, Cond::Ge | Cond::Geu) {
            a.xori(dst, dst, 1);
        }
    }

    fn branch(&mut self, test: Test, label: Label) {
        self.a.branch(test.0, test.1, test.2, label);
    }

    // ----- Operands -----

    /// A register holding `src` in its low bits.
    fn low(&mut self, src: Src, scratch: Reg) -> Reg {
        match src {
            Src::Reg(reg) => return reg,
            Src::High(reg) => self.a.srli(scratch, reg, 8),
            Src::Imm(0) => return ZERO,
            Src::Imm(value) => self.a.li(scratch, value),
        }
        scratch
    }

    /// dst = `src` in the high `bits` bits, with zero low bits.
    fn top(&mut self, src: Src, bits: u8, dst: Reg) {
        let align = 32 - bits;
        match src {
            Src::Reg(reg) => self.a.slli(dst, reg, align),
            Src::High(reg) => {
                self.a.srli(dst, reg, 8);
                self.a.slli(dst, dst, 24);
            }
            Src::Imm(value) => self.a.li(dst, value << align),
        }
    }

    /// Write the low bits of `value`. `clean`: its higher bits are zero.
    /// Changes T0.
    fn write_low(&mut self, dst: Register, value: Reg, clean: bool) {
        let target = guest(dst.index);
        if value == target && dst.shift == 0 {
            return;
        }
        let a = &mut self.a;
        if dst.bits == 32 {
            return a.mv(target, value);
        }
        let value = if clean {
            value
        } else {
            if dst.bits == 8 {
                a.andi(T0, value, 255);
            } else {
                a.zext_h(T0, value);
            }
            T0
        };
        if dst.bits == 16 {
            a.srli(target, target, 16);
            a.slli(target, target, 16);
            a.bin(Bin::Or, target, target, value);
        } else {
            if dst.shift != 0 {
                a.rori(target, target, 8);
            }
            a.andi(target, target, -256);
            a.bin(Bin::Or, target, target, value);
            if dst.shift != 0 {
                a.rori(target, target, 24);
            }
        }
    }

    /// Write a top-aligned value whose low bits are zero. Changes T0.
    fn write_top(&mut self, dst: Register, value: Reg) {
        if dst.bits == 32 {
            self.a.mv(guest(dst.index), value);
        } else {
            self.a.srli(T0, value, 32 - dst.bits);
            self.write_low(dst, T0, true);
        }
    }

    /// dst = lhs `kind` rhs without flags; ADC and SBB add no carry here.
    /// Only the low bits matter for narrow operands. Changes T0.
    fn operate(&mut self, kind: Alu, dst: Reg, lhs: Reg, rhs: Src) {
        let a = &mut self.a;
        if let Src::Imm(value) = rhs {
            let signed = value as i32;
            let fits = (-2048..2048).contains(&signed);
            match kind {
                Alu::Add | Alu::Adc => return a.add_imm(dst, lhs, value, T0),
                Alu::Sub | Alu::Sbb | Alu::Cmp => {
                    return a.add_imm(dst, lhs, value.wrapping_neg(), T0);
                }
                Alu::And | Alu::Test if fits => return a.andi(dst, lhs, signed),
                Alu::And | Alu::Test if value == 0xffff => return a.zext_h(dst, lhs),
                Alu::Or if fits => return a.ori(dst, lhs, signed),
                Alu::Xor if fits => return a.xori(dst, lhs, signed),
                _ => {}
            }
        }
        let rhs = self.low(rhs, T0);
        let op = match kind {
            Alu::Add | Alu::Adc => Bin::Add,
            Alu::Sub | Alu::Sbb | Alu::Cmp => Bin::Sub,
            Alu::And | Alu::Test => Bin::And,
            Alu::Or => Bin::Or,
            Alu::Xor => Bin::Xor,
        };
        self.a.bin(op, dst, lhs, rhs);
    }

    // ----- Memory -----

    fn flat(&self, segment: SegmentReg, write: bool) -> bool {
        self.facts & 1 << (segment as u32 + if write { 8 } else { 0 }) != 0
    }

    /// The x86 offset, in `dst` unless it is a bare guest register. Changes T3.
    fn offset(&mut self, address: Address, dst: Reg) -> Reg {
        if address.bits == 16 {
            let wide = Address {
                bits: 32,
                ..address
            };
            let value = self.offset(wide, dst);
            self.a.zext_h(dst, value);
            return dst;
        }
        let a = &mut self.a;
        let base = match (address.base, address.index) {
            (Some(base), Some(index)) => {
                let op = [Bin::Add, Bin::Sh1add, Bin::Sh2add, Bin::Sh3add];
                a.bin(op[address.scale as usize], dst, guest(index), guest(base));
                dst
            }
            (Some(base), None) => guest(base),
            (None, Some(index)) if address.scale == 0 => guest(index),
            (None, Some(index)) => {
                a.slli(dst, guest(index), address.scale);
                dst
            }
            (None, None) => {
                a.li(dst, address.displacement);
                return dst;
            }
        };
        if address.displacement == 0 {
            return base;
        }
        a.add_imm(dst, base, address.displacement, T3);
        dst
    }

    /// Check permission and an inclusive, nonwrapping offset range, then add
    /// the segment base. The result is in T0. Changes T1 and T2.
    fn checked(
        &mut self,
        segment: SegmentReg,
        offset: Reg,
        pointer_bits: u8,
        bytes: i32,
        write: bool,
        miss: Label,
    ) -> Reg {
        let index = segment as i32;
        let slot = index + if write { 6 } else { 0 };
        let narrow = self.code16() && pointer_bits == 16;
        let bounds = field!(bounds) + slot * 8;
        let a = &mut self.a;
        if narrow {
            let last = if bytes > 1 {
                a.addi(T2, offset, bytes - 1);
                T2
            } else {
                offset
            };
            a.lw(T1, FRAME, field!(ends) + slot * 4);
            a.branch(Cond::Geu, last, T1, miss);
            a.lw(T1, FRAME, field!(bases) + index * 4);
            a.bin(Bin::Add, T0, offset, T1);
            return T0;
        }
        a.lw(T1, FRAME, bounds);
        a.branch(Cond::Ltu, offset, T1, miss);
        let last = if bytes > 1 {
            a.addi(T2, offset, bytes - 1);
            a.branch(Cond::Ltu, T2, offset, miss);
            T2
        } else {
            offset
        };
        a.lw(T1, FRAME, bounds + 4);
        a.branch(Cond::Ltu, T1, last, miss);
        a.lw(T1, FRAME, field!(bases) + index * 4);
        a.bin(Bin::Add, T0, offset, T1);
        T0
    }

    /// Software TLB hit for every byte; leaves the host address in T1. The
    /// tag must equal the last byte's page: a split page or 32-bit wrap
    /// selects another page, and a stale tag has nonzero low bits. Changes T2
    /// and T3. Flat stack runs can also check a second row.
    fn guard(&mut self, linear: Reg, bytes: i32, write: bool, miss: Label) {
        assert!(![T1, T2, T3].contains(&linear));
        let a = &mut self.a;
        // Form the last page and first row in parallel. Only the address
        // arithmetic precedes the branch, never the guest memory access.
        a.srli(T1, linear, 8);
        let last = if bytes > 1 {
            a.addi(T3, linear, bytes - 1);
            T3
        } else {
            linear
        };
        a.bin(Bin::And, T1, T1, ROW);
        a.bin(Bin::And, T3, last, PAGE);
        a.bin(Bin::Add, T1, T1, TLB);
        a.lw(T2, T1, if write { WRITE_TAG } else { TAG });
        a.lw(T1, T1, 0);
        a.bin(Bin::Xor, T2, T2, TLB_STATE);
        a.bin(Bin::Add, T1, T1, linear);
        a.branch(Cond::Ne, T2, T3, miss);
    }

    /// T1 = host address of a memory operand of instruction `index`.
    fn access(&mut self, address: Address, bits: u8, write: bool, index: usize) {
        let offset = self.offset(address, T0);
        self.access_at(address, offset, bits, write, index);
    }

    fn access_at(&mut self, address: Address, offset: Reg, bits: u8, write: bool, index: usize) {
        // The translation overwrites T2.
        self.compared = self.compared.filter(|&(_, reg)| reg != T2);
        let miss = self.miss(index);
        let bytes = i32::from(bits / 8);
        let linear = if self.flat(address.segment, write) {
            offset
        } else {
            self.checked(address.segment, offset, address.bits, bytes, write, miss)
        };
        self.guard(linear, bytes, write, miss);
    }

    /// T1 = host address of `bytes` at stack offset `offset`. With the flat
    /// fact, `offset` stays in its register.
    fn stack(&mut self, offset: Reg, bytes: i32, write: bool, index: usize) {
        let miss = self.miss(index);
        let linear = if self.facts & STACK_FACT != 0 {
            offset
        } else {
            self.checked(SegmentReg::Ss, offset, 16, bytes, write, miss)
        };
        self.guard(linear, bytes, write, miss);
    }

    // Flat dword stack operations can share a translation, including the
    // return address of a final near CALL or RET.
    // Exclude operands that need the intermediate ESP or another translation.
    fn stack_run(&mut self, block: &Block, index: usize) -> Option<(usize, bool)> {
        let direction = |op| match op {
            Op::Push {
                src: Value::Register(r),
                bits: 32,
            } if r.index != 4 => Some(true),
            Op::Push {
                src: Value::Immediate(_),
                bits: 32,
            }
            | Op::Call {
                target: Value::Immediate(_),
                bits: 32,
            } => Some(true),
            Op::Pop { dst } if dst.bits == 32 && dst.index != 4 => Some(false),
            Op::Return { bits: 32, .. } => Some(false),
            _ => None,
        };
        let ops = &block.instructions[index..];
        let push = direction(ops[0].op)?;
        let len = ops
            .iter()
            .take(STACK_WORDS)
            .take_while(|i| direction(i.op) == Some(push))
            .count();
        if len < 2 {
            return None;
        }
        let bytes = len as i32 * 4;
        let miss = self.miss(index);
        let transfer = |this: &mut Self, i: usize, addr: Reg| {
            let offset = i as i32 * 4;
            match ops[i].op {
                Op::Push { src, .. } => {
                    let value = this.load(src, index, T5);
                    let value = this.low(value, T5);
                    this.a.sw(value, addr, bytes - offset - 4);
                }
                Op::Pop { dst } => this.a.lw(guest(dst.index), addr, offset),
                Op::Call { .. } => {
                    this.a.li(T5, ops[i].next_eip);
                    this.a.sw(T5, addr, 0);
                }
                Op::Return { .. } => this.a.lw(T0, addr, offset),
                _ => unreachable!(),
            }
        };
        self.a.addi(T0, ESP, if push { -bytes } else { bytes - 1 });
        self.a
            .call(DISPATCH, if push { STACK_PUSH } else { STACK_POP });
        let done = self.a.label();
        if len <= STACK_BASES.len() {
            let direct = self.a.label();
            self.a.branch(Cond::Eq, T2, T3, direct);
            self.a.branch(Cond::Eq, T2, ZERO, miss);
            for i in 0..len {
                let word = if push { len - 1 - i } else { i };
                let addr = if word + 1 == len {
                    T3
                } else {
                    STACK_BASES[word]
                };
                transfer(self, i, addr);
            }
            self.a.jump_near(done);
            self.a.bind(direct);
        } else {
            self.a.branch(Cond::Eq, T1, ZERO, miss);
        }
        for i in 0..len {
            transfer(self, i, T1);
        }
        if push {
            self.a.branch(Cond::Ne, T0, ESP, done);
            self.a.call(DISPATCH, SPLIT_STORE);
        }
        self.a.bind(done);
        let tail = ops[len - 1].op;
        if let Op::Return { pop, .. } = tail {
            self.move_stack(ESP, bytes + i32::from(pop));
            self.exit();
            return Some((len, true));
        }
        self.a.addi(ESP, ESP, if push { -bytes } else { bytes });
        if let Op::Call {
            target: Value::Immediate(target),
            ..
        } = tail
        {
            self.exit_to(target);
            return Some((len, true));
        }
        Some((len, false))
    }

    /// Reserve `slot` stack bytes and guard the first `bytes` of them.
    fn push_slot(&mut self, slot: i32, bytes: i32, index: usize) {
        self.a.addi(T0, ESP, -slot);
        if self.code16() {
            self.a.zext_h(T0, T0);
        }
        self.stack(T0, bytes, true, index);
    }

    /// Commit the stack pointer after the store.
    fn pushed(&mut self, slot: i32) {
        self.move_stack(ESP, -slot);
    }

    /// The stack pointer becomes `from + bytes`; a 16-bit one keeps the upper
    /// half of ESP. Changes T2 and T3 then.
    fn move_stack(&mut self, from: Reg, bytes: i32) {
        if self.code16() {
            self.a.add_imm(T2, from, bytes as u32, T3);
            self.a.zext_h(T2, T2);
            self.write_low(word(4), T2, true);
        } else {
            self.a.add_imm(ESP, from, bytes as u32, T3);
        }
    }

    /// Guard `bytes` at the stack offset in `pointer`, a guest register.
    fn stack_top(&mut self, pointer: Reg, bytes: i32, index: usize) {
        let offset = if self.code16() {
            self.a.zext_h(T0, pointer);
            T0
        } else {
            pointer
        };
        self.stack(offset, bytes, false, index);
    }

    /// PUSH a value held outside the guard's registers.
    fn push(&mut self, value: Reg, bits: u8, index: usize) {
        assert!(![T0, T1, T2, T3].contains(&value));
        let bytes = i32::from(bits / 8);
        self.push_slot(bytes, bytes, index);
        self.a.store(bits, value, T1, 0);
        self.pushed(bytes);
    }

    /// Read an operand; memory is zero-extended into `into`.
    fn load(&mut self, value: Value, index: usize, into: Reg) -> Src {
        match value {
            Value::Memory { address, bits } => {
                self.access(address, bits, false, index);
                self.a.load(bits, false, into, T1, 0);
                Src::Reg(into)
            }
            Value::Register(reg) => register(reg),
            Value::Immediate(value) => Src::Imm(value),
        }
    }
}

// ----- Arithmetic -----

/// The record a kept ALU result leaves, and whether it needs the left operand.
fn recorded(kind: Alu) -> (u32, bool) {
    match kind {
        Alu::Add => (ADD, true),
        Alu::Adc => (ADC, true),
        Alu::Sub | Alu::Cmp => (SUB, true),
        Alu::Sbb => (SBB, true),
        Alu::And | Alu::Or | Alu::Xor | Alu::Test => (LOGIC, false),
    }
}

impl Lower {
    /// dst = lhs `kind` rhs, with flags if any are needed. `dst` is None for
    /// CMP and TEST. The operands may be in guest registers, T2 or LHS.
    #[allow(clippy::too_many_arguments)]
    fn alu(
        &mut self,
        kind: Alu,
        bits: u8,
        lhs: Src,
        rhs: Src,
        needed: u32,
        dst: Option<Register>,
        keep_carry: bool,
    ) {
        let (record, saves_lhs) = recorded(kind);
        if needed == 0 {
            let Some(dst) = dst else { return };
            if matches!(kind, Alu::Adc | Alu::Sbb) {
                self.carry(T5);
            }
            if bits == 32 {
                let target = guest(dst.index);
                self.operate(kind, target, target, rhs);
                self.add_carry(kind, target);
            } else {
                let left = self.low(lhs, T3);
                self.operate(kind, T3, left, rhs);
                self.write_low(dst, T3, false);
            }
            return;
        }
        if matches!(kind, Alu::Adc | Alu::Sbb) {
            self.carry(T5);
        }
        if keep_carry {
            self.keep_carry();
        }
        if bits == 32 {
            let left = self.low(lhs, T3);
            if saves_lhs {
                self.a.mv(LHS, left);
            }
            let target = dst.map_or(RESULT, |dst| guest(dst.index));
            if matches!(rhs, Src::Reg(right) if right == left) && kind == Alu::Test {
                self.a.mv(RESULT, left);
            } else {
                self.operate(kind, target, left, rhs);
            }
            self.add_carry(kind, target);
            self.a.mv(RESULT, target);
            if matches!(kind, Alu::Adc | Alu::Sbb) {
                self.a.mv(EXTRA, T5);
            }
        } else {
            let left = if saves_lhs { LHS } else { T0 };
            self.top(rhs, bits, T3);
            self.top(lhs, bits, left);
            self.operate(kind, RESULT, left, Src::Reg(T3));
            if let Some(dst) = dst {
                self.write_top(dst, RESULT);
            }
        }
        self.set_kind(self::kind(record, bits) | if keep_carry { NEW_CF } else { 0 });
    }

    /// CMP or TEST. After a 32-bit CMP the next instruction may compare the
    /// operands themselves: `lhs` is in LHS and `rhs` stays in its register.
    fn compare(&mut self, index: usize, kind: Alu, bits: u8, lhs: Src, rhs: Src, needed: u32) {
        self.alu(kind, bits, lhs, rhs, needed, None, false);
        if bits == 32 && kind == Alu::Cmp && needed != 0 {
            self.compared = match rhs {
                Src::Reg(reg) => Some((index + 1, reg)),
                Src::Imm(0) => Some((index + 1, ZERO)),
                _ => None,
            };
        }
    }

    /// Finish ADC or SBB with the carry in T5.
    fn add_carry(&mut self, kind: Alu, value: Reg) {
        match kind {
            Alu::Adc => self.a.bin(Bin::Add, value, value, T5),
            Alu::Sbb => self.a.bin(Bin::Sub, value, value, T5),
            _ => {}
        }
    }

    /// Read-modify-write at the host address in T1, after its write guard.
    fn memory_alu(&mut self, kind: Alu, bits: u8, rhs: Src, needed: u32, keep_carry: bool) {
        let (record, saves_lhs) = recorded(kind);
        if matches!(kind, Alu::Adc | Alu::Sbb) {
            self.carry(T5);
        }
        if needed != 0 && keep_carry {
            self.keep_carry();
        }
        if needed == 0 || bits == 32 {
            let old = if needed != 0 && saves_lhs { LHS } else { T2 };
            let new = if needed != 0 { RESULT } else { T2 };
            self.a.load(bits, false, old, T1, 0);
            self.operate(kind, new, old, rhs);
            self.add_carry(kind, new);
            self.a.store(bits, new, T1, 0);
            if needed == 0 {
                return;
            }
            if matches!(kind, Alu::Adc | Alu::Sbb) {
                self.a.mv(EXTRA, T5);
            }
        } else {
            let left = if saves_lhs { LHS } else { T2 };
            self.top(rhs, bits, T3);
            self.a.load(bits, false, T2, T1, 0);
            self.a.slli(left, T2, 32 - bits);
            self.operate(kind, RESULT, left, Src::Reg(T3));
            self.a.srli(T2, RESULT, 32 - bits);
            self.a.store(bits, T2, T1, 0);
        }
        self.set_kind(self::kind(record, bits) | if keep_carry { NEW_CF } else { 0 });
    }

    // ----- Instructions -----

    /// Lower one instruction. Returns true after an unconditional exit.
    fn instruction(&mut self, index: usize, op: Op, next: u32, needed: u32) -> bool {
        match op {
            Op::Nop => {}
            Op::Mov { dst, src } => match src {
                Value::Register(src) if src == dst => {}
                Value::Immediate(value) if dst.bits == 32 => {
                    self.a.li(guest(dst.index), value);
                }
                Value::Memory { address, bits: 32 } => {
                    self.access(address, 32, false, index);
                    self.a.lw(guest(dst.index), T1, 0);
                }
                Value::Memory { .. } => {
                    self.load(src, index, T2);
                    self.write_low(dst, T2, true);
                }
                Value::Immediate(value) => {
                    let value = self.low(Src::Imm(value & (u32::MAX >> (32 - dst.bits))), T2);
                    self.write_low(dst, value, true);
                }
                Value::Register(src) => {
                    let value = self.low(register(src), T2);
                    self.write_low(dst, value, false);
                }
            },
            Op::Store { address, bits, src } => {
                self.access(address, bits, true, index);
                let src = match src {
                    Value::Register(reg) => register(reg),
                    Value::Immediate(value) => Src::Imm(value),
                    Value::Memory { .. } => unreachable!(),
                };
                let value = self.low(src, T2);
                self.a.store(bits, value, T1, 0);
            }
            Op::Alu { kind, dst, src } => {
                let rhs = self.load(src, index, T2);
                if matches!(kind, Alu::Cmp | Alu::Test) {
                    self.compare(index, kind, dst.bits, register(dst), rhs, needed);
                } else {
                    self.alu(kind, dst.bits, register(dst), rhs, needed, Some(dst), false);
                }
            }
            Op::Compare {
                lhs,
                rhs,
                bits,
                test,
            } => {
                let left = self.load(lhs, index, T2);
                let right = match rhs {
                    Value::Register(reg) => register(reg),
                    Value::Immediate(value) => Src::Imm(value),
                    Value::Memory { .. } => unreachable!(),
                };
                let kind = if test { Alu::Test } else { Alu::Cmp };
                self.compare(index, kind, bits, left, right, needed);
            }
            Op::MemoryAlu {
                kind,
                address,
                bits,
                src,
                preserve_carry,
            } => {
                self.access(address, bits, true, index);
                let rhs = match src {
                    Value::Register(reg) => register(reg),
                    Value::Immediate(value) => Src::Imm(value),
                    Value::Memory { .. } => unreachable!(),
                };
                self.memory_alu(kind, bits, rhs, needed, preserve_carry);
            }
            Op::IncDec { dst, decrement } => {
                let kind = if decrement { Alu::Sub } else { Alu::Add };
                let one = Src::Imm(1);
                self.alu(kind, dst.bits, register(dst), one, needed, Some(dst), true);
            }
            Op::Not { dst } => {
                let target = guest(dst.index);
                match (dst.bits, dst.shift) {
                    (32, _) => self.a.xori(target, target, -1),
                    (8, 0) => self.a.xori(target, target, 255),
                    _ => {
                        self.a.li(T0, (u32::MAX >> (32 - dst.bits)) << dst.shift);
                        self.a.bin(Bin::Xor, target, target, T0);
                    }
                }
            }
            Op::Negate { dst } => {
                // 0 - dst, so CF is dst != 0.
                if dst.bits == 32 {
                    let target = guest(dst.index);
                    self.a.bin(Bin::Sub, target, ZERO, target);
                    if needed != 0 {
                        self.a.mv(RESULT, target);
                    }
                } else {
                    self.top(register(dst), dst.bits, T3);
                    let result = if needed != 0 { RESULT } else { T3 };
                    self.a.bin(Bin::Sub, result, ZERO, T3);
                    self.write_top(dst, result);
                }
                if needed != 0 {
                    self.a.li(LHS, 0);
                    self.set_kind(kind(SUB, dst.bits));
                }
            }
            Op::Lea { dst, address } => {
                let into = if dst.bits == 32 { guest(dst.index) } else { T2 };
                let value = self.offset(address, into);
                self.write_low(dst, value, false);
            }
            Op::Extend {
                dst,
                src,
                source_bits,
                signed,
            } => {
                let target = if dst.bits == 32 { guest(dst.index) } else { T2 };
                match src {
                    Value::Register(reg) => {
                        self.extend(target, register(reg), source_bits, signed);
                    }
                    Value::Memory { address, .. } => {
                        self.access(address, source_bits, false, index);
                        self.a.load(source_bits, signed, target, T1, 0);
                    }
                    Value::Immediate(_) => unreachable!(),
                }
                self.write_low(dst, target, false);
            }
            Op::SignExtendPair { bits } => {
                let (eax, edx) = (guest(0), guest(2));
                if bits == 32 {
                    self.a.srai(edx, eax, 31);
                } else {
                    self.a.slli(T2, eax, 16);
                    self.a.srai(T2, T2, 31);
                    let dx = Register {
                        index: 2,
                        shift: 0,
                        bits: 16,
                    };
                    self.write_low(dx, T2, false);
                }
            }
            Op::ByteSwap { dst } => {
                let target = guest(dst.index);
                self.a.unary(Unary::Rev8, target, target);
            }
            Op::Shift { dst, kind, count } => self.shift(index, dst, kind, count, needed),
            Op::DoubleShift {
                dst,
                src,
                right,
                count,
            } => self.double_shift(dst, src, right, count, needed),
            Op::Imul { dst, lhs, rhs } => {
                // At most one operand is in memory.
                let left = self.load(lhs, index, T2);
                let right = self.load(rhs, index, T2);
                let left = self.low(left, T2);
                let right = self.low(right, T3);
                let target = guest(dst.index);
                if needed == 0 {
                    self.a.bin(Bin::Mul, target, left, right);
                } else {
                    self.a.bin(Bin::Mulh, T4, left, right);
                    self.a.bin(Bin::Mul, T0, left, right);
                    self.a.mv(target, T0);
                    self.multiplied(true, T0, T4);
                }
            }
            Op::Multiply { src, signed, .. } => {
                let value = self.load(src, index, T2);
                let value = self.low(value, T2);
                let (eax, edx) = (guest(0), guest(2));
                let high = if signed { Bin::Mulh } else { Bin::Mulhu };
                self.a.bin(high, T4, eax, value);
                self.a.bin(Bin::Mul, T0, eax, value);
                self.a.mv(eax, T0);
                self.a.mv(edx, T4);
                if needed != 0 {
                    self.multiplied(signed, T0, T4);
                }
            }
            Op::Divide { src, signed, .. } => self.divide(index, src, signed),
            Op::Exchange { kind, dst, src } => self.exchange(index, kind, dst, src, needed),
            Op::ConditionalMove {
                dst,
                src,
                condition,
            } => {
                let value = self.load(src, index, T2);
                let value = self.low(value, T2);
                let test = self.condition(condition, index).invert();
                let skip = self.a.label();
                self.a.branch_near(test.0, test.1, test.2, skip);
                self.a.mv(guest(dst.index), value);
                self.a.bind(skip);
            }
            Op::SetCondition { dst, condition } => {
                if let Value::Memory { address, .. } = dst {
                    self.access(address, 8, true, index);
                }
                let test = self.condition(condition, index);
                self.truth(test, T2);
                match dst {
                    Value::Register(dst) => self.write_low(dst, T2, true),
                    _ => self.a.store(8, T2, T1, 0),
                }
            }
            Op::BitTest {
                src,
                index: bit,
                bits,
                kind,
            } => self.bit_test(index, src, bit, bits, kind, needed),
            Op::BitScan { dst, src, reverse } => {
                let value = self.load(src, index, T2);
                let value = self.low(value, T2);
                let target = guest(dst.index);
                self.a.sltiu(T3, value, 1);
                let skip = self.a.label();
                self.a.branch_near(Cond::Eq, value, ZERO, skip);
                if reverse {
                    self.a.unary(Unary::Clz, T0, value);
                    self.a.xori(target, T0, 31);
                } else {
                    self.a.unary(Unary::Ctz, target, value);
                }
                self.a.bind(skip);
                if needed != 0 {
                    self.replace(None, None, Some(T3));
                }
            }
            Op::Carry { value } => {
                match value {
                    Some(value) => self.a.li(T3, value.into()),
                    None => {
                        self.carry(T3);
                        self.a.xori(T3, T3, 1);
                    }
                }
                self.replace(Some(T3), None, None);
            }
            Op::Direction { backward } => {
                self.a.lw(T0, FRAME, field!(eflags));
                if backward {
                    self.a.ori(T0, T0, 1 << 10);
                } else {
                    self.a.andi(T0, T0, !(1 << 10));
                }
                self.a.sw(T0, FRAME, field!(eflags));
            }
            _ => return self.system_instruction(index, op, next),
        }
        false
    }

    fn extend(&mut self, dst: Reg, src: Src, bits: u8, signed: bool) {
        let a = &mut self.a;
        match (src, bits, signed) {
            (Src::High(reg), _, true) => {
                a.slli(dst, reg, 16);
                a.srai(dst, dst, 24);
            }
            (Src::High(reg), _, false) => {
                a.srli(dst, reg, 8);
                a.andi(dst, dst, 255);
            }
            (Src::Reg(reg), 8, true) => a.unary(Unary::SextB, dst, reg),
            (Src::Reg(reg), 8, false) => a.andi(dst, reg, 255),
            (Src::Reg(reg), _, true) => a.unary(Unary::SextH, dst, reg),
            (Src::Reg(reg), _, false) => a.zext_h(dst, reg),
            (Src::Imm(_), ..) => unreachable!(),
        }
    }

    /// CF = OF = the product does not fit its low half. Changes T3 and T4.
    fn multiplied(&mut self, signed: bool, low: Reg, high: Reg) {
        if signed {
            self.a.srai(T3, low, 31);
            self.a.bin(Bin::Xor, T4, high, T3);
            self.a.bin(Bin::Sltu, T4, ZERO, T4);
        } else {
            self.a.bin(Bin::Sltu, T4, ZERO, high);
        }
        self.replace(Some(T4), Some(T4), None);
    }

    /// EDX:EAX / src when EDX is the zero or sign extension of EAX, so the
    /// dividend fits 32 bits. Any other dividend, a zero divisor and the one
    /// overflowing signed quotient leave before the instruction; the
    /// interpreter raises #DE. Flags stay as they are, as in the interpreter.
    fn divide(&mut self, index: usize, src: Value, signed: bool) {
        let divisor = self.load(src, index, T2);
        let divisor = self.low(divisor, T2);
        let miss = self.miss(index);
        let (eax, edx) = (guest(0), guest(2));
        let a = &mut self.a;
        a.branch(Cond::Eq, divisor, ZERO, miss);
        if signed {
            a.srai(T0, eax, 31);
            a.branch(Cond::Ne, edx, T0, miss);
            // INT_MIN / -1 does not fit.
            let fits = a.label();
            a.addi(T0, divisor, 1);
            a.branch_near(Cond::Ne, T0, ZERO, fits);
            a.li(T0, 1 << 31);
            a.branch(Cond::Eq, eax, T0, miss);
            a.bind(fits);
            a.bin(Bin::Div, T0, eax, divisor);
            a.bin(Bin::Rem, T3, eax, divisor);
        } else {
            a.branch(Cond::Ne, edx, ZERO, miss);
            a.bin(Bin::Divu, T0, eax, divisor);
            a.bin(Bin::Remu, T3, eax, divisor);
        }
        // The divisor may be EAX or EDX.
        a.mv(eax, T0);
        a.mv(edx, T3);
    }
}

// ----- Shifts, exchanges and bits -----

impl Lower {
    /// SHL/SHR/SAR of any operand, and rotates of a 32-bit register, by an
    /// immediate or CL. A masked zero count changes neither value nor flags.
    fn shift(&mut self, index: usize, dst: Value, kind: u8, count: Value, needed: u32) {
        let amount = match count {
            Value::Immediate(0) => return,
            Value::Immediate(count) => Some(count as u8),
            _ => None,
        };
        if kind >= 3 {
            let Value::Register(dst) = dst else {
                unreachable!()
            };
            return if dst.bits < 32 {
                self.rotate_narrow(dst, kind, amount, needed)
            } else if kind >= 5 {
                self.rotate_carry(guest(dst.index), kind == 5, needed)
            } else {
                self.rotate(guest(dst.index), kind == 4, amount, needed)
            };
        }
        let bits = match dst {
            Value::Register(dst) => dst.bits,
            Value::Memory { bits, .. } => bits,
            Value::Immediate(_) => unreachable!(),
        };
        let align = 32 - bits;
        if let Value::Memory { address, .. } = dst {
            self.access(address, bits, true, index);
        }
        let flags = needed != 0;
        let skip = self.a.label();
        let by = if flags && amount.is_none() {
            // Both outcomes leave their kind in KIND.
            self.store_kind();
            self.a.andi(T5, guest(1), 31);
            self.a.branch(Cond::Eq, T5, ZERO, skip);
            T5
        } else {
            guest(1)
        };
        // SHL works top-aligned; SHR and SAR on the extended value.
        let old = if flags { LHS } else { T2 };
        let value = match dst {
            Value::Register(dst) if bits == 32 => {
                let target = guest(dst.index);
                if flags {
                    self.a.mv(LHS, target);
                }
                target
            }
            Value::Register(dst) => {
                if kind == 0 {
                    self.top(register(dst), bits, old);
                } else {
                    self.extend(old, register(dst), bits, kind == 2);
                }
                old
            }
            _ => {
                self.a.load(bits, kind == 2, old, T1, 0);
                if kind == 0 {
                    self.a.slli(old, old, align);
                }
                old
            }
        };
        let out = match dst {
            Value::Register(dst) if bits == 32 => guest(dst.index),
            _ if flags && kind == 0 => RESULT,
            _ => T2,
        };
        match (kind, amount) {
            (0, Some(count)) => self.a.slli(out, value, count),
            (1, Some(count)) => self.a.srli(out, value, count),
            (_, Some(count)) => self.a.srai(out, value, count),
            (0, None) => self.a.bin(Bin::Sll, out, value, by),
            (1, None) => self.a.bin(Bin::Srl, out, value, by),
            (_, None) => self.a.bin(Bin::Sra, out, value, by),
        }
        if flags {
            if kind == 0 {
                self.a.mv(RESULT, out);
            } else {
                self.a.slli(RESULT, out, align);
            }
            match amount {
                Some(count) => self.a.li(EXTRA, count.into()),
                None => self.a.mv(EXTRA, T5),
            }
        }
        match dst {
            Value::Register(_) if bits == 32 => {}
            Value::Register(dst) if kind == 0 => self.write_top(dst, out),
            Value::Register(dst) => self.write_low(dst, out, false),
            _ => {
                if kind == 0 {
                    self.a.srli(T2, out, align);
                }
                self.a.store(bits, T2, T1, 0);
            }
        }
        if flags {
            self.set_kind(self::kind(SHL + u32::from(kind), bits));
            if amount.is_none() {
                self.store_kind();
                self.kind = None;
                self.held = None;
            }
        }
        self.a.bind(skip);
    }

    /// ROL/ROR write only CF and OF.
    fn rotate(&mut self, target: Reg, left: bool, amount: Option<u8>, needed: u32) {
        let skip = self.a.label();
        let mut by = guest(1);
        if needed != 0 && amount.is_none() {
            // Status bits describe both outcomes with one kind.
            self.explicit();
            self.a.andi(T5, by, 31);
            self.a.branch(Cond::Eq, T5, ZERO, skip);
            by = T5;
        }
        match amount {
            Some(count) if left => self.a.rori(target, target, (32 - count) & 31),
            Some(count) => self.a.rori(target, target, count),
            None if left => self.a.bin(Bin::Rol, target, target, by),
            None => self.a.bin(Bin::Ror, target, target, by),
        }
        if needed != 0 {
            let a = &mut self.a;
            if left {
                // CF = bit 0, OF = bit 31 ^ CF.
                a.andi(T4, target, 1);
                a.srli(T5, target, 31);
                a.bin(Bin::Xor, T5, T5, T4);
            } else {
                // CF = bit 31, OF = bit 31 ^ bit 30.
                a.srli(T4, target, 31);
                a.slli(T5, target, 1);
                a.bin(Bin::Xor, T5, T5, target);
                a.srli(T5, T5, 31);
            }
            self.replace(Some(T4), Some(T5), None);
        }
        self.a.bind(skip);
    }

    /// Rotates of a byte or word: kinds as in `Op::Shift`, RCL/RCR by one.
    fn rotate_narrow(&mut self, dst: Register, kind: u8, amount: Option<u8>, needed: u32) {
        let top = dst.bits - 1;
        let skip = self.a.label();
        let left = matches!(kind, 4 | 5);
        if kind >= 5 {
            self.carry(T5);
            self.extend(T2, register(dst), dst.bits, false);
            let a = &mut self.a;
            if left {
                a.srli(T4, T2, top);
                a.slli(T2, T2, 1);
                a.bin(Bin::Or, T2, T2, T5);
            } else {
                a.andi(T4, T2, 1);
                a.srli(T2, T2, 1);
                a.slli(T5, T5, top);
                a.bin(Bin::Or, T2, T2, T5);
            }
        } else {
            let mut by = guest(1);
            if needed != 0 && amount.is_none() {
                self.explicit();
                self.a.andi(T5, by, 31);
                self.a.branch(Cond::Eq, T5, ZERO, skip);
                by = T5;
            }
            self.extend(T2, register(dst), dst.bits, false);
            let a = &mut self.a;
            // Copies of the operand make a 32-bit rotate wrap at its width.
            if dst.bits == 8 {
                a.slli(T3, T2, 8);
                a.bin(Bin::Or, T2, T2, T3);
            }
            a.slli(T3, T2, 16);
            a.bin(Bin::Or, T2, T2, T3);
            match amount {
                Some(count) if left => a.rori(T2, T2, (32 - count) & 31),
                Some(count) => a.rori(T2, T2, count),
                None if left => a.bin(Bin::Rol, T2, T2, by),
                None => a.bin(Bin::Ror, T2, T2, by),
            }
            if left {
                a.andi(T4, T2, 1);
            } else {
                a.srli(T4, T2, top);
                a.andi(T4, T4, 1);
            }
        }
        if needed != 0 {
            // OF is the top bit xor CF for a left rotate, else xor the next bit.
            let a = &mut self.a;
            a.srli(T5, T2, if left { top } else { top - 1 });
            if left {
                a.bin(Bin::Xor, T5, T5, T4);
            } else {
                a.srli(T3, T2, top);
                a.bin(Bin::Xor, T5, T5, T3);
            }
            a.andi(T5, T5, 1);
        }
        self.write_low(dst, T2, false);
        if needed != 0 {
            self.replace(Some(T4), Some(T5), None);
        }
        self.a.bind(skip);
    }

    /// RCL/RCR by one write only CF and OF, which follow the interpreter.
    fn rotate_carry(&mut self, target: Reg, left: bool, needed: u32) {
        self.carry(T5);
        let a = &mut self.a;
        if left {
            a.srli(T4, target, 31);
            a.slli(target, target, 1);
            a.bin(Bin::Or, target, target, T5);
            a.srli(T5, target, 31);
            a.bin(Bin::Xor, T5, T5, T4);
        } else {
            a.andi(T4, target, 1);
            a.srli(target, target, 1);
            a.slli(T5, T5, 31);
            a.bin(Bin::Or, target, target, T5);
            a.slli(T5, target, 1);
            a.bin(Bin::Xor, T5, T5, target);
            a.srli(T5, T5, 31);
        }
        if needed != 0 {
            self.replace(Some(T4), Some(T5), None);
        }
    }

    /// SHLD/SHRD of 32-bit registers by an immediate or CL. A masked zero
    /// count changes nothing; OF changes only for a count of one, AF never.
    fn double_shift(
        &mut self,
        dst: Register,
        src: Register,
        right: bool,
        count: Value,
        needed: u32,
    ) {
        let (target, source) = (guest(dst.index), guest(src.index));
        let amount = match count {
            Value::Immediate(0) => return,
            Value::Immediate(count) => Some(count as u8),
            _ => None,
        };
        if needed != 0 {
            self.explicit();
        }
        let skip = self.a.label();
        let a = &mut self.a;
        match amount {
            Some(count) => a.li(T5, count.into()),
            None => {
                a.andi(T5, guest(1), 31);
                a.branch(Cond::Eq, T5, ZERO, skip);
            }
        }
        let (out, fill) = if right {
            (Bin::Srl, Bin::Sll)
        } else {
            (Bin::Sll, Bin::Srl)
        };
        // Shifts use the low five bits, so -count is 32 - count.
        a.bin(Bin::Sub, T3, ZERO, T5);
        a.bin(fill, T0, source, T3);
        a.bin(out, T2, target, T5);
        a.bin(Bin::Or, T2, T2, T0);
        if needed != 0 {
            // The last bit shifted out: 32 - count for SHLD, count - 1 for SHRD.
            if right {
                a.addi(T3, T5, -1);
            }
            a.bin(Bin::Srl, T4, target, T3);
            a.andi(T4, T4, 1);
            let keep_overflow = a.label();
            a.andi(RESULT, RESULT, !((CF | 4 | ZF | SF) as i32));
            a.addi(T3, T5, -1);
            a.branch(Cond::Ne, T3, ZERO, keep_overflow);
            a.andi(RESULT, RESULT, AF as i32);
            a.bin(Bin::Xor, T3, target, T2);
            a.srli(T3, T3, 31);
            a.slli(T3, T3, 11);
            a.bin(Bin::Or, RESULT, RESULT, T3);
            a.bind(keep_overflow);
            a.bin(Bin::Or, RESULT, RESULT, T4);
            a.andi(T0, T2, 255);
            a.unary(Unary::Cpop, T0, T0);
            a.andi(T0, T0, 1);
            a.xori(T0, T0, 1);
            a.slli(T0, T0, 2);
            a.bin(Bin::Or, RESULT, RESULT, T0);
            a.sltiu(T0, T2, 1);
            a.slli(T0, T0, 6);
            a.bin(Bin::Or, RESULT, RESULT, T0);
            a.srli(T0, T2, 31);
            a.slli(T0, T0, 7);
            a.bin(Bin::Or, RESULT, RESULT, T0);
        }
        a.mv(target, T2);
        a.bind(skip);
    }

    fn exchange(&mut self, index: usize, kind: ExchangeOp, dst: Value, src: Register, needed: u32) {
        let source = guest(src.index);
        let eax = guest(0);
        // The old destination: a register, or T2 with its address in T1.
        let (old, memory) = match dst {
            Value::Register(dst) => (guest(dst.index), false),
            Value::Memory { address, .. } => {
                self.access(address, src.bits, true, index);
                self.a.load(src.bits, false, T2, T1, 0);
                (T2, true)
            }
            Value::Immediate(_) => unreachable!(),
        };
        match kind {
            ExchangeOp::Swap => {
                if src.bits == 8 {
                    self.extend(T3, register(src), 8, false);
                    if let Value::Register(dst) = dst {
                        self.extend(T2, register(dst), 8, false);
                        self.write_low(dst, T3, true);
                    } else {
                        self.a.store(8, T3, T1, 0);
                    }
                    self.write_low(src, T2, true);
                } else if let Value::Register(dst) = dst {
                    if old != source {
                        self.a.mv(T2, old);
                        self.write_low(dst, source, false);
                        self.write_low(src, T2, false);
                    }
                } else {
                    self.a.store(src.bits, source, T1, 0);
                    self.write_low(src, T2, true);
                }
            }
            ExchangeOp::Add => {
                self.a.bin(Bin::Add, T3, old, source);
                if needed != 0 {
                    self.a.mv(LHS, old);
                    self.a.mv(RESULT, T3);
                    self.set_kind(self::kind(ADD, 32));
                }
                // The source receives the old value first, so aliases see the sum.
                self.a.mv(source, old);
                if memory {
                    self.a.sw(T3, T1, 0);
                } else {
                    self.a.mv(old, T3);
                }
            }
            ExchangeOp::Compare => {
                if needed != 0 {
                    self.a.mv(LHS, eax);
                    self.a.bin(Bin::Sub, RESULT, eax, old);
                    self.set_kind(self::kind(SUB, 32));
                }
                let (differ, done) = (self.a.label(), self.a.label());
                self.a.branch(Cond::Ne, eax, old, differ);
                if memory {
                    self.a.sw(source, T1, 0);
                } else {
                    self.a.mv(old, source);
                }
                self.a.jump_near(done);
                self.a.bind(differ);
                self.a.mv(eax, old);
                self.a.bind(done);
            }
        }
    }

    fn bit_test(&mut self, index: usize, src: Value, bit: Value, bits: u8, kind: u8, needed: u32) {
        let value = match src {
            Value::Register(reg) => guest(reg.index),
            Value::Memory { address, bits } => {
                let mut offset = self.offset(address, T0);
                // Register indices select a signed word displacement. Wrap
                // at the address width before checking the whole word.
                if let Value::Register(reg) = bit {
                    if bits == 16 {
                        self.a.unary(Unary::SextH, T3, guest(reg.index));
                        self.a.srai(T3, T3, 4);
                        self.a.bin(Bin::Sh1add, T0, T3, offset);
                    } else {
                        self.a.srai(T3, guest(reg.index), 5);
                        self.a.bin(Bin::Sh2add, T0, T3, offset);
                    }
                    if address.bits == 16 {
                        self.a.zext_h(T0, T0);
                    }
                    offset = T0;
                }
                self.access_at(address, offset, bits, kind != 0, index);
                self.a.load(bits, false, T2, T1, 0);
                T2
            }
            Value::Immediate(_) => unreachable!(),
        };
        let a = &mut self.a;
        match bit {
            Value::Immediate(bit) => {
                let bit = (bit & u32::from(bits - 1)) as u8;
                a.srli(T3, value, bit);
                if kind != 0 {
                    a.li(T0, 1 << bit);
                }
            }
            Value::Register(reg) => {
                let mut count = guest(reg.index);
                if bits == 16 {
                    a.andi(T4, count, 15);
                    count = T4;
                }
                a.bin(Bin::Srl, T3, value, count);
                if kind != 0 {
                    a.li(T0, 1);
                    a.bin(Bin::Sll, T0, T0, count);
                }
            }
            Value::Memory { .. } => unreachable!(),
        }
        a.andi(T3, T3, 1);
        match kind {
            1 => a.bin(Bin::Or, value, value, T0),
            2 => a.bin(Bin::Andn, value, value, T0),
            3 => a.bin(Bin::Xor, value, value, T0),
            _ => {}
        }
        if kind != 0 && matches!(src, Value::Memory { .. }) {
            a.store(bits, value, T1, 0);
        }
        if needed != 0 {
            self.replace(Some(T3), None, None);
        }
    }
}

// ----- Strings, stack and control -----

impl Lower {
    fn system_instruction(&mut self, index: usize, op: Op, next: u32) -> bool {
        let pointer_bits = if self.code16() { 16 } else { 32 };
        let string = |base, segment| Address {
            bits: pointer_bits,
            base: Some(base),
            index: None,
            scale: 0,
            displacement: 0,
            segment,
        };
        match op {
            Op::Movs { bits, segment, .. } => {
                // Both guards pass before the store.
                self.access(string(6, segment), bits, false, index);
                self.a.load(bits, false, T5, T1, 0);
                self.access(string(7, SegmentReg::Es), bits, true, index);
                self.a.store(bits, T5, T1, 0);
                self.step(bits, &[6, 7]);
            }
            Op::String {
                kind: StringOp::Store,
                bits,
                ..
            } => {
                self.access(string(7, SegmentReg::Es), bits, true, index);
                self.a.store(bits, guest(0), T1, 0);
                self.step(bits, &[7]);
            }
            Op::String { bits, segment, .. } => {
                self.access(string(6, segment), bits, false, index);
                self.a.load(bits, false, T2, T1, 0);
                let accumulator = Register {
                    index: 0,
                    shift: 0,
                    bits,
                };
                self.write_low(accumulator, T2, true);
                self.step(bits, &[6]);
            }
            Op::ReadSegment { dst, segment } => {
                if let Value::Memory { address, .. } = dst {
                    self.access(address, 16, true, index);
                }
                self.a.lw(T2, FRAME, field!(selectors) + 4 * segment as i32);
                match dst {
                    Value::Register(dst) => self.write_low(dst, T2, true),
                    _ => self.a.store(16, T2, T1, 0),
                }
            }
            Op::LoadSegment { segment, src } => {
                let selector = self.load(src, index, T5);
                let selector = self.low(selector, T5);
                self.a.zext_h(T5, selector);
                self.load_segment(segment, index);
            }
            Op::PopSegment { segment, bits } => {
                self.stack_top(ESP, 2, index);
                self.a.load(16, false, T5, T1, 0);
                self.load_segment(segment, index);
                self.move_stack(ESP, i32::from(bits / 8));
            }
            #[cfg(rv32_jit)]
            Op::Xlat { address } => {
                // [BX + AL]
                self.a.andi(T4, guest(0), 255);
                self.a.bin(Bin::Add, T0, guest(3), T4);
                if address.bits == 16 {
                    self.a.zext_h(T0, T0);
                }
                let miss = self.miss(index);
                let linear = self.checked(address.segment, T0, address.bits, 1, false, miss);
                self.guard(linear, 1, false, miss);
                self.a.load(8, false, T2, T1, 0);
                self.write_low(Register { bits: 8, ..word(0) }, T2, true);
            }
            Op::PushSegment { segment, bits } => {
                // Only the selector word of a 32-bit slot is accessed.
                let slot = i32::from(bits / 8);
                self.push_slot(slot, 2, index);
                self.a.lw(T2, FRAME, field!(selectors) + 4 * segment as i32);
                self.a.store(16, T2, T1, 0);
                self.pushed(slot);
            }
            Op::PushFlags { .. } => {
                self.explicit();
                self.a.lw(T5, FRAME, field!(eflags));
                self.a.bin(Bin::Or, T5, T5, RESULT);
                self.a.lui(T0, 0x30); // RF and VM read as zero.
                self.a.bin(Bin::Andn, T5, T5, T0);
                self.push(T5, 32, index);
            }
            Op::PopFlags { .. } => self.pop_flags(index),
            Op::ClearInterrupt => {
                self.interrupt_flag_allowed(index);
                self.a.lw(T0, FRAME, field!(eflags));
                self.a.andi(T0, T0, !(1 << 9));
                self.a.sw(T0, FRAME, field!(eflags));
            }
            Op::SetInterrupt => {
                self.interrupt_flag_allowed(index);
                self.store_kind();
                let shadow = self.control_exit(index, EXIT_SHADOW);
                let attention = self.control_exit(index, EXIT_ATTENTION);
                let a = &mut self.a;
                a.lw(T0, FRAME, field!(eflags));
                a.ori(T2, T0, 1 << 9);
                a.sw(T2, FRAME, field!(eflags));
                a.andi(T0, T0, 1 << 9);
                a.lw(T2, FRAME, field!(quiet));
                let (was_set, done) = (a.label(), a.label());
                a.branch_near(Cond::Ne, T0, ZERO, was_set);
                // The next instruction must run before this batch can yield.
                a.branch(Cond::Eq, T2, ZERO, shadow);
                a.branch(Cond::Eq, BUDGET, ZERO, shadow);
                a.jump_near(done);
                a.bind(was_set);
                a.branch(Cond::Eq, T2, ZERO, attention);
                a.bind(done);
                self.exit_to(next);
                return true;
            }
            Op::Push { src, bits } => {
                let value = self.load(src, index, T5);
                let value = self.low(value, T5);
                self.push(value, bits, index);
            }
            Op::Pop { dst } => {
                let bytes = i32::from(dst.bits / 8);
                self.stack_top(ESP, bytes, index);
                self.a.load(dst.bits, false, T5, T1, 0);
                self.move_stack(ESP, bytes);
                self.write_low(dst, T5, true);
            }
            Op::Leave { bits } => {
                let bytes = i32::from(bits / 8);
                self.stack_top(EBP, bytes, index);
                self.a.load(bits, false, T5, T1, 0);
                self.move_stack(EBP, bytes);
                self.write_low(Register { bits, ..word(5) }, T5, true);
            }
            Op::PushAll { .. } => {
                self.push_slot(32, 32, index);
                for (slot, register) in [7, 6, 5, 4, 3, 2, 1, 0].into_iter().enumerate() {
                    self.a.sw(guest(register), T1, 4 * slot as i32);
                }
                // Slot 3 above contains ESP before the instruction.
                self.pushed(32);
            }
            Op::PopAll { .. } => {
                self.stack(ESP, 32, false, index);
                for (slot, register) in [7, 6, 5, 4, 3, 2, 1, 0].into_iter().enumerate() {
                    if register != 4 {
                        self.a.lw(guest(register), T1, 4 * slot as i32);
                    }
                }
                self.a.addi(ESP, ESP, 32);
            }
            Op::Call { target, bits } => {
                // The target is read before the push.
                let target = self.load(target, index, T5);
                if let Src::Reg(reg) = target {
                    if bits == 16 {
                        self.a.zext_h(T5, reg);
                    } else {
                        self.a.mv(T5, reg);
                    }
                    self.near(T5, index);
                }
                self.a.li(T4, next);
                self.push(T4, bits, index);
                if let Src::Imm(target) = target {
                    self.exit_to(target);
                } else {
                    self.a.mv(T0, T5);
                    self.exit();
                }
                return true;
            }
            Op::Return { bits, pop } => {
                let bytes = i32::from(bits / 8);
                self.stack_top(ESP, bytes, index);
                self.a.load(bits, false, T5, T1, 0);
                self.near(T5, index);
                self.move_stack(ESP, bytes + i32::from(pop));
                self.a.mv(T0, T5);
                self.exit();
                return true;
            }
            Op::IndirectJump { src } => {
                let target = self.load(src, index, T0);
                let target = self.low(target, T0);
                let word = matches!(
                    src,
                    Value::Register(Register { bits: 16, .. }) | Value::Memory { bits: 16, .. }
                );
                if word {
                    self.a.zext_h(T0, target);
                } else {
                    self.a.mv(T0, target);
                }
                self.near(T0, index);
                self.exit();
                return true;
            }
            Op::Loop {
                target,
                zero,
                counter_bits,
            } => {
                let ecx = guest(1);
                let wanted = zero.map(|set| {
                    let test = self.condition(4, index);
                    if set { test } else { test.invert() }
                });
                self.store_kind();
                let count = if counter_bits == 16 {
                    self.a.addi(T2, ecx, -1);
                    self.a.zext_h(T2, T2);
                    self.write_low(word(1), T2, true);
                    T2
                } else {
                    self.a.addi(ecx, ecx, -1);
                    ecx
                };
                let (taken, done) = (self.a.label(), self.a.label());
                match wanted {
                    None => self.a.branch(Cond::Ne, count, ZERO, taken),
                    Some(test) => {
                        self.a.branch(Cond::Eq, count, ZERO, done);
                        self.branch(test, taken);
                    }
                }
                self.a.bind(done);
                self.exit_to(next);
                self.a.bind(taken);
                self.exit_to(target);
                return true;
            }
            Op::Branch {
                condition: None,
                target,
            } => {
                self.exit_to(target);
                return true;
            }
            Op::Branch {
                condition: Some(condition),
                target,
            } => {
                let test = match condition {
                    BranchCondition::Flags(cc) => self.condition(cc, index),
                    BranchCondition::EcxZero { bits: 16 } => {
                        self.a.zext_h(T0, guest(1));
                        Test(Cond::Eq, T0, ZERO)
                    }
                    BranchCondition::EcxZero { .. } => Test(Cond::Eq, guest(1), ZERO),
                };
                self.store_kind();
                if target == self.first {
                    self.branch(test, self.entry);
                    self.exit_to(next);
                    return true;
                }
                let taken = self.a.label();
                self.branch(test, taken);
                self.exit_to(next);
                self.a.bind(taken);
                self.exit_to(target);
                return true;
            }
            _ => unreachable!("unsupported instruction reached lowering"),
        }
        false
    }

    /// Advance string pointers by the operand size; DF selects the direction.
    fn step(&mut self, bits: u8, pointers: &[u8]) {
        let a = &mut self.a;
        a.lw(T0, FRAME, field!(eflags));
        a.srli(T0, T0, 9);
        a.andi(T0, T0, 2);
        a.li(T2, 1);
        a.bin(Bin::Sub, T2, T2, T0);
        a.slli(T2, T2, (bits / 8).trailing_zeros() as u8);
        for &pointer in pointers {
            if self.code16() {
                self.a.bin(Bin::Add, T3, guest(pointer), T2);
                self.a.zext_h(T3, T3);
                self.write_low(word(pointer), T3, true);
            } else {
                self.a.bin(Bin::Add, guest(pointer), guest(pointer), T2);
            }
        }
    }

    /// CLI and STI fault or act on VIF without this permission.
    fn interrupt_flag_allowed(&mut self, index: usize) {
        let miss = self.miss(index);
        self.a.lw(T0, FRAME, field!(popf_mask));
        self.a.andi(T0, T0, 1 << 9);
        self.a.branch(Cond::Eq, T0, ZERO, miss);
    }

    fn pop_flags(&mut self, index: usize) {
        self.stack(ESP, 4, false, index);
        let miss = self.miss(index);
        let a = &mut self.a;
        a.lw(T5, T1, 0);
        a.lw(T4, FRAME, field!(popf_mask));
        a.branch(Cond::Eq, T4, ZERO, miss);
        a.andi(T0, T5, 1 << 8);
        a.branch(Cond::Ne, T0, ZERO, miss); // TF remains an interpreter boundary.
        // The mask always includes the status bits, so their old values do
        // not matter.
        a.lw(T2, FRAME, field!(eflags));
        a.bin(Bin::Xor, T3, T2, T5);
        a.bin(Bin::And, T3, T3, T4);
        a.bin(Bin::Xor, T3, T3, T2);
        a.lui(T0, 0x10); // RF
        a.bin(Bin::Andn, T3, T3, T0);
        a.li(T0, STATUS);
        a.bin(Bin::And, RESULT, T3, T0);
        a.bin(Bin::Andn, T3, T3, T0);
        a.sw(T3, FRAME, field!(eflags));
        a.bin(Bin::Andn, T4, T3, T2);
        a.andi(T4, T4, 1 << 9); // IF became set.
        a.addi(ESP, ESP, 4);
        self.set_kind(EXPLICIT);
        self.store_kind();
        let attention = self.control_exit(index, EXIT_ATTENTION);
        let done = self.a.label();
        self.a.branch(Cond::Eq, T4, ZERO, done);
        self.a.lw(T0, FRAME, field!(quiet));
        self.a.branch(Cond::Eq, T0, ZERO, attention);
        self.a.bind(done);
    }
}
