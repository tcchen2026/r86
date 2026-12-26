//! Basic blocks for the resident bank-1 ABI: x8..x15 = EAX..EDI, x16 = exit EIP,
//! x17 = +1/-1 from DF, x18 = control flags, x19 = quiet POPFD mask.
//! x1..x7 are scratch, dead at guest boundaries. x20..x23 hold constants.
//! x24..x29 hold zero-extended selectors in segment encoding order.
//! No Cpu layout or frame pointer enters generated code. XTICK reserves a whole
//! block; runtime uses the per-instruction native offsets to refund an unfinished
//! suffix on a service/fallback. Unsupported instructions execute in the shared
//! interpreter. The caller supplies an approved, single-page CS32 fetch window.
use crate::x86::cpu::SegmentReg;
use crate::x86::jit::decode::{
    self, Address, Alu, BranchCondition, ExchangeOp, Op, Register, StringOp, Value,
};
use alloc::vec::Vec;

pub const MISS: u32 = 1;
pub const SERVICE: u32 = 2;
pub const INTERPRET: u32 = 3;
pub const INVLPG: u32 = 4; // Six reasons, one per segment.
pub const RDTSC: u32 = 10;
pub const RETRY: u32 = 11; // A runtime guard declined the current instruction.
pub const IN: u32 = 12;
pub const OUT: u32 = 13;
// Six MOVS source segments, then STOS. Each has byte, word and dword forms.
pub const REP: u32 = 14;
pub const REP_LAST: u32 = REP + 7 * 3 - 1;
pub const SEGMENT: u32 = REP_LAST + 1;
pub const SEGMENT_LAST: u32 = SEGMENT + 5;
pub const TICK: u32 = 0xfff;
pub const PC: u32 = 16;
/// An unexecuted source-EIP word precedes XTICK for constant-time expiry.
pub const ENTRY_OFFSET: u32 = 4;
const A: u32 = 1;
const L: u32 = 2;
const R: u32 = 3;
const V: u32 = 4;
const T: u32 = 5;
const TARGET: u32 = 6;
const RETURN: u32 = 7;
const EAX: u32 = 8;
const ECX: u32 = 9;
const EDX: u32 = 10;
const EBX: u32 = 11;
const ESP: u32 = 12;
const EBP: u32 = 13;
const ESI: u32 = 14;
const EDI: u32 = 15;
const STEP: u32 = 17;
const CONTROL: u32 = 18;
const POP_MASK: u32 = 19;
/// Common narrow increments, sign bits and masks. The firmware restores
/// this small literal bank once after reset, including a RAM window resume.
pub const LITERALS: [u32; 4] = [1, 0x7fff, 0x8000, 0x00ff_ffff];
pub const SELECTOR: u32 = 24;
const IF: u32 = 1 << 9;
const DF: u32 = 1 << 10;
const RF: u32 = 1 << 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Site {
    pub offset: u32,
    pub eip: u32,
    pub index: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Branch,
    Unsupported(u8),
    Window,
    Limit,
}
#[derive(Clone, Copy, Debug)]
pub struct Link {
    pub start: u32,
    pub eip: u32,
}
pub struct Block {
    pub words: Vec<u32>,
    pub instructions: u32,
    pub source_bytes: usize,
    pub sites: Vec<Site>,
    pub links: Vec<Link>,
    pub end: End,
    /// All guest work is one transfer through the stack or a pointer.
    pub entry_stub: bool,
}
impl Block {
    /// Resolve a native memory service to the x86 instruction it interrupted.
    pub fn site(&self, offset: u32) -> Site {
        let at = self.sites.partition_point(|site| site.offset <= offset);
        self.sites[at - 1]
    }
}

pub fn opcode(bytes: &[u8]) -> u8 {
    opcode_bytes(bytes).first().copied().unwrap_or(0)
}
pub fn opcode_bytes(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| {
            !matches!(
                b,
                0x26 | 0x2e | 0x36 | 0x3e | 0x64 | 0x65 | 0x66 | 0x67 | 0xf0 | 0xf2 | 0xf3
            )
        })
        .unwrap_or(bytes.len());
    &bytes[start..]
}
fn guest(r: Register) -> u32 {
    u32::from(r.index) + 8
}
fn small(value: u32) -> bool {
    (-2048..=2047).contains(&(value as i32))
}

struct Asm {
    words: Vec<u32>,
    links: Vec<Link>,
    source: u32,
    source_page: u32,
}
impl Asm {
    fn i(&mut self, op: u32, rd: u32, rs1: u32, f: u32, imm: u32) {
        self.words
            .push(op | rd << 7 | f << 12 | rs1 << 15 | (imm & 4095) << 20);
    }
    fn r(&mut self, op: u32, f: u32, k: u32, rd: u32, rs1: u32, rs2: u32) {
        self.words
            .push(op | rd << 7 | f << 12 | rs1 << 15 | rs2 << 20 | k << 25);
    }
    fn s(&mut self, op: u32, f: u32, rs1: u32, rs2: u32, imm: u32) {
        self.words.push(
            op | (imm & 31) << 7 | f << 12 | rs1 << 15 | rs2 << 20 | ((imm >> 5) & 127) << 25,
        );
    }
    fn copy(&mut self, dst: u32, src: u32) {
        if dst != src {
            self.i(0x13, dst, src, 0, 0);
        }
    }
    fn literal(&mut self, dst: u32, value: u32) {
        let low = ((value as i32) << 20 >> 20) as u32;
        let high = value.wrapping_sub(low);
        if high != 0 {
            self.words.push(high | dst << 7 | 0x37);
        }
        if low != 0 || high == 0 {
            self.i(0x13, dst, if high == 0 { 0 } else { dst }, 0, low);
        }
    }
    fn add(&mut self, dst: u32, lhs: u32, rhs: u32) {
        self.r(0x33, 0, 0, dst, lhs, rhs);
    }
    fn indexed(&mut self, dst: u32, base: u32, index: u32, scale: u8) {
        if scale == 0 {
            self.add(dst, base, index);
        } else {
            self.r(0x33, u32::from(scale) * 2, 0x10, dst, index, base);
        }
    }
    fn add_imm(&mut self, dst: u32, lhs: u32, imm: u32) {
        if small(imm) {
            self.i(0x13, dst, lhs, 0, imm);
        } else {
            self.literal(T, imm);
            self.add(dst, lhs, T);
        }
    }
    fn lane(bits: u8, high: bool) -> u32 {
        match bits {
            32 => 0,
            16 => 1,
            8 => 2 + u32::from(high),
            _ => unreachable!(),
        }
    }
    fn shift(&mut self, dst: Value, kind: u8, count: Value) {
        let op = [0, 1, 2, 4, 3, 5, 6][kind as usize]; // XSH exchanges ROR and ROL.
        let (immediate, n) = match count {
            Value::Immediate(n) => (true, n & 31),
            Value::Register(reg) => (false, guest(reg)),
            _ => unreachable!(),
        };
        let control = |bits, high| Self::lane(bits, high) * 2 + u32::from(immediate);
        match dst {
            Value::Register(reg) => {
                let mode = control(reg.bits, reg.shift != 0);
                self.r(0x3b, op, mode, guest(reg), guest(reg), n);
            }
            Value::Memory { address, bits } => {
                // A zero count still reads. Whole byte/word turns change
                // CF and OF without a store. Guard dynamic counts before
                // the RMW probe so the interpreter can do a read alone.
                let mask = if op >= 3 { u32::from(bits) - 1 } else { 31 };
                if !immediate {
                    self.i(0x13, T, n, 7, mask);
                    self.guard(1, T, 0);
                }
                let write = !immediate || n & mask != 0;
                self.load(address, bits, false, write, L);
                if !immediate || n != 0 {
                    self.r(0x3b, op, control(bits, false), V, L, n);
                }
                if write {
                    self.store(address, bits, V);
                }
            }
            _ => unreachable!(),
        }
    }
    fn double_shift(&mut self, dst: Register, src: Register, right: bool, count: Value) {
        // A zero XSHD count field names CL. A zero immediate consumes
        // only its share of the block budget.
        let n = match count {
            Value::Immediate(0) => return,
            Value::Immediate(n) => n,
            Value::Register(_) => 0,
            _ => unreachable!(),
        };
        let mode = n << 2 | u32::from(right) << 1;
        self.r(0x3b, 7, mode, guest(dst), guest(dst), guest(src));
    }
    fn write(&mut self, dst: Register, src: u32, high: bool) {
        if dst.bits == 32 {
            self.copy(guest(dst), src);
        } else {
            self.r(
                0x0b,
                Self::lane(dst.bits, dst.shift != 0),
                0x40 | (u32::from(high) << 4),
                guest(dst),
                guest(dst),
                src,
            );
        }
    }
    fn raw(&mut self, value: Value, temp: u32) -> (u32, bool) {
        match value {
            Value::Register(r) => (guest(r), r.shift != 0),
            Value::Immediate(n) => {
                self.literal(temp, n);
                (temp, false)
            }
            Value::Memory { address, bits } => {
                self.load(address, bits, false, false, temp);
                (temp, false)
            }
        }
    }
    fn value(&mut self, value: Value, dst: u32) {
        let (src, high) = self.raw(value, dst);
        self.copy(dst, src);
        if let Value::Register(r) = value {
            if high {
                self.i(0x13, dst, dst, 5, 8);
            }
            if r.bits != 32 {
                let shift = 32 - u32::from(r.bits);
                self.i(0x13, dst, dst, 1, shift);
                self.i(0x13, dst, dst, 5, shift);
            }
        }
    }
    fn address(&mut self, address: Address, out: u32) -> (u32, u32) {
        let mut base = address.base.map_or(0, |r| u32::from(r) + EAX);
        if let Some(index) = address.index {
            self.indexed(out, base, u32::from(index) + EAX, address.scale);
            base = out;
        }
        let disp = address.displacement;
        if address.bits == 16 {
            // Wrap the complete offset before any segment checks or base add.
            self.add_imm(out, base, disp);
            self.extend(out, 16, false);
            return (out, 0);
        }
        if small(disp) {
            return (base, disp);
        }
        // Keep the signed low twelve bits in XLDD / XSWD.
        let low = ((disp as i32) << 20 >> 20) as u32;
        self.literal(T, disp.wrapping_sub(low));
        if base == 0 {
            return (T, low);
        }
        self.add(out, base, T);
        (out, low)
    }
    fn offset(&mut self, address: Address, out: u32) -> u32 {
        let (base, imm) = self.address(address, out);
        if imm == 0 {
            base
        } else {
            self.add_imm(out, base, imm);
            out
        }
    }
    /// GLD encodes the source address and the old destination container.
    /// Wider displacements and unusual segments keep the ordinary sequence.
    fn load_operand(
        &mut self,
        address: Address,
        reg: u32,
        lane: u32,
        kind: u32,
        discard: bool,
    ) -> bool {
        if address.bits != 32 || !matches!(address.segment, SegmentReg::Ds | SegmentReg::Ss) {
            return false;
        }
        let disp = address.displacement;
        let fields = if let Some(index) = address.index {
            if !(-512..512).contains(&(disp as i32)) {
                return false;
            }
            disp << 22 | u32::from(address.scale) << 20 | 1 << 18 | u32::from(index) << 12
        } else {
            if !(-16384..16384).contains(&(disp as i32)) {
                return false;
            }
            (disp >> 3) << 20 | (disp & 7) << 12
        };
        let base = address.base.map_or(0, |n| 1 << 19 | u32::from(n) << 15);
        self.words.push(
            fields
                | base
                | lane << 10
                | (reg - EAX) << 7
                | u32::from(address.segment == SegmentReg::Ss) << 6
                | u32::from(discard) << 5
                | kind << 2
                | 1,
        );
        true
    }

    fn load(&mut self, address: Address, bits: u8, signed: bool, write: bool, dst: u32) {
        let width = match bits {
            8 => 0,
            16 => 1,
            32 => 2,
            _ => unreachable!(),
        };
        if matches!(address.segment, SegmentReg::Ds | SegmentReg::Ss) {
            let (base, imm) = self.address(address, A);
            let f = if write {
                [6, 7, 3][width as usize]
            } else if width == 2 || signed {
                width
            } else {
                width + 4
            };
            self.i(
                if address.segment == SegmentReg::Ss {
                    0x47
                } else {
                    0x07
                },
                dst,
                base,
                f,
                imm,
            );
        } else {
            let base = self.offset(address, A);
            self.r(
                0x5b,
                width,
                address.segment as u32 | (u32::from(write) << 3),
                dst,
                base,
                0,
            );
            if signed && bits != 32 {
                self.extend(dst, bits, true);
            }
        }
    }
    fn store(&mut self, address: Address, bits: u8, src: u32) {
        let width = match bits {
            8 => 0,
            16 => 1,
            32 => 2,
            _ => unreachable!(),
        };
        if matches!(address.segment, SegmentReg::Ds | SegmentReg::Ss) {
            let (base, imm) = self.address(address, A);
            self.s(
                if address.segment == SegmentReg::Ss {
                    0x77
                } else {
                    0x27
                },
                width,
                base,
                src,
                imm,
            );
        } else {
            let base = self.offset(address, A);
            self.r(0x5b, width + 4, address.segment as u32, 0, base, src);
        }
    }
    fn extend(&mut self, reg: u32, bits: u8, signed: bool) {
        let shift = 32 - u32::from(bits);
        self.i(0x13, reg, reg, 1, shift);
        self.i(0x13, reg, reg, 5, shift | if signed { 0x400 } else { 0 });
    }
    fn arithmetic(
        &mut self,
        kind: Alu,
        lhs: u32,
        bits: u8,
        high: bool,
        rhs: Value,
        dst: u32,
        carry: bool,
    ) {
        let op = match kind {
            Alu::Add => 0,
            Alu::Or => 1,
            Alu::Adc => 2,
            Alu::Sbb => 3,
            Alu::And | Alu::Test => 4,
            Alu::Sub | Alu::Cmp => 5,
            Alu::Xor => 6,
        };
        if let Value::Memory { address, .. } = rhs
            && (EAX..=EDI).contains(&lhs)
            && self.load_operand(address, lhs, Self::lane(bits, high), op, dst == 0)
        {
            return;
        }
        if bits == 32 {
            if carry && rhs == Value::Immediate(1) && matches!(kind, Alu::Add | Alu::Sub) {
                self.i(
                    0x1b,
                    dst,
                    lhs,
                    7,
                    if kind == Alu::Add { 1 } else { u32::MAX },
                );
                return;
            }
            if let Value::Immediate(imm) = rhs {
                if small(imm) && !carry {
                    self.i(0x1b, dst, lhs, op, imm);
                    return;
                }
            }
        }
        let (rhs, high_rhs) = match rhs {
            Value::Immediate(0) => (0, false),
            Value::Immediate(value) => {
                if let Some(n) = LITERALS.iter().position(|&v| v == value) {
                    (20 + n as u32, false)
                } else {
                    self.literal(R, value);
                    (R, false)
                }
            }
            other => self.raw(other, R),
        };
        self.r(
            0x0b,
            Self::lane(bits, high),
            op | 8 | (u32::from(high_rhs) << 4) | (u32::from(carry) << 5),
            dst,
            lhs,
            rhs,
        );
    }
    // LOCK already requires a memory operand in decode. This is the only
    // executing CPU and devices never run inside an instruction. Only RAM
    // with both grants can get past the write-intent load.
    fn exchange(&mut self, kind: ExchangeOp, dst: Value, src: Register) {
        let (old, high) = match dst {
            Value::Register(other) => (guest(other), other.shift != 0),
            Value::Memory { address, bits } => {
                self.load(address, bits, false, true, L);
                (L, false)
            }
            _ => unreachable!(),
        };
        let bits = src.bits;
        if kind == ExchangeOp::Compare {
            self.r(
                0x0b,
                Self::lane(bits, false),
                13 | (u32::from(high) << 4),
                0,
                EAX,
                old,
            );
            let acc = Register {
                index: 0,
                shift: 0,
                bits,
            };
            match dst {
                Value::Register(other) => {
                    let equal = self.words.len();
                    self.words.push(0);
                    self.write(acc, old, high);
                    let end = self.words.len();
                    self.words.push(0);
                    self.branch(equal, 4);
                    self.write(other, guest(src), src.shift != 0);
                    self.words[end] = jump((self.words.len() - end) as i64 * 4).unwrap();
                }
                Value::Memory { address, .. } => {
                    // A failed compare writes the original bytes too. Capture
                    // the source and address before changing the accumulator.
                    self.copy(V, old);
                    let different = self.words.len();
                    self.words.push(0);
                    self.i(0x13, V, guest(src), 5, u32::from(src.shift));
                    self.branch(different, 5);
                    self.store(address, bits, V);
                    self.write(acc, old, false);
                }
                _ => unreachable!(),
            }
            return;
        }
        if kind == ExchangeOp::Add {
            self.arithmetic(Alu::Add, old, bits, high, Value::Register(src), V, false);
        } else {
            self.copy(V, guest(src));
        }
        match dst {
            Value::Register(other) => {
                // XADD r,r retains the sum. Preserve the neighbouring lane
                // when the operands are AL and AH in either order.
                self.write(src, old, high);
                self.write(
                    other,
                    V,
                    if kind == ExchangeOp::Add {
                        high
                    } else {
                        src.shift != 0
                    },
                );
            }
            Value::Memory { address, .. } => {
                if kind == ExchangeOp::Swap && src.shift != 0 {
                    self.i(0x13, V, V, 5, 8);
                }
                self.store(address, bits, V);
                self.write(src, old, false);
            }
            _ => unreachable!(),
        }
    }
    fn compare_exchange8(&mut self, address: Address) {
        let base = self.offset(address, A);
        self.copy(A, base);
        self.literal(T, u32::MAX - 7);
        self.guard(7, T, A); // no offset wrap between the two segment checks
        self.add_imm(T, A, 4);
        let seg = address.segment as u32;
        // Probe both halves before changing anything. Adjacent linear pages
        // have distinct translation slots. A miss on the second half can
        // refill it or hand the complete instruction to the interpreter.
        self.r(0x5b, 2, seg | 8, L, A, 0);
        self.r(0x5b, 2, seg | 8, R, T, 0);
        self.r(0x33, 4, 0, V, L, EAX);
        self.r(0x33, 4, 0, TARGET, R, EDX);
        self.r(0x33, 6, 0, V, V, TARGET);
        self.read_flags(TARGET);
        self.i(0x13, TARGET, TARGET, 7, !64);
        let different = self.words.len();
        self.words.push(0);
        self.r(0x5b, 6, seg, 0, A, EBX);
        self.r(0x5b, 6, seg, 0, T, ECX);
        self.i(0x13, TARGET, TARGET, 6, 64);
        let end = self.words.len();
        self.words.push(0);
        self.fix_branch(different, 0x1063 | V << 15);
        self.r(0x5b, 6, seg, 0, A, L);
        self.r(0x5b, 6, seg, 0, T, R);
        self.copy(EAX, L);
        self.copy(EDX, R);
        self.words[end] = jump((self.words.len() - end) as i64 * 4).unwrap();
        self.flags(TARGET);
    }
    fn bit_test(&mut self, src: Value, index: Value, bits: u8, kind: u8) {
        let width = u32::from(bits / 8).trailing_zeros();
        let value = match (src, index) {
            (Value::Register(reg), _) => guest(reg),
            (Value::Memory { address, .. }, Value::Register(reg)) => {
                // A register indexes a signed bit string. Keep the adjusted
                // offset in A through the write and mask only the bit below.
                let base = self.offset(address, A);
                if bits == 16 {
                    self.i(0x13, R, guest(reg), 1, 16);
                    self.i(0x13, R, R, 5, 0x400 | 20);
                } else {
                    self.i(0x13, R, guest(reg), 5, 0x400 | 5);
                }
                self.indexed(A, base, R, width as u8);
                if address.bits == 16 {
                    self.extend(A, 16, false);
                }
                let control = address.segment as u32 | (u32::from(kind != 0) << 3);
                self.r(0x5b, width, control, L, A, 0);
                L
            }
            (Value::Memory { address, .. }, _) => {
                self.load(address, bits, false, kind != 0, L);
                L
            }
            _ => unreachable!(),
        };
        match index {
            Value::Immediate(n) => {
                let bit = n & u32::from(bits - 1);
                self.i(0x13, R, value, 5, bit);
                if kind != 0 {
                    self.literal(V, 1 << bit);
                }
            }
            Value::Register(reg) => {
                let by = if bits == 32 {
                    guest(reg)
                } else {
                    self.i(0x13, T, guest(reg), 7, 15);
                    T
                };
                self.r(0x33, 5, 0, R, value, by);
                if kind != 0 {
                    self.literal(V, 1);
                    self.r(0x33, 1, 0, V, V, by);
                }
            }
            _ => unreachable!(),
        }
        if kind != 0 {
            if kind == 2 {
                self.i(0x13, V, V, 4, !0);
            }
            self.r(0x33, [0, 6, 7, 4][kind as usize], 0, V, value, V);
            match (src, index) {
                (Value::Register(reg), _) => self.write(reg, V, false),
                (Value::Memory { address, .. }, Value::Register(_)) => {
                    self.r(0x5b, width + 4, address.segment as u32, 0, A, V);
                }
                (Value::Memory { address, .. }, _) => self.store(address, bits, V),
                _ => unreachable!(),
            }
        }
        self.read_flags(T);
        self.i(0x13, T, T, 7, !1);
        self.i(0x13, R, R, 7, 1);
        self.r(0x33, 6, 0, T, T, R);
        self.flags(T);
    }
    fn read_flags(&mut self, dst: u32) {
        self.i(0x0b, dst, 0, 5, 0);
    }
    fn flags(&mut self, src: u32) {
        self.i(0x0b, 0, src, 4, 0);
    }
    fn multiply(&mut self, dst: Option<Register>, lhs: Value, rhs: Value, signed: bool) {
        let (left, _) = self.raw(lhs, L);
        let (right, _) = self.raw(rhs, R);
        let result = dst.map_or(EAX, guest);
        self.r(0x33, if signed { 1 } else { 3 }, 1, V, left, right);
        self.r(0x33, 0, 1, result, left, right);
        if dst.is_none() {
            self.copy(EDX, V);
        }
        if signed {
            self.i(0x13, T, result, 5, 0x41f);
            self.r(0x33, 4, 0, V, V, T);
        }
        self.r(0x33, 3, 0, V, 0, V); // high != sign extension of low
        self.read_flags(T);
        self.i(0x13, T, T, 7, 0xd4); // retain PF, AF, ZF and SF
        self.r(0x33, 6, 0, T, T, V);
        self.i(0x13, V, V, 1, 11);
        self.r(0x33, 6, 0, T, T, V);
        self.flags(T);
    }
    fn divide(&mut self, src: Value, signed: bool) {
        let (divisor, _) = self.raw(src, R);
        self.guard(1, divisor, 0); // #DE is delivered by the interpreter
        if signed {
            self.i(0x13, T, EAX, 5, 0x41f);
            self.guard(0, EDX, T);
            // MIN / -1 overflows. Reject the pair before writing either GPR.
            self.literal(T, 1 << 31);
            self.r(0x33, 4, 0, T, EAX, T);
            self.add_imm(L, divisor, 1);
            self.r(0x33, 6, 0, T, T, L);
            self.guard(1, T, 0);
        } else {
            self.guard(0, EDX, 0);
        }
        let unsigned = u32::from(!signed);
        self.r(0x33, 4 | unsigned, 1, V, EAX, divisor);
        self.r(0x33, 6 | unsigned, 1, EDX, EAX, divisor);
        self.copy(EAX, V);
    }
    // Zero count touches neither segment. For any nonempty range the
    // firmware tries one all-or-nothing cached operation. Only a success
    // returns here to update the indices and count.
    fn repeat(&mut self, store: bool, bits: u8, segment: SegmentReg) {
        let skip = self.words.len();
        self.words.push(0);
        let scale = (bits / 8).trailing_zeros() as u8;
        self.copy(PC, ECX);
        self.leave(REP + 3 * if store { 6 } else { segment as u32 } + u32::from(scale));
        if !store {
            self.indexed(ESI, ESI, ECX, scale);
        }
        self.indexed(EDI, EDI, ECX, scale);
        self.copy(ECX, 0);
        self.fix_branch(skip, 0x63 | ECX << 15);
    }
    // A comparison can stop before a page or segment boundary. Read only
    // the required elements, keeping the whole operation in scratch until
    // the last pair succeeds. A service can then restart at the original
    // EIP with the original pointers, count and flags.
    fn repeat_compare(&mut self, scan: bool, bits: u8, segment: SegmentReg, equal: bool) {
        let (src, dst, count, stop) = (TARGET, RETURN, T, A);
        let width = (bits / 8).trailing_zeros();
        let empty = self.words.len();
        self.words.push(0);
        self.copy(count, ECX);
        self.literal(
            stop,
            crate::x86::interp::MAX_STRING_REPEAT_UNITS_PER_STEP.wrapping_neg(),
        );
        self.add(stop, ECX, stop);
        if scan {
            self.copy(L, EAX);
            if bits < 32 {
                self.extend(L, bits, false);
            }
        } else {
            self.copy(src, ESI);
        }
        self.copy(dst, EDI);
        let start = self.words.len();
        if !scan {
            self.r(0x5b, width, segment as u32, L, src, 0);
            self.indexed(src, src, STEP, width as u8);
        }
        self.r(0x5b, width, SegmentReg::Es as u32, R, dst, 0);
        self.indexed(dst, dst, STEP, width as u8);
        self.add_imm(count, count, u32::MAX);
        let done = self.words.len();
        self.words.extend([0; 3]);
        // A longer run must expose the interpreter's chunk boundary.
        self.leave(RETRY);
        self.fix_branch(done, 0x63 | count << 15);
        self.fix_branch(done + 1, 0x63 | u32::from(equal) << 12 | L << 15 | R << 20);
        self.fix_branch_to(done + 2, start, 0x1063 | count << 15 | stop << 20);
        self.r(0x0b, Self::lane(bits, false), 5 | 8, 0, L, R);
        if !scan {
            self.copy(ESI, src);
        }
        self.copy(EDI, dst);
        self.copy(ECX, count);
        self.fix_branch(empty, 0x63 | ECX << 15);
    }
    fn string(&mut self, kind: Option<StringOp>, bits: u8, segment: SegmentReg) {
        let src = Address {
            segment,
            base: Some(6),
            ..Address::stack()
        };
        let dst = Address {
            segment: SegmentReg::Es,
            base: Some(7),
            ..Address::stack()
        };
        // The first load is ordinary RAM. Neither pointer changes until the
        // last access succeeds, including a destination miss after a MOVS load.
        if matches!(kind, None | Some(StringOp::Load | StringOp::Compare)) {
            self.load(src, bits, false, false, L);
        }
        match kind {
            None => self.store(dst, bits, L),
            Some(StringOp::Store) => self.store(dst, bits, EAX),
            Some(StringOp::Load) => self.write(
                Register {
                    index: 0,
                    shift: 0,
                    bits,
                },
                L,
                false,
            ),
            Some(StringOp::Compare | StringOp::Scan) => {
                let lhs = if kind == Some(StringOp::Compare) {
                    L
                } else {
                    EAX
                };
                self.arithmetic(
                    Alu::Cmp,
                    lhs,
                    bits,
                    false,
                    Value::Memory { address: dst, bits },
                    0,
                    false,
                );
            }
        }
        let scale = (bits / 8).trailing_zeros() as u8;
        if matches!(kind, None | Some(StringOp::Load | StringOp::Compare)) {
            self.indexed(ESI, ESI, STEP, scale);
        }
        if kind != Some(StringOp::Load) {
            self.indexed(EDI, EDI, STEP, scale);
        }
    }
    /// Failure returns before changing guest state. The site's suffix
    /// includes this instruction, even for a guard in the middle of a block.
    fn guard(&mut self, condition: u32, left: u32, right: u32) {
        let at = self.words.len();
        self.words.push(0);
        self.leave(RETRY);
        self.fix_branch(at, 0x63 | condition << 12 | left << 15 | right << 20);
    }
    fn near_target(&mut self, target: u32, cs_limit: u32) {
        if cs_limit != u32::MAX {
            self.literal(T, cs_limit);
            self.guard(7, T, target); // BGEU before changing ESP or the return stack
        }
    }
    fn push_all(&mut self, bits: u8) {
        let size = u32::from(bits / 8);
        let slot = |i: u32| Address {
            displacement: (size * (i + 1)).wrapping_neg(),
            ..Address::stack()
        };
        // Require a write proof for every slot before changing the stack.
        // They occupy at most two adjacent pages, with distinct TLB rows.
        // An unaligned slot can itself straddle the page boundary.
        for i in 0..8 {
            self.load(slot(i), bits, false, true, 0);
        }
        for i in 0..8 {
            self.store(slot(i), bits, EAX + i);
        }
        self.add_imm(ESP, ESP, (8 * size).wrapping_neg());
    }
    fn pop_all(&mut self, bits: u8) {
        // Read the skipped SP slot too, as in the shared interpreter.
        // The seven other values stay in scratch until the last load.
        let size = u32::from(bits / 8);
        let temps = [1, 2, 3, 0, 4, 5, 6, 7];
        for (i, dst) in temps.into_iter().enumerate() {
            let slot = Address {
                displacement: size * i as u32,
                ..Address::stack()
            };
            self.load(slot, bits, false, false, dst);
        }
        for (i, src) in temps.into_iter().enumerate() {
            if src != 0 {
                self.write(
                    Register {
                        index: 7 - i as u8,
                        shift: 0,
                        bits,
                    },
                    src,
                    false,
                );
            }
        }
        self.add_imm(ESP, ESP, 8 * size);
    }
    fn push_flags(&mut self, bits: u8) {
        self.i(0x0b, V, CONTROL, 5, 0);
        if bits == 32 {
            self.literal(T, !RF); // VM is clear on entry.
            self.r(0x33, 7, 0, V, V, T);
        }
        let size = u32::from(bits / 8);
        self.s(0x77, 4 + size.trailing_zeros(), ESP, V, size.wrapping_neg());
    }
    fn pop_flags(&mut self) {
        self.guard(1, POP_MASK, 0);
        self.load(Address::stack(), 32, false, false, V);
        self.r(0x33, 4, 0, R, V, CONTROL);
        // TF and alignment-check changes need an interpreter boundary.
        self.literal(T, (1 << 8) | (1 << 18));
        self.r(0x33, 7, 0, T, R, T);
        self.guard(0, T, 0);
        self.r(0x33, 7, 0, R, R, POP_MASK);
        self.r(0x33, 4, 0, CONTROL, R, CONTROL);
        self.literal(T, !RF);
        self.r(0x33, 7, 0, CONTROL, CONTROL, T);
        self.flags(CONTROL);
        self.i(0x13, STEP, CONTROL, 1, 21);
        self.i(0x13, STEP, STEP, 5, 0x41f);
        self.i(0x13, STEP, STEP, 6, 1);
        self.add_imm(ESP, ESP, 4);
    }
    fn leave(&mut self, reason: u32) {
        self.i(0x7b, 0, 0, 5, reason);
        if reason == MISS {
            // XINFO reports this unexecuted word. High bits qualify the source
            // linear page; low bits are zero for an indirect/unpatchable exit.
            self.words.push(self.source_page);
        }
    }
    fn exit(&mut self, target: u32, reason: u32) {
        let start = self.words.len();
        if reason == MISS && target == self.source {
            self.words
                .push(jump(i64::from(ENTRY_OFFSET) - start as i64 * 4).unwrap());
            return;
        }
        self.literal(PC, target);
        if reason == MISS {
            self.links.push(Link {
                start: start as u32 * 4,
                eip: target,
            });
            self.i(0x6b, 0, PC, 0, 0);
        }
        self.leave(reason);
        if reason == MISS {
            // Direct patch address = saved PC minus this short byte distance.
            let distance = (self.words.len() - 1 - start) as u32 * 4;
            assert!(distance < 4096);
            *self.words.last_mut().unwrap() |= distance;
        }
    }
    fn branch(&mut self, at: usize, condition: u8) {
        self.fix_branch(at, 0x307b | u32::from(condition) << 15);
    }
    fn fix_branch(&mut self, at: usize, word: u32) {
        self.fix_branch_to(at, self.words.len(), word);
    }
    fn fix_branch_to(&mut self, at: usize, target: usize, word: u32) {
        let offset = (target as i32 - at as i32) * 4;
        assert!((-4096..4096).contains(&offset));
        let off = offset as u32;
        self.words[at] = word
            | ((off >> 12) & 1) << 31
            | ((off >> 11) & 1) << 7
            | ((off >> 5) & 63) << 25
            | ((off >> 1) & 15) << 8;
    }
}

fn supported(op: Op) -> bool {
    match op {
        Op::Nop
        | Op::ClearInterrupt
        | Op::SetInterrupt
        | Op::PushFlags { .. }
        | Op::PushAll { .. }
        | Op::PopAll { .. }
        | Op::ReadSegment { .. }
        | Op::PushSegment { .. }
        | Op::LoadSegment { .. }
        | Op::PopSegment { .. }
        | Op::PopFlags { bits: 32 }
        | Op::Mov { .. }
        | Op::Store { .. }
        | Op::Alu { .. }
        | Op::Compare { .. }
        | Op::IncDec { .. }
        | Op::MemoryAlu { .. }
        | Op::Lea { .. }
        | Op::Extend { .. }
        | Op::Leave { bits: 32 }
        | Op::SignExtendPair { .. }
        | Op::Carry { .. }
        | Op::Direction { .. }
        | Op::Movs { .. }
        | Op::String {
            kind: StringOp::Store | StringOp::Compare | StringOp::Scan,
            ..
        }
        | Op::String { repeat: None, .. }
        | Op::ConditionalMove { .. }
        | Op::Exchange { .. }
        | Op::CompareExchange8 { .. }
        | Op::BitTest { .. }
        | Op::Loop {
            counter_bits: 32, ..
        }
        | Op::Multiply { bits: 32, .. }
        | Op::Divide { bits: 32, .. }
        | Op::Imul {
            dst: Register { bits: 32, .. },
            ..
        }
        | Op::Not { .. }
        | Op::Negate { .. }
        | Op::SetCondition { .. } => true,
        Op::Shift { kind: 0..=4, .. }
        | Op::Shift {
            kind: 5 | 6,
            count: Value::Immediate(1),
            ..
        }
        | Op::DoubleShift {
            dst: Register { bits: 32, .. },
            ..
        } => true,
        Op::Push { .. }
        | Op::Pop { .. }
        | Op::PopMemory { .. }
        | Op::Call { bits: 32, .. }
        | Op::Return { bits: 32, .. } => true,
        Op::IndirectJump {
            src: Value::Register(Register { bits: 32, .. }) | Value::Memory { bits: 32, .. },
        } => true,
        Op::Branch {
            condition:
                None | Some(BranchCondition::Flags(_) | BranchCondition::EcxZero { bits: 32 }),
            ..
        } => true,
        _ => false,
    }
}

/// A checked link targets the first body word. Expiry reports its XTICK.
pub fn link(to_tick: i64, count: u32, cc: u32) -> Option<u32> {
    let bytes = to_tick + 4;
    if !(-0x200000..0x200000).contains(&bytes) || bytes & 3 != 0 || !(1..=32).contains(&count) {
        return None;
    }
    let off = bytes as u32;
    Some(
        2 | (off & 0x7c) | (count - 1) << 7 | ((off >> 7) & 7) << 12 | cc << 15 | (off >> 10) << 20,
    )
}

// Replace only XALU.C SUB to x0 with a low right operand. A preceding
// load or literal stays in place, including its original service site.
fn compare_fields(word: u32, cc: u32) -> Option<u32> {
    if !(2..=5).contains(&cc) || word & 0xfe00_4fff != (13 << 25 | 0x0b) {
        return None;
    }
    let lhs = (word >> 15) & 31;
    let rhs = (word >> 20) & 31;
    if !(EAX..=EDI).contains(&lhs) || !matches!(rhs, 0..=3 | 8..=15 | 20..=23) {
        return None;
    }
    Some((word & 0x3000) | (lhs - EAX) << 15 | (cc - 2) << 18 | (rhs & 15) << 20)
}

/// GCMP can branch to a local slow exit for free or reserve a linked body.
fn compare_link(word: u32, bytes: i64, count: u32) -> Option<u32> {
    if !(-32768..32768).contains(&bytes) || bytes & 3 != 0 || count > 31 {
        return None;
    }
    let off = bytes as u32;
    Some((word & 0x00ff_b000) | (off & 0x7c) | count << 7 | (off & 0x80) << 7 | (off >> 8) << 24)
}

/// Patch a qualified edge. A rejected patch leaves the XJT exit intact.
pub fn patch_link(code: &mut [u32], at: usize, to_tick: i64, count: u32) -> bool {
    let old = code[at];
    let patch = if old & 3 == 0 {
        compare_link(old, to_tick + 4, count).or_else(|| {
            // The uncharged branch to the local exit has a short positive
            // displacement. Redirect it one word earlier. Restoring the
            // original branch makes this GLINK unreachable.
            let offset = (old & 0x7c) - 4;
            let link = link(to_tick - i64::from(offset), count, 16)?;
            code[at + offset as usize / 4] = link;
            Some(old - 4)
        })
    } else {
        let cc = if old & 0x707f == 0x307b || old & 3 == 2 {
            (old >> 15) & 31
        } else {
            16
        };
        link(to_tick, count, cc)
    };
    if let Some(word) = patch {
        code[at] = word;
        true
    } else {
        false
    }
}

fn jump(offset: i64) -> Option<u32> {
    if !(-1048576..1048576).contains(&offset) || offset & 3 != 0 {
        return None;
    }
    let n = offset as u32;
    Some(
        0x6f | ((n >> 20) & 1) << 31
            | ((n >> 1) & 1023) << 21
            | ((n >> 11) & 1) << 20
            | ((n >> 12) & 255) << 12,
    )
}

pub fn block(bytes: &[u8], eip: u32, cs_base: u32, cs_limit: u32, limit: usize) -> Option<Block> {
    lower(bytes, eip, cs_base, cs_limit, limit, bytes.len())
}

/// Decode one instruction spanning a page from two approved fetch windows.
/// Only the prefix is watched. Recheck every continuation byte through the
/// live CS fetch view before making any guest change, even after a direct link.
pub fn split_block(
    prefix: &[u8],
    next: &[u8],
    eip: u32,
    cs_base: u32,
    cs_limit: u32,
) -> Option<Block> {
    let second = eip.checked_add(prefix.len() as u32)?;
    if prefix.is_empty() || prefix.len() >= 15 || cs_base.wrapping_add(second) & 4095 != 0 {
        return None;
    }
    let mut bytes = [0; 15];
    bytes[..prefix.len()].copy_from_slice(prefix);
    let n = next.len().min(15 - prefix.len());
    bytes[prefix.len()..prefix.len() + n].copy_from_slice(&next[..n]);
    lower(
        &bytes[..prefix.len() + n],
        eip,
        cs_base,
        cs_limit,
        1,
        prefix.len(),
    )
}

fn lower(
    bytes: &[u8],
    eip: u32,
    cs_base: u32,
    cs_limit: u32,
    limit: usize,
    watched: usize,
) -> Option<Block> {
    let last = cs_limit.checked_sub(eip)?;
    let bytes = &bytes[..bytes.len().min(last.saturating_add(1) as usize)];
    let split = bytes.len() > watched;
    let limit = limit.min(4095);
    let decoded = decode::block_chip(bytes, eip, limit);
    let entry_stub = decoded.instructions.first().is_some_and(|ins| {
        matches!(
            ins.op,
            Op::Call { .. } | Op::Return { .. } | Op::IndirectJump { .. }
        )
    });
    let mut a = Asm {
        words: alloc::vec![eip, 0],
        links: Vec::new(),
        source: eip,
        source_page: cs_base.wrapping_add(eip) & !4095,
    };
    let mut sites = Vec::new();
    let mut instructions = 0;
    let mut end_eip = eip;
    let mut end = End::Window;
    let mut terminal = false;
    let mut return_stub = None;
    let mut previous_cmp = false;
    for instruction in decoded.instructions {
        let outside = match instruction.op {
            Op::Call {
                target: Value::Immediate(target),
                ..
            }
            | Op::Branch { target, .. }
            | Op::Loop { target, .. } => target > cs_limit,
            _ => false,
        };
        if outside || !supported(instruction.op) {
            end = End::Unsupported(opcode(&bytes[instruction.eip.wrapping_sub(eip) as usize..]));
            break;
        }
        if split
            || instruction.op.accesses_memory()
            || matches!(
                instruction.op,
                Op::ClearInterrupt | Op::SetInterrupt | Op::Divide { .. } | Op::LoadSegment { .. }
            )
            || (cs_limit != u32::MAX && matches!(instruction.op, Op::IndirectJump { .. }))
        {
            sites.push(Site {
                offset: a.words.len() as u32 * 4,
                eip: instruction.eip,
                index: instructions,
            });
        }
        if split {
            let len = instruction.next_eip.wrapping_sub(eip) as usize;
            let mut at = watched;
            if len <= at {
                return None;
            }
            while at < len {
                let width = (len - at).min(4).ilog2();
                let n = 1 << width;
                let mut expected = [0; 4];
                expected[..n].copy_from_slice(&bytes[at..at + n]);
                a.literal(L, eip + at as u32);
                a.r(0x5b, width, 0x31, R, L, 0); // XLD.U through CS
                a.literal(T, u32::from_le_bytes(expected));
                a.guard(0, R, T);
                at += n;
            }
        }
        match instruction.op {
            Op::Nop => (),
            Op::Imul { dst, lhs, rhs } => a.multiply(Some(dst), lhs, rhs, true),
            Op::Multiply { src, signed, .. } => {
                let eax = Register {
                    index: 0,
                    bits: 32,
                    shift: 0,
                };
                a.multiply(None, Value::Register(eax), src, signed);
            }
            Op::Divide { src, signed, .. } => a.divide(src, signed),
            Op::Carry { value } => {
                a.read_flags(V);
                match value {
                    Some(true) => a.i(0x13, V, V, 6, 1),
                    Some(false) => a.i(0x13, V, V, 7, !1),
                    None => a.i(0x13, V, V, 4, 1),
                }
                a.flags(V);
            }
            Op::Direction { backward } => {
                a.literal(STEP, if backward { u32::MAX } else { 1 });
                if backward {
                    a.i(0x13, CONTROL, CONTROL, 6, DF);
                } else {
                    a.i(0x13, CONTROL, CONTROL, 7, !DF);
                }
            }
            Op::PushAll { bits } => a.push_all(bits),
            Op::PopAll { bits } => a.pop_all(bits),
            Op::ReadSegment { segment, dst } => {
                let selector = SELECTOR + segment as u32;
                match dst {
                    Value::Register(r) => a.write(r, selector, false),
                    Value::Memory { address, .. } => {
                        a.copy(V, selector);
                        a.store(address, 16, V);
                    }
                    _ => unreachable!(),
                }
            }
            Op::PushSegment { bits, segment } => {
                // A dword slot still writes only its low selector word.
                a.s(
                    0x77,
                    5,
                    ESP,
                    SELECTOR + segment as u32,
                    u32::from(bits / 8).wrapping_neg(),
                );
            }
            Op::LoadSegment { segment, src } => {
                let (selector, _) = a.raw(src, PC);
                a.copy(PC, selector);
                a.leave(SEGMENT + segment as u32);
                a.exit(instruction.next_eip, MISS);
                terminal = true;
            }
            Op::PopSegment { bits, segment } => {
                a.load(Address::stack(), 16, false, false, PC);
                a.leave(SEGMENT + segment as u32);
                a.add_imm(ESP, ESP, u32::from(bits / 8));
                a.exit(instruction.next_eip, MISS);
                terminal = true;
            }
            Op::PushFlags { bits } => a.push_flags(bits),
            Op::PopFlags { .. } => a.pop_flags(),
            Op::ClearInterrupt | Op::SetInterrupt => {
                a.i(0x13, T, POP_MASK, 7, IF);
                a.guard(1, T, 0);
                if matches!(instruction.op, Op::SetInterrupt) {
                    // The decoder ends the block here. Omit a quiet shadow
                    // only if the next instruction fits before the deadline.
                    a.i(0x6b, T, 0, 6, 0);
                    a.guard(1, T, 0);
                    a.i(0x13, CONTROL, CONTROL, 6, IF);
                    a.exit(instruction.next_eip, MISS);
                    terminal = true;
                } else {
                    a.i(0x13, CONTROL, CONTROL, 7, !IF);
                }
            }
            Op::SignExtendPair { bits: 32 } => a.i(0x13, EDX, EAX, 5, 0x41f),
            Op::SignExtendPair { bits } => {
                a.i(0x13, V, EAX, 1, 16);
                a.i(0x13, V, V, 5, 0x41f);
                a.write(
                    Register {
                        index: 2,
                        shift: 0,
                        bits,
                    },
                    V,
                    false,
                );
            }
            Op::Movs {
                repeat: true,
                bits,
                segment,
            }
            | Op::String {
                kind: StringOp::Store,
                repeat: Some(_),
                bits,
                segment,
            } => {
                let store = matches!(instruction.op, Op::String { .. });
                a.repeat(store, bits, segment);
                a.exit(instruction.next_eip, MISS);
                terminal = true;
            }
            Op::Movs {
                repeat: false,
                bits,
                segment,
            } => {
                a.string(None, bits, segment);
                a.exit(instruction.next_eip, MISS);
                terminal = true;
            }
            Op::String {
                kind,
                bits,
                segment,
                repeat: Some(equal),
            } => {
                a.repeat_compare(kind == StringOp::Scan, bits, segment, equal);
                a.exit(instruction.next_eip, MISS);
                terminal = true;
            }
            Op::String {
                kind,
                bits,
                segment,
                repeat: None,
            } => a.string(Some(kind), bits, segment),
            Op::ConditionalMove {
                dst,
                src,
                condition,
            } => {
                // CMOV reads a memory source even when the condition is false.
                let (src, _) = a.raw(src, V);
                let skip = a.words.len();
                a.words.push(0);
                a.write(dst, src, false);
                a.branch(skip, condition ^ 1);
            }
            Op::Exchange { kind, dst, src } => a.exchange(kind, dst, src),
            Op::CompareExchange8 { address } => a.compare_exchange8(address),
            Op::BitTest {
                src,
                index,
                bits,
                kind,
            } => a.bit_test(src, index, bits, kind),
            Op::Mov {
                dst,
                src: Value::Immediate(value),
            } if dst.bits == 32 => {
                a.literal(guest(dst), value);
            }
            Op::Mov {
                dst,
                src: Value::Memory { address, bits },
            } => {
                let lane = Asm::lane(bits, dst.shift != 0);
                // A plain dword already fits XLDD. GLD saves an address
                // word on indexed loads and the merge on partial writes.
                if dst.bits == 32 && address.index.is_none() && small(address.displacement) {
                    a.load(address, bits, false, false, guest(dst));
                } else if !a.load_operand(address, guest(dst), lane, 7, false) {
                    let out = if dst.bits == 32 { guest(dst) } else { V };
                    a.load(address, bits, false, false, out);
                    a.write(dst, out, false);
                }
            }
            Op::Mov { dst, src } => {
                let (src, high) = a.raw(src, V);
                a.write(dst, src, high);
            }
            Op::Store { address, bits, src } => {
                let (src, high) = a.raw(src, V);
                let source = if high {
                    a.i(0x13, V, src, 5, 8);
                    V
                } else {
                    src
                };
                a.store(address, bits, source);
            }
            Op::Alu { kind, dst, src } => a.arithmetic(
                kind,
                guest(dst),
                dst.bits,
                dst.shift != 0,
                src,
                if matches!(kind, Alu::Cmp | Alu::Test) {
                    0
                } else {
                    guest(dst)
                },
                false,
            ),
            Op::Compare {
                lhs,
                rhs,
                bits,
                test,
            } => {
                let (left, high) = a.raw(lhs, L);
                a.arithmetic(
                    if test { Alu::Test } else { Alu::Cmp },
                    left,
                    bits,
                    high,
                    rhs,
                    0,
                    false,
                );
            }
            Op::MemoryAlu {
                kind,
                address,
                bits,
                src,
                preserve_carry,
            } => {
                a.load(address, bits, false, true, L);
                a.arithmetic(kind, L, bits, false, src, V, preserve_carry);
                // The write-intent load proved this exact store; no proof or
                // context operation can intervene, so committing flags is safe.
                a.store(address, bits, V);
            }
            Op::IncDec { dst, decrement } => a.arithmetic(
                if decrement { Alu::Sub } else { Alu::Add },
                guest(dst),
                dst.bits,
                dst.shift != 0,
                Value::Immediate(1),
                guest(dst),
                true,
            ),
            Op::Not { dst } => {
                // Plain RV arithmetic leaves guest status unchanged. XMERGE
                // preserves the other lanes, including NOT AH/CH/DH/BH.
                a.i(0x13, V, guest(dst), 4, u32::MAX);
                a.write(dst, V, dst.shift != 0);
            }
            Op::Negate { dst } => {
                a.arithmetic(Alu::Sub, 0, dst.bits, false, Value::Register(dst), V, false);
                a.write(dst, V, false);
            }
            Op::Extend {
                dst,
                src: Value::Memory { address, .. },
                source_bits,
                signed,
            } => {
                let result = if dst.bits == 32 { guest(dst) } else { V };
                a.load(address, source_bits, signed, false, result);
                if dst.bits != 32 {
                    a.write(dst, V, false);
                }
            }
            Op::Extend {
                dst,
                src,
                source_bits,
                signed,
            } => {
                let (input, high) = a.raw(src, V);
                let out = if dst.bits == 32 { guest(dst) } else { V };
                if !signed && !high && source_bits == 8 {
                    // ANDI also forwards from the address stage.
                    a.i(0x13, out, input, 7, 255);
                } else if !signed {
                    // XMERGE with a zero container extracts a word or
                    // either byte without changing arithmetic status.
                    a.r(
                        0x0b,
                        Asm::lane(source_bits, false),
                        0x40 | (u32::from(high) << 4),
                        out,
                        0,
                        input,
                    );
                } else {
                    let shift = 32 - u32::from(source_bits);
                    a.i(0x13, out, input, 1, shift - u32::from(high) * 8);
                    a.i(0x13, out, out, 5, shift | 0x400);
                }
                a.write(dst, out, false);
            }
            Op::Lea { dst, address } => {
                // An address has no later fallible access. Use the final
                // dword destination for Zba even if a source aliases it.
                let out = if dst.bits == 32 { guest(dst) } else { A };
                let src = a.offset(address, out);
                a.write(dst, src, false);
            }
            Op::Shift { dst, kind, count } => a.shift(dst, kind, count),
            Op::DoubleShift {
                dst,
                src,
                right,
                count,
            } => a.double_shift(dst, src, right, count),
            Op::SetCondition {
                dst: Value::Register(dst),
                condition,
            } => {
                a.i(0x0b, V, u32::from(condition), 7, 0);
                a.write(dst, V, false);
            }
            Op::SetCondition {
                dst: Value::Memory { address, bits },
                condition,
            } => {
                a.i(0x0b, V, u32::from(condition), 7, 0);
                a.store(address, bits, V);
            }
            Op::Push { src, bits } => {
                let (source, _) = a.raw(src, V);
                let size = u32::from(bits / 8);
                a.s(
                    0x77,
                    4 + size.trailing_zeros(),
                    ESP,
                    source,
                    size.wrapping_neg(),
                );
            }
            Op::Pop { dst } => {
                let result = if dst.bits == 32 { guest(dst) } else { V };
                a.load(Address::stack(), dst.bits, false, false, result);
                if dst.index != 4 || dst.bits != 32 {
                    a.add_imm(ESP, ESP, u32::from(dst.bits / 8));
                }
                if dst.bits != 32 {
                    a.write(dst, result, false);
                }
            }
            Op::PopMemory { mut address, bits } => {
                // The destination sees post-pop ESP. Keep the old ESP live
                // until both the stack load and the destination store succeed.
                let size = u32::from(bits / 8);
                if address.base == Some(4) {
                    address.displacement = address.displacement.wrapping_add(size);
                }
                a.load(Address::stack(), bits, false, false, V);
                a.store(address, bits, V);
                a.add_imm(ESP, ESP, size);
            }
            Op::Leave { .. } => {
                let stack = Address {
                    base: Some(5),
                    ..Address::stack()
                };
                a.load(stack, 32, false, false, V);
                a.add_imm(ESP, EBP, 4);
                a.copy(EBP, V);
            }
            Op::Call { target, .. } => {
                if !matches!(target, Value::Immediate(_)) {
                    a.value(target, TARGET); // capture even CALL ESP before the push
                    a.near_target(TARGET, cs_limit);
                }
                a.literal(RETURN, instruction.next_eip);
                let push = a.words.len();
                a.s(0x77, 7, ESP, RETURN, 0);
                return_stub = Some((push, instruction.next_eip));
                if let Value::Immediate(target) = target {
                    a.exit(target, MISS);
                } else {
                    a.copy(PC, TARGET);
                    a.i(0x6b, 0, PC, 0, 0);
                    a.leave(MISS);
                }
                terminal = true;
            }
            Op::Return { pop, .. } => {
                a.load(Address::stack(), 32, false, false, PC);
                a.near_target(PC, cs_limit);
                a.add_imm(ESP, ESP, 4 + u32::from(pop));
                a.i(0x6b, 0, PC, 0, 1);
                a.leave(MISS);
                terminal = true;
            }
            Op::IndirectJump { src } => {
                a.value(src, PC);
                a.near_target(PC, cs_limit);
                a.i(0x6b, 0, PC, 0, 0);
                a.leave(MISS);
                terminal = true;
            }
            Op::Loop { target, zero, .. } => {
                a.add_imm(ECX, ECX, u32::MAX);
                let empty = a.words.len();
                a.words.push(0);
                let skip = zero.map(|_| {
                    let at = a.words.len();
                    a.words.push(0);
                    at
                });
                a.exit(target, MISS);
                a.fix_branch(empty, 0x63 | ECX << 15);
                if let (Some(skip), Some(zero)) = (skip, zero) {
                    a.branch(skip, if zero { 5 } else { 4 });
                }
                a.exit(instruction.next_eip, MISS);
                terminal = true;
            }
            Op::Branch {
                condition: Some(BranchCondition::EcxZero { .. }),
                target,
            } => {
                let at = a.words.len();
                a.words.push(0);
                a.exit(instruction.next_eip, MISS);
                a.fix_branch(at, 0x63 | ECX << 15);
                a.exit(target, MISS);
                terminal = true;
            }
            Op::Branch { condition, target } => {
                let cc = match condition {
                    Some(BranchCondition::Flags(c)) => u32::from(c),
                    None => 16,
                    _ => unreachable!(),
                };
                let cmp = if previous_cmp {
                    compare_fields(*a.words.last().unwrap(), cc)
                } else {
                    None
                };
                if cmp.is_some() {
                    a.words.pop();
                }
                let at = a.words.len();
                let max_count = if cmp.is_some() { 31 } else { 32 };
                if target == eip && instructions < max_count {
                    let back = i64::from(ENTRY_OFFSET) - at as i64 * 4;
                    a.words.push(match cmp {
                        Some(word) => compare_link(word, back + 4, instructions + 1).unwrap(),
                        None => link(back, instructions + 1, cc).unwrap(),
                    });
                    if cc != 16 {
                        a.exit(instruction.next_eip, MISS);
                    }
                } else {
                    if cc != 16 {
                        a.words.push(0);
                        a.exit(instruction.next_eip, MISS);
                        if let Some(word) = cmp {
                            // The slow taken exit starts just past one unused
                            // word. A distant link can put GLINK there without
                            // moving either exit or extending the undo record.
                            if target != eip {
                                a.words.push(0);
                            }
                            let bytes = (a.words.len() - at) as i64 * 4;
                            assert!(bytes < 128);
                            a.words[at] = compare_link(word, bytes, 0).unwrap();
                        } else {
                            a.branch(at, cc as u8);
                        }
                    }
                    a.exit(target, MISS);
                    if cc != 16 && target != eip {
                        // Patch the condition itself. Its original displacement
                        // still reaches the slow taken stub after revalidation.
                        a.links.last_mut().unwrap().start = at as u32 * 4;
                        let footer = a.words.len() - 1;
                        a.words[footer] = a.source_page | (footer - at) as u32 * 4;
                    }
                }
                terminal = true;
            }
            _ => unreachable!(),
        }
        previous_cmp = matches!(
            instruction.op,
            Op::Alu { kind: Alu::Cmp, .. } | Op::Compare { test: false, .. }
        );
        instructions += 1;
        end_eip = instruction.next_eip;
        if terminal {
            end = End::Branch;
            break;
        }
    }
    if !terminal && !split && (instructions as usize) < limit {
        let rest = &bytes[end_eip.wrapping_sub(eip) as usize..];
        // The branch opcode ends its page. Fetch the displacement from
        // the next executable page on *every* execution, even if untaken.
        // Only the opcode bytes become code dependencies. This needs no
        // second-page content watch and never reads ahead during translation.
        let split = match rest {
            [cc @ 0x70..=0x7f] => Some((cc & 15, 0)),
            [0x0f, cc @ 0x80..=0x8f] => Some((cc & 15, 2)),
            _ => None,
        };
        let displacement = end_eip.wrapping_add(rest.len() as u32);
        if let Some((cc, width)) = split
            && cs_limit == u32::MAX
            && cs_base.wrapping_add(displacement) & 4095 == 0
            && displacement.checked_add(1 << width).is_some()
        {
            sites.push(Site {
                offset: a.words.len() as u32 * 4,
                eip: end_eip,
                index: instructions,
            });
            a.literal(L, displacement);
            a.r(0x5b, width, 0x31, R, L, 0); // XLD.U through CS, fetch intent
            if width == 0 {
                a.extend(R, 8, true);
            }
            a.add_imm(PC, L, 1 << width);
            let skip = a.words.len();
            a.words.push(0);
            a.add(PC, PC, R);
            a.branch(skip, cc ^ 1);
            a.i(0x6b, 0, PC, 0, 0);
            a.leave(MISS);
            end_eip = displacement;
            instructions += 1;
            end = End::Branch;
            terminal = true;
        } else if let Some((operation, len)) = decode::chip_service(rest) {
            // The exit PC points at the fault and resume EIPs. Successful
            // software operations continue with the following jump stub.
            match operation {
                decode::ChipService::Invlpg(address) => {
                    let offset = a.offset(address, A);
                    a.copy(PC, offset);
                    a.leave(INVLPG + address.segment as u32);
                }
                decode::ChipService::Rdtsc => a.leave(RDTSC),
                decode::ChipService::ByteIo { port, write } => {
                    if let Some(port) = port {
                        a.literal(PC, u32::from(port));
                    } else {
                        a.copy(PC, EDX);
                    }
                    a.leave(if write { OUT } else { IN });
                }
            }
            a.words.push(end_eip);
            end_eip = end_eip.wrapping_add(len as u32);
            a.words.push(end_eip);
            a.exit(end_eip, MISS);
            instructions += 1;
            end = End::Branch;
            terminal = true;
        }
    }
    if instructions == 0 {
        return None;
    }
    let source_bytes = end_eip.wrapping_sub(eip) as usize;
    if !terminal {
        if instructions as usize == limit {
            end = End::Limit;
        } else if source_bytes < bytes.len() {
            // Give a possible split instruction its own lookup. An ordinary
            // unsupported opcode still hands off at its exact guest PC.
            end = if bytes.len() - source_bytes < 15
                && cs_base.wrapping_add(eip).wrapping_add(bytes.len() as u32) & 4095 == 0
            {
                End::Window
            } else {
                End::Unsupported(opcode(&bytes[source_bytes..]))
            };
        }
        a.exit(
            end_eip,
            if matches!(end, End::Unsupported(_)) {
                INTERPRET
            } else {
                MISS
            },
        );
    }
    if let Some((push, return_eip)) = return_stub {
        let distance = a.words.len() - push;
        assert!(distance < 2048);
        a.words[push] = 0x77
            | ((distance as u32 & 31) << 7)
            | 7 << 12
            | ESP << 15
            | RETURN << 20
            | (distance as u32 >> 5) << 25;
        a.exit(return_eip, MISS);
    }
    a.words[1] = 0x6b | 4 << 12 | instructions << 20;
    Some(Block {
        words: a.words,
        instructions,
        source_bytes: source_bytes.min(watched),
        sites,
        links: a.links,
        end,
        entry_stub,
    })
}
