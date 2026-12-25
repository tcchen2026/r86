//! RV32IMC encoder with Zba, Zbb and Zcb, the extensions of the ESP32-S31 and
//! ESP32-P4 cores. Every method picks the 16-bit form when its operands allow
//! one, so callers choose registers, not encodings: most 16-bit forms reach
//! only x8..x15. Branches to a bound label also shrink; forward branches keep
//! 32 bits unless the caller promises a short distance.

use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reg(pub u8);
pub const ZERO: Reg = Reg(0);
pub const RA: Reg = Reg(1);
pub const SP: Reg = Reg(2);

/// Register-register operations: (funct7, funct3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bin {
    Add,
    Sub,
    Sll,
    Slt,
    Sltu,
    Xor,
    Srl,
    Sra,
    Or,
    And,
    Mul,
    Mulh,
    Mulhu,
    Div,
    Divu,
    Rem,
    Remu,
    Sh1add,
    Sh2add,
    Sh3add,
    Andn,
    Rol,
    Ror,
}

impl Bin {
    const fn code(self) -> (u32, u32) {
        match self {
            Self::Add => (0, 0),
            Self::Sub => (0x20, 0),
            Self::Sll => (0, 1),
            Self::Slt => (0, 2),
            Self::Sltu => (0, 3),
            Self::Xor => (0, 4),
            Self::Srl => (0, 5),
            Self::Sra => (0x20, 5),
            Self::Or => (0, 6),
            Self::And => (0, 7),
            Self::Mul => (1, 0),
            Self::Mulh => (1, 1),
            Self::Mulhu => (1, 3),
            Self::Div => (1, 4),
            Self::Divu => (1, 5),
            Self::Rem => (1, 6),
            Self::Remu => (1, 7),
            Self::Sh1add => (0x10, 2),
            Self::Sh2add => (0x10, 4),
            Self::Sh3add => (0x10, 6),
            Self::Andn => (0x20, 7),
            Self::Rol => (0x30, 1),
            Self::Ror => (0x30, 5),
        }
    }
}

/// One-operand Zbb operations: (12-bit immediate, funct3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unary {
    Clz,
    Ctz,
    Cpop,
    SextB,
    SextH,
    Rev8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cond {
    Eq,
    Ne,
    Lt,
    Ge,
    Ltu,
    Geu,
}

impl Cond {
    pub const fn invert(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Lt => Self::Ge,
            Self::Ge => Self::Lt,
            Self::Ltu => Self::Geu,
            Self::Geu => Self::Ltu,
        }
    }

    const fn code(self) -> u32 {
        match self {
            Self::Eq => 0,
            Self::Ne => 1,
            Self::Lt => 4,
            Self::Ge => 5,
            Self::Ltu => 6,
            Self::Geu => 7,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Label(u32);

#[derive(Clone, Copy)]
enum Fixup {
    Branch,
    Jump,
    ShortBranch,
    ShortJump,
}

pub struct Assembler {
    code: Vec<u16>,
    /// Halfword offsets; `u32::MAX` until bound.
    labels: Vec<u32>,
    fixups: Vec<(u32, Label, Fixup)>,
}

const fn fits(value: i32, bits: u32) -> bool {
    value >= -(1 << (bits - 1)) && value < 1 << (bits - 1)
}

/// x8..x15, numbered 0..7 in 16-bit forms.
const fn short(reg: Reg) -> Option<u16> {
    if reg.0 >= 8 && reg.0 < 16 {
        Some(reg.0 as u16 - 8)
    } else {
        None
    }
}

const fn branch_bits(distance: i32) -> u32 {
    let d = distance as u32;
    (d >> 12 & 1) << 31 | (d >> 5 & 0x3f) << 25 | (d >> 1 & 15) << 8 | (d >> 11 & 1) << 7
}

const fn jump_bits(distance: i32) -> u32 {
    let d = distance as u32;
    (d >> 20 & 1) << 31 | (d >> 1 & 0x3ff) << 21 | (d >> 11 & 1) << 20 | (d >> 12 & 0xff) << 12
}

const fn short_branch_bits(distance: i32) -> u16 {
    let d = distance as u32;
    ((d >> 8 & 1) << 12
        | (d >> 3 & 3) << 10
        | (d >> 6 & 3) << 5
        | (d >> 1 & 3) << 3
        | (d >> 5 & 1) << 2) as u16
}

const fn short_jump_bits(distance: i32) -> u16 {
    let d = distance as u32;
    ((d >> 11 & 1) << 12
        | (d >> 4 & 1) << 11
        | (d >> 8 & 3) << 9
        | (d >> 10 & 1) << 8
        | (d >> 6 & 1) << 7
        | (d >> 7 & 1) << 6
        | (d >> 1 & 7) << 3
        | (d >> 5 & 1) << 2) as u16
}

impl Default for Assembler {
    fn default() -> Self {
        Self::new()
    }
}

impl Assembler {
    pub fn new() -> Self {
        Self {
            code: Vec::with_capacity(256),
            labels: Vec::new(),
            fixups: Vec::new(),
        }
    }

    /// Current position in halfwords.
    pub fn offset(&self) -> usize {
        self.code.len()
    }

    pub fn label(&mut self) -> Label {
        self.labels.push(u32::MAX);
        Label(self.labels.len() as u32 - 1)
    }

    pub fn bind(&mut self, label: Label) {
        let slot = &mut self.labels[label.0 as usize];
        assert_eq!(*slot, u32::MAX, "label bound twice");
        *slot = self.code.len() as u32;
    }

    pub fn finish(mut self) -> Vec<u16> {
        for (at, label, kind) in core::mem::take(&mut self.fixups) {
            let target = self.labels[label.0 as usize];
            assert_ne!(target, u32::MAX, "unbound label");
            let distance = (target as i32 - at as i32) * 2;
            let at = at as usize;
            let range = match kind {
                Fixup::Branch => 13,
                Fixup::Jump => 21,
                Fixup::ShortBranch => 9,
                Fixup::ShortJump => 12,
            };
            assert!(fits(distance, range), "RV32 branch out of range");
            match kind {
                Fixup::Branch | Fixup::Jump => {
                    let bits = if matches!(kind, Fixup::Branch) {
                        branch_bits(distance)
                    } else {
                        jump_bits(distance)
                    };
                    self.code[at] |= bits as u16;
                    self.code[at + 1] |= (bits >> 16) as u16;
                }
                Fixup::ShortBranch => self.code[at] |= short_branch_bits(distance),
                Fixup::ShortJump => self.code[at] |= short_jump_bits(distance),
            }
        }
        self.code
    }

    fn half(&mut self, code: u16) {
        self.code.push(code);
    }

    fn word(&mut self, code: u32) {
        self.code.push(code as u16);
        self.code.push((code >> 16) as u16);
    }

    fn immediate(&mut self, opcode: u32, funct3: u32, rd: Reg, rs: Reg, value: i32) {
        assert!(fits(value, 12), "12-bit immediate {value}");
        self.word(
            (value as u32) << 20
                | u32::from(rs.0) << 15
                | funct3 << 12
                | u32::from(rd.0) << 7
                | opcode,
        );
    }

    // ----- Register moves and constants -----

    pub fn mv(&mut self, rd: Reg, rs: Reg) {
        assert_ne!(rd, ZERO);
        if rd == rs {
        } else if rs == ZERO {
            self.li(rd, 0);
        } else {
            self.half(0x8002 | u16::from(rd.0) << 7 | u16::from(rs.0) << 2);
        }
    }

    pub fn li(&mut self, rd: Reg, value: u32) {
        assert_ne!(rd, ZERO);
        let value = value as i32;
        if fits(value, 6) {
            let bits = value as u16;
            self.half(0x4001 | (bits >> 5 & 1) << 12 | u16::from(rd.0) << 7 | (bits & 31) << 2);
        } else if fits(value, 12) {
            self.immediate(0x13, 0, rd, ZERO, value);
        } else {
            let high = value.wrapping_add(0x800) >> 12;
            let low = value.wrapping_sub(high << 12);
            self.lui(rd, high);
            if low != 0 {
                self.addi(rd, rd, low);
            }
        }
    }

    /// rd = high << 12. `high` is sign-extended from 20 bits.
    pub fn lui(&mut self, rd: Reg, high: i32) {
        let high = high << 12 >> 12;
        if fits(high, 6) && high != 0 && rd != SP {
            let bits = high as u16;
            self.half(0x6001 | (bits >> 5 & 1) << 12 | u16::from(rd.0) << 7 | (bits & 31) << 2);
        } else {
            self.word((high as u32) << 12 | u32::from(rd.0) << 7 | 0x37);
        }
    }

    // ----- Immediate operations -----

    pub fn addi(&mut self, rd: Reg, rs: Reg, value: i32) {
        if value == 0 {
            self.mv(rd, rs);
        } else if rs == ZERO {
            self.li(rd, value as u32);
        } else if rd == rs && fits(value, 6) {
            let bits = value as u16;
            self.half(0x0001 | (bits >> 5 & 1) << 12 | u16::from(rd.0) << 7 | (bits & 31) << 2);
        } else {
            self.immediate(0x13, 0, rd, rs, value);
        }
    }

    /// rd = rs + value for any 32-bit value; `scratch` holds a wide constant.
    pub fn add_imm(&mut self, rd: Reg, rs: Reg, value: u32, scratch: Reg) {
        if fits(value as i32, 12) {
            self.addi(rd, rs, value as i32);
        } else {
            self.li(scratch, value);
            self.bin(Bin::Add, rd, rs, scratch);
        }
    }

    pub fn andi(&mut self, rd: Reg, rs: Reg, value: i32) {
        match short(rd).filter(|_| rd == rs) {
            Some(r) if value == 255 => self.half(0x9c61 | r << 7),
            Some(r) if fits(value, 6) => {
                let bits = value as u16;
                self.half(0x8801 | (bits >> 5 & 1) << 12 | r << 7 | (bits & 31) << 2);
            }
            _ => self.immediate(0x13, 7, rd, rs, value),
        }
    }

    pub fn ori(&mut self, rd: Reg, rs: Reg, value: i32) {
        self.immediate(0x13, 6, rd, rs, value);
    }

    pub fn xori(&mut self, rd: Reg, rs: Reg, value: i32) {
        match short(rd).filter(|_| rd == rs && value == -1) {
            Some(r) => self.half(0x9c75 | r << 7),
            None => self.immediate(0x13, 4, rd, rs, value),
        }
    }

    pub fn sltiu(&mut self, rd: Reg, rs: Reg, value: i32) {
        self.immediate(0x13, 3, rd, rs, value);
    }

    pub fn slli(&mut self, rd: Reg, rs: Reg, count: u8) {
        assert!(count < 32);
        if count == 0 {
            self.mv(rd, rs);
        } else if rd == rs {
            self.half(0x0002 | u16::from(rd.0) << 7 | u16::from(count) << 2);
        } else {
            self.immediate(0x13, 1, rd, rs, i32::from(count));
        }
    }

    pub fn srli(&mut self, rd: Reg, rs: Reg, count: u8) {
        self.shift_right(rd, rs, count, 0);
    }

    pub fn srai(&mut self, rd: Reg, rs: Reg, count: u8) {
        self.shift_right(rd, rs, count, 1);
    }

    fn shift_right(&mut self, rd: Reg, rs: Reg, count: u8, arithmetic: u16) {
        assert!(count < 32);
        if count == 0 {
            return self.mv(rd, rs);
        }
        match short(rd).filter(|_| rd == rs) {
            Some(r) => self.half(0x8001 | arithmetic << 10 | r << 7 | u16::from(count) << 2),
            None => self.immediate(
                0x13,
                5,
                rd,
                rs,
                i32::from(arithmetic) << 10 | i32::from(count),
            ),
        }
    }

    pub fn rori(&mut self, rd: Reg, rs: Reg, count: u8) {
        assert!(count < 32);
        self.immediate(0x13, 5, rd, rs, 0x600 | i32::from(count));
    }

    // ----- Register operations -----

    pub fn bin(&mut self, op: Bin, rd: Reg, rs1: Reg, rs2: Reg) {
        assert_ne!(rd, ZERO);
        if op == Bin::Add {
            if rs1 == ZERO || rs2 == ZERO {
                return self.mv(rd, if rs1 == ZERO { rs2 } else { rs1 });
            }
            if rd == rs1 || rd == rs2 {
                let other = if rd == rs1 { rs2 } else { rs1 };
                return self.half(0x9002 | u16::from(rd.0) << 7 | u16::from(other.0) << 2);
            }
        }
        let form = match op {
            Bin::Sub => Some((0x8c01, false)),
            Bin::Xor => Some((0x8c21, true)),
            Bin::Or => Some((0x8c41, true)),
            Bin::And => Some((0x8c61, true)),
            Bin::Mul => Some((0x9c41, true)),
            _ => None,
        };
        if let (Some((code, commutes)), Some(d)) = (form, short(rd)) {
            let other = if rd == rs1 {
                short(rs2)
            } else if rd == rs2 && commutes {
                short(rs1)
            } else {
                None
            };
            if let Some(s) = other {
                return self.half(code | d << 7 | s << 2);
            }
        }
        let (funct7, funct3) = op.code();
        self.word(
            funct7 << 25
                | u32::from(rs2.0) << 20
                | u32::from(rs1.0) << 15
                | funct3 << 12
                | u32::from(rd.0) << 7
                | 0x33,
        );
    }

    pub fn unary(&mut self, op: Unary, rd: Reg, rs: Reg) {
        if let Some(r) = short(rd).filter(|_| rd == rs) {
            match op {
                Unary::SextB => return self.half(0x9c65 | r << 7),
                Unary::SextH => return self.half(0x9c6d | r << 7),
                _ => {}
            }
        }
        let (value, funct3) = match op {
            Unary::Clz => (0x600, 1),
            Unary::Ctz => (0x601, 1),
            Unary::Cpop => (0x602, 1),
            Unary::SextB => (0x604, 1),
            Unary::SextH => (0x605, 1),
            Unary::Rev8 => (0x698, 5),
        };
        self.immediate(0x13, funct3, rd, rs, value);
    }

    /// Zero-extend the low 16 bits.
    pub fn zext_h(&mut self, rd: Reg, rs: Reg) {
        match short(rd).filter(|_| rd == rs) {
            Some(r) => self.half(0x9c69 | r << 7),
            None => {
                self.word(0x0800_4033 | u32::from(rs.0) << 15 | u32::from(rd.0) << 7);
            }
        }
    }

    // ----- Memory -----

    /// Load 8, 16 or 32 bits, extended to the register.
    pub fn load(&mut self, bits: u8, signed: bool, rd: Reg, base: Reg, offset: i32) {
        let at = offset as u16;
        if let (Some(d), Some(b)) = (short(rd), short(base)) {
            let regs = b << 7 | d << 2;
            match bits {
                32 if offset & !0x7c == 0 => {
                    return self.half(
                        0x4000
                            | (at >> 3 & 7) << 10
                            | (at >> 2 & 1) << 6
                            | (at >> 6 & 1) << 5
                            | regs,
                    );
                }
                16 if offset & !2 == 0 => {
                    return self.half(0x8400 | u16::from(signed) << 6 | (at >> 1) << 5 | regs);
                }
                8 if !signed && offset & !3 == 0 => {
                    return self.half(0x8000 | (at & 1) << 6 | (at >> 1) << 5 | regs);
                }
                _ => {}
            }
        }
        if bits == 32 && base == SP && offset & !0xfc == 0 {
            return self.half(
                0x4002
                    | (at >> 5 & 1) << 12
                    | u16::from(rd.0) << 7
                    | (at >> 2 & 7) << 4
                    | (at >> 6 & 3) << 2,
            );
        }
        let funct3 = match (bits, signed) {
            (8, true) => 0,
            (16, true) => 1,
            (32, _) => 2,
            (8, false) => 4,
            (16, false) => 5,
            _ => unreachable!(),
        };
        self.immediate(0x03, funct3, rd, base, offset);
    }

    pub fn lw(&mut self, rd: Reg, base: Reg, offset: i32) {
        self.load(32, false, rd, base, offset);
    }

    pub fn store(&mut self, bits: u8, value: Reg, base: Reg, offset: i32) {
        let at = offset as u16;
        if let (Some(s), Some(b)) = (short(value), short(base)) {
            let regs = b << 7 | s << 2;
            match bits {
                32 if offset & !0x7c == 0 => {
                    return self.half(
                        0xc000
                            | (at >> 3 & 7) << 10
                            | (at >> 2 & 1) << 6
                            | (at >> 6 & 1) << 5
                            | regs,
                    );
                }
                16 if offset & !2 == 0 => return self.half(0x8c00 | (at >> 1) << 5 | regs),
                8 if offset & !3 == 0 => {
                    return self.half(0x8800 | (at & 1) << 6 | (at >> 1) << 5 | regs);
                }
                _ => {}
            }
        }
        if bits == 32 && base == SP && offset & !0xfc == 0 {
            return self
                .half(0xc002 | (at >> 2 & 15) << 9 | (at >> 6 & 3) << 7 | u16::from(value.0) << 2);
        }
        let funct3 = match bits {
            8 => 0,
            16 => 1,
            32 => 2,
            _ => unreachable!(),
        };
        assert!(fits(offset, 12));
        let offset = offset as u32;
        self.word(
            (offset >> 5 & 0x7f) << 25
                | u32::from(value.0) << 20
                | u32::from(base.0) << 15
                | funct3 << 12
                | (offset & 31) << 7
                | 0x23,
        );
    }

    pub fn sw(&mut self, value: Reg, base: Reg, offset: i32) {
        self.store(32, value, base, offset);
    }

    // ----- Control -----

    fn distance(&self, label: Label) -> Option<i32> {
        let target = self.labels[label.0 as usize];
        (target != u32::MAX).then(|| (target as i32 - self.code.len() as i32) * 2)
    }

    pub fn branch(&mut self, cond: Cond, rs1: Reg, rs2: Reg, label: Label) {
        if let Some(distance) = self.distance(label) {
            if self.zero_form(cond, rs1, rs2).is_some() && fits(distance, 9) {
                return self.branch_near(cond, rs1, rs2, label);
            }
        }
        self.fixups
            .push((self.code.len() as u32, label, Fixup::Branch));
        self.word(u32::from(rs2.0) << 20 | u32::from(rs1.0) << 15 | cond.code() << 12 | 0x63);
    }

    fn zero_form(&self, cond: Cond, rs1: Reg, rs2: Reg) -> Option<u16> {
        let code = match cond {
            Cond::Eq => 0xc001,
            Cond::Ne => 0xe001,
            _ => return None,
        };
        let reg = if rs2 == ZERO {
            rs1
        } else if rs1 == ZERO {
            rs2
        } else {
            return None;
        };
        short(reg).map(|r| code | r << 7)
    }

    /// As `branch`, to a label the caller knows is within 254 bytes.
    pub fn branch_near(&mut self, cond: Cond, rs1: Reg, rs2: Reg, label: Label) {
        match self.zero_form(cond, rs1, rs2) {
            Some(code) => {
                self.fixups
                    .push((self.code.len() as u32, label, Fixup::ShortBranch));
                self.half(code);
            }
            None => {
                self.fixups
                    .push((self.code.len() as u32, label, Fixup::Branch));
                self.word(
                    u32::from(rs2.0) << 20 | u32::from(rs1.0) << 15 | cond.code() << 12 | 0x63,
                );
            }
        }
    }

    pub fn jump(&mut self, label: Label) {
        if self.distance(label).is_some_and(|d| fits(d, 12)) {
            return self.jump_near(label);
        }
        self.fixups
            .push((self.code.len() as u32, label, Fixup::Jump));
        self.word(0x6f);
    }

    /// As `jump`, to a label the caller knows is within 2 KiB.
    pub fn jump_near(&mut self, label: Label) {
        self.fixups
            .push((self.code.len() as u32, label, Fixup::ShortJump));
        self.half(0xa001);
    }

    /// Jump to rs + offset.
    pub fn jr(&mut self, rs: Reg, offset: i32) {
        if offset == 0 {
            self.half(0x8002 | u16::from(rs.0) << 7);
        } else {
            self.immediate(0x67, 0, ZERO, rs, offset);
        }
    }

    /// Call rs + offset, linking in RA.
    pub fn call(&mut self, rs: Reg, offset: i32) {
        if offset == 0 {
            self.half(0x9002 | u16::from(rs.0) << 7);
        } else {
            self.immediate(0x67, 0, RA, rs, offset);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every form, against the GNU assembler; `esp32/asm_reference.py` holds
    /// the matching source and rebuilds the table.
    #[test]
    fn encodings_match_the_gnu_assembler() {
        let mut a = Assembler::new();
        super::reference(&mut a);
        assert_eq!(a.finish(), include!("asm_reference.in"));
    }

    #[test]
    fn labels_reach_both_directions() {
        let mut a = Assembler::new();
        let (back, ahead) = (a.label(), a.label());
        a.bind(back);
        a.branch(Cond::Ne, Reg(8), ZERO, back); // c.bnez s0, .
        a.branch(Cond::Ltu, Reg(8), Reg(9), ahead); // bltu s0, s1, .+10
        a.jump(back); // c.j .-6
        a.jump(ahead); // j .+4
        a.bind(ahead);
        assert_eq!(a.finish(), [0xe001, 0x6563, 0x0094, 0xbfed, 0x006f, 0x0040]);
    }
}

/// One instance of every encoding the backend can emit, in the order of
/// `esp32/asm_reference.py`.
#[cfg(test)]
fn reference(a: &mut Assembler) {
    let r = Reg;
    for (rd, rs) in [(8, 9), (5, 26), (31, 1)] {
        a.mv(r(rd), r(rs));
    }
    for value in [
        0u32,
        31,
        -32i32 as u32,
        32,
        2047,
        -2048i32 as u32,
        2048,
        0x12345678,
        0xffff_f000,
        0x7ff0,
        0x8000_0000,
        0xdead_beef,
    ] {
        a.li(r(8), value);
        a.li(r(26), value);
    }
    for (rd, rs, v) in [
        (8, 8, 1),
        (8, 8, -32),
        (8, 9, 4),
        (26, 26, 31),
        (26, 26, 32),
        (19, 19, -2048),
    ] {
        a.addi(r(rd), r(rs), v);
    }
    for (rd, rs, v) in [
        (8, 8, 255),
        (8, 8, -2),
        (8, 9, 255),
        (26, 26, 1),
        (15, 15, -256),
    ] {
        a.andi(r(rd), r(rs), v);
    }
    a.ori(r(8), r(8), 0x7f);
    a.xori(r(8), r(8), -1);
    a.xori(r(18), r(18), 1);
    a.sltiu(r(8), r(27), 1);
    for (rd, rs) in [(8, 8), (8, 9), (26, 26), (26, 8)] {
        a.slli(r(rd), r(rs), 24);
        a.srli(r(rd), r(rs), 1);
        a.srai(r(rd), r(rs), 31);
        a.rori(r(rd), r(rs), 8);
    }
    use Bin::*;
    for op in [
        Add, Sub, Sll, Slt, Sltu, Xor, Srl, Sra, Or, And, Mul, Mulh, Mulhu, Div, Divu, Rem, Remu,
        Sh1add, Sh2add, Sh3add, Andn, Rol, Ror,
    ] {
        for (d, x, y) in [(8, 8, 9), (8, 9, 8), (10, 8, 9), (26, 26, 8), (8, 8, 27)] {
            a.bin(op, r(d), r(x), r(y));
        }
    }
    for op in [
        Unary::Clz,
        Unary::Ctz,
        Unary::Cpop,
        Unary::SextB,
        Unary::SextH,
        Unary::Rev8,
    ] {
        a.unary(op, r(8), r(8));
        a.unary(op, r(26), r(8));
    }
    a.zext_h(r(8), r(8));
    a.zext_h(r(26), r(8));
    for (rd, base, offset) in [
        (8, 9, 0),
        (8, 9, 1),
        (8, 9, 2),
        (8, 9, 3),
        (8, 9, 4),
        (8, 9, 124),
        (8, 9, 128),
        (26, 9, 0),
        (8, 26, -4),
        (26, 2, 0),
        (26, 2, 252),
        (8, 2, 36),
    ] {
        for (bits, signed) in [(8, false), (8, true), (16, false), (16, true), (32, false)] {
            if bits == 32 && offset & 3 != 0 {
                continue;
            }
            a.load(bits, signed, r(rd), r(base), offset);
        }
        for bits in [8, 16, 32] {
            if bits == 32 && offset & 3 != 0 {
                continue;
            }
            a.store(bits, r(rd), r(base), offset);
        }
    }
    a.jr(r(16), 0);
    a.jr(r(16), -44);
    a.call(r(5), 0);
    a.call(r(16), 300);
}
