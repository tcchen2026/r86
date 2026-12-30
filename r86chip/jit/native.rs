//! Small bank/context boundary. Only explicit arrays cross it, never Cpu layout.
use crate::x86::cpu::{Cpu, EFLAGS_DF, SegmentReg};
use core::arch::{asm, naked_asm};

#[unsafe(naked)]
pub(super) unsafe extern "C" fn service() {
    naked_asm!(".insn i 0x7b, 5, x0, x0, 2");
}

pub(super) fn literals() {
    let [one, low, sign, mask] = super::compile::LITERALS;
    unsafe {
        asm!(
            ".insn i 0x7b, 7, x20, {one}, 0",
            ".insn i 0x7b, 7, x21, {low}, 0",
            ".insn i 0x7b, 7, x22, {sign}, 0",
            ".insn i 0x7b, 7, x23, {mask}, 0",
            one = in(reg) one, low = in(reg) low,
            sign = in(reg) sign, mask = in(reg) mask, options(nostack)
        );
    }
}

// XBLW and XBSW transfer the eight contiguous GPRs directly. The
// explicit x8..x15 fields name parked registers. Only the base pointer
// and the flag scratch operand use the active compiler register file.
pub(super) fn import(regs: &[u32; 8], flags: u32, pop_mask: u32) {
    let step = if flags & EFLAGS_DF == 0 { 1i32 } else { -1 };
    unsafe {
        asm!(
            ".insn i 0x03, 6, x8, {regs}, 0",
            ".insn i 0x03, 6, x9, {regs}, 4",
            ".insn i 0x03, 6, x10, {regs}, 8",
            ".insn i 0x03, 6, x11, {regs}, 12",
            ".insn i 0x03, 6, x12, {regs}, 16",
            ".insn i 0x03, 6, x13, {regs}, 20",
            ".insn i 0x03, 6, x14, {regs}, 24",
            ".insn i 0x03, 6, x15, {regs}, 28",
            ".insn i 0x7b, 7, x17, {step}, 0",
            ".insn i 0x7b, 7, x18, {flags}, 0",
            ".insn i 0x7b, 7, x19, {mask}, 0",
            ".insn i 0x0b, 4, x0, {flags}, 0",
            step = in(reg) step, mask = in(reg) pop_mask,
            regs = in(reg) regs, flags = in(reg) flags, options(nostack, readonly)
        );
    }
}
pub(super) fn export(regs: &mut [u32; 8]) -> u32 {
    let result;
    unsafe {
        asm!(
            ".insn s 0x23, 6, x8, 0({regs})",
            ".insn s 0x23, 6, x9, 4({regs})",
            ".insn s 0x23, 6, x10, 8({regs})",
            ".insn s 0x23, 6, x11, 12({regs})",
            ".insn s 0x23, 6, x12, 16({regs})",
            ".insn s 0x23, 6, x13, 20({regs})",
            ".insn s 0x23, 6, x14, 24({regs})",
            ".insn s 0x23, 6, x15, 28({regs})",
            ".insn i 0x7b, 6, t0, x18, 0",
            ".insn i 0x0b, 5, {result}, t0, 0",
            regs = in(reg) regs, result = lateout(reg) result,
            out("t0") _, options(nostack)
        );
    }
    result
}

pub(super) fn read<const REG: u32>() -> u32 {
    let value;
    unsafe {
        asm!(".insn i 0x7b, 6, {0}, x{reg}, 0", out(reg) value, reg = const REG, options(nostack));
    }
    value
}

/// Bank-1 sources selected by compile::Asm::store. No dynamic RF
/// port or third operand is needed on the normal store path.
pub(super) fn store_value(word: u32) -> u32 {
    match (word >> 20) & 31 {
        2 => read::<2>(),
        4 => read::<4>(),
        8 => read::<8>(),
        9 => read::<9>(),
        10 => read::<10>(),
        11 => read::<11>(),
        12 => read::<12>(),
        13 => read::<13>(),
        14 => read::<14>(),
        15 => read::<15>(),
        _ => panic!("unexpected chip store source {word:#x}"),
    }
}
pub(super) fn set_eax(value: u32) {
    unsafe {
        asm!(".insn i 0x7b, 7, x8, {0}, 0", in(reg) value, options(nostack));
    }
}

pub(super) fn timestamp(value: u64) {
    unsafe {
        asm!(
            ".insn i 0x7b, 7, x8, {low}, 0",
            ".insn i 0x7b, 7, x10, {high}, 0",
            low = in(reg) value as u32, high = in(reg) (value >> 32) as u32,
            options(nostack)
        );
    }
}
pub(super) struct Exit {
    pub reason: u32,
    pub pc: u32,
    pub eip: u32,
    pub remaining: u32,
}
pub(super) fn enter(pc: u32) -> Exit {
    let (reason, leave_pc, eip, remaining);
    unsafe {
        asm!(
            ".insn i 0x7b, 4, x0, {pc}, 0",
            ".insn r 0x7b, 6, 1, {reason}, x0, x0",
            ".insn r 0x7b, 6, 1, {leave_pc}, x1, x0",
            ".insn i 0x7b, 6, {eip}, x16, 0",
            ".insn i 0x6b, 6, {remaining}, x0, 0",
            pc = in(reg) pc, reason = lateout(reg) reason, leave_pc = lateout(reg) leave_pc,
            eip = lateout(reg) eip, remaining = lateout(reg) remaining, options(nostack)
        );
    }
    Exit {
        reason,
        pc: leave_pc,
        eip,
        remaining,
    }
}
pub(super) fn ticks(value: u32) {
    unsafe {
        asm!(".insn i 0x6b, 5, x0, {0}, 0", in(reg) value, options(nostack));
    }
}
// Track all linear pages published since the last hardware flush, across
// CPL changes. A bit covers every 32nd page. Collisions only over-invalidate.
fn jump_bit(linear: u32) -> u32 {
    1u32.wrapping_shl(linear >> 12)
}

pub(crate) fn invalidate_jumps(cpu: &mut Cpu, base: u32, mask: u32) -> bool {
    if mask == 0xffff_f000 {
        let bit = jump_bit(base);
        if cpu.chip_jump_pages & bit == 0 {
            return false;
        }
        // The jump table groups EIPs. The software mask groups linear
        // pages. Only flat CS makes these groups identical.
        if cpu.seg(SegmentReg::Cs).base == 0 {
            cpu.chip_jump_pages &= !bit;
            unsafe {
                asm!(".insn i 0x6b, 2, x0, {0}, 1", in(reg) base, options(nostack));
            }
            return true;
        }
    }
    flush_jumps(cpu);
    true
}

pub(super) fn flush_jumps(cpu: &mut Cpu) {
    cpu.chip_jump_pages = 0;
    unsafe {
        asm!(".insn i 0x6b, 3, x0, x0, 0", options(nostack));
    }
}
pub(super) fn fill_jump(cpu: &mut Cpu, eip: u32, pc: u32) {
    cpu.chip_jump_pages |= jump_bit(cpu.seg(SegmentReg::Cs).base.wrapping_add(eip));
    unsafe {
        asm!(".insn r 0x6b, 1, 0, x0, {0}, {1}", in(reg) eip, in(reg) pc, options(nostack));
    }
}
pub(crate) fn flush_data() {
    unsafe {
        asm!(".insn i 0x2b, 3, x0, x0, 0", options(nostack));
    }
}
pub(crate) fn invalidate_data(linear: u32) {
    unsafe {
        asm!(".insn i 0x2b, 2, x0, {linear}, 0", linear = in(reg) linear, options(nostack));
    }
}
pub(crate) fn fill_data(linear: u32, native_rights: u32) {
    unsafe {
        asm!(".insn r 0x2b, 1, 0, x0, {0}, {1}", in(reg) linear, in(reg) native_rights, options(nostack));
    }
}
pub(super) fn fill_fetch(linear: u32, native_page: u32) {
    unsafe {
        asm!(".insn r 0x2b, 1, 1, x0, {0}, {1}", in(reg) linear, in(reg) native_page | 4, options(nostack));
    }
}
pub(super) fn region(start: u32, end: u32) {
    unsafe {
        asm!(".insn r 0x2b, 4, 0, x0, {0}, {1}", in(reg) start, in(reg) end, options(nostack));
    }
}
pub(super) fn context(control: u32, identity: u32) {
    unsafe {
        asm!(".insn r 0x2b, 5, 0, x0, {0}, {1}", in(reg) control, in(reg) identity, options(nostack));
    }
}
pub(super) fn segment<const S: u32>(base: u32, limit: u32, rights: u32, selector: u16) {
    unsafe {
        asm!(".insn i 0x7b, 7, x{slot}, {selector}, 0",
            slot = const super::compile::SELECTOR + S,
            selector = in(reg) u32::from(selector), options(nostack));
    }
    // rd and funct7 are fields, not values read from the current bank.
    macro_rules! publish { ($r:literal) => { unsafe {
        asm!(".insn r 0x2b, 6, {rights}, x{seg}, {base}, {limit}",
            rights = const $r, seg = const S, base = in(reg) base, limit = in(reg) limit,
            options(nostack));
    } }; }
    match rights {
        1 => publish!(1),
        3 => publish!(3),
        4 => publish!(4),
        5 => publish!(5),
        9 => publish!(9),
        11 => publish!(11),
        _ => publish!(0),
    }
}
pub(super) fn vector(value: u32) -> u32 {
    let old;
    unsafe {
        asm!(".insn r 0x2b, 7, 1, {old}, x6, x0", ".insn r 0x2b, 7, 0, x0, {value}, x0",
            old = out(reg) old, value = in(reg) value, options(nostack));
    }
    old
}
/// End the active service before inspecting/refilling its persistent record.
pub(super) fn service_record() -> [u32; 4] {
    let (pc, offset, word, reason);
    unsafe {
        asm!("lla t0, 2f", ".insn r 0x2b, 7, 2, x0, t0, x0", "2:",
            ".insn r 0x2b, 7, 1, {pc}, x0, x0",
            ".insn r 0x2b, 7, 1, {offset}, x1, x0",
            ".insn r 0x2b, 7, 1, {word}, x2, x0",
            ".insn r 0x2b, 7, 1, {reason}, x3, x0",
            pc = out(reg) pc, offset = out(reg) offset, word = out(reg) word,
            reason = out(reg) reason, out("t0") _, options(nostack));
    }
    [pc, offset, word, reason]
}
pub(super) fn publish() {
    unsafe {
        asm!("fence.i", options(nostack));
    }
}
