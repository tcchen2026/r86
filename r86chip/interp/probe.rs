//! Bank-0 interpreter probes. Hardware holds a subset of the current
//! software data translations. It never supplies instruction bytes.
use crate::x86::{BackingToken, Cpu, SegmentReg, cpu::SegmentCache};
use core::arch::asm;

/// Bind the one-machine firmware to its RAM aperture.
///
/// # Safety
/// The caller owns this hart and page-aligned RAM until the PC stops.
/// No other CPU may use these rows. On a two-bank chip the translator
/// must first resynchronize the current context, bounds and segments.
pub unsafe fn configure(cpu: &Cpu, guest: u32, end: u32) {
    // SAFETY: the caller supplies ordinary RAM only. Region and context
    // installation discard stale entries.
    unsafe {
        asm!(
            ".insn r 0x2b, 4, 0, x0, {guest}, {end}",
            ".insn r 0x2b, 5, 0, x0, {ctl}, {guest}",
            guest = in(reg) guest, end = in(reg) end,
            ctl = in(reg) (cpu.cr0 & 1) | ((cpu.cr0 >> 30) & 2) | ((cpu.cr0 >> 14) & 4)
                | ((cpu.eflags >> 14) & 8) | (u32::from(cpu.cpl()) << 4),
            options(nostack),
        );
    }
    use SegmentReg::*;
    for seg in [Es, Cs, Ss, Ds, Fs, Gs] {
        segment(seg, cpu.seg(seg));
    }
}

/// Preserve the JIT's mapping identity across a change of access privilege.
/// XGCTX retains only CPL-tagged data rows in protected mode. It drops
/// instruction grants, partial writes, segment grants and the return stack.
#[cfg(not(feature = "tang-nano20k"))]
#[inline(always)]
pub(crate) fn select_cpl(cpl: u8) {
    let (control, identity): (u32, u32);
    // XGGET uses the rs1 field as a selector, independent of the GPR file.
    unsafe {
        asm!(
            ".insn r 0x2b, 7, 1, {control}, x4, x0",
            ".insn r 0x2b, 7, 1, {identity}, x5, x0",
            control = lateout(reg) control, identity = lateout(reg) identity,
            options(nostack),
        );
        asm!(
            ".insn r 0x2b, 5, 0, x0, {control}, {identity}",
            control = in(reg) ((control & 15) | (u32::from(cpl) << 4)),
            identity = in(reg) identity, options(nostack),
        );
    }
}

// The software row covers a whole aligned page. XTFILL rejects a page
// outside the ordinary RAM aperture and evicts its old collider.
#[inline(always)]
pub(crate) fn publish(linear: u32, backing: BackingToken, write: bool) {
    let page = backing.0 as u32 & !4095;
    crate::chipjit::native::fill_data(linear, page | if write { 3 } else { 1 });
}

// The same ordinary data descriptors qualify in every mode. Deny the
// rest. The segment override is resolved by the shared decoder.
#[inline(always)]
pub(crate) fn segment(seg: SegmentReg, cache: SegmentCache) {
    publish_segment(seg, cache.base, cache.limit, cache.flags);
}

#[inline(never)]
fn publish_segment(seg: SegmentReg, base: u32, limit: u32, flags: u16) {
    macro_rules! publish {
        ($seg:literal, $rights:literal) => {
            unsafe {
                asm!(".insn r 0x2b, 6, {rights}, x{seg}, {base}, {limit}",
                    seg = const $seg, rights = const $rights, base = in(reg) base,
                    limit = in(reg) limit, options(nostack, nomem));
            }
        };
    }
    macro_rules! update {
        ($rights:literal) => {
            match seg {
                SegmentReg::Es => publish!(0, $rights),
                SegmentReg::Cs => publish!(1, $rights),
                SegmentReg::Ss => publish!(2, $rights),
                SegmentReg::Ds => publish!(3, $rights),
                SegmentReg::Fs => publish!(4, $rights),
                SegmentReg::Gs => publish!(5, $rights),
            }
        };
    }
    match flags & 0x1e {
        0x12 => update!(3),
        0x10 | 0x1a | 0x1e => update!(1),
        _ => update!(0),
    }
}

#[inline(always)]
pub(crate) fn address<const WIDTH: u32, const WRITE: bool>(
    seg: SegmentReg,
    offset: u32,
) -> Option<BackingToken> {
    let pointer: u32;
    // SAFETY: this instruction only probes software-published metadata.
    // Its pointer is consumed immediately via the ordinary bus helpers.
    unsafe {
        asm!(".insn r 0x53, {f}, {mode}, {ptr}, {off}, {seg}",
            f = const (5 + WRITE as u32), mode = const ((WIDTH << 3) | 6),
            ptr = lateout(reg) pointer, off = in(reg) offset, seg = in(reg) seg as u32,
            options(nostack, nomem));
    }
    // Firmware RAM lies below bit 31. A sign test rejects the miss
    // sentinel and leaves any higher mapping to the software path.
    ((pointer as i32) >= 0).then_some(BackingToken(u64::from(pointer)))
}

#[inline(always)]
pub(crate) fn stack<const WIDTH: u32, const WRITE: bool>(offset: u32) -> Option<BackingToken> {
    let pointer: u32;
    // SS is known at dispatch and does not need the dynamic segment port.
    unsafe {
        asm!(".insn r 0x53, {f}, {mode}, {ptr}, {off}, x0",
            f = const (5 + WRITE as u32), mode = const ((WIDTH << 3) | 2),
            ptr = lateout(reg) pointer, off = in(reg) offset, options(nostack, nomem));
    }
    ((pointer as i32) >= 0).then_some(BackingToken(u64::from(pointer)))
}
