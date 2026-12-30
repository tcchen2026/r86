//! Build-time chip primitives for the one x86 interpreter in `src/x86/interp.rs`.
//! This module owns no x86 decoder, dispatch loop, GPR frame or fallback engine.
//! On RV32, `r86chip-flags` selects chip arithmetic. `r86chip-native` adds
//! guest memory operations. The Rust ISS in sim/rv32.rs defines both.

#[cfg(all(
    feature = "r86chip-flags",
    target_arch = "riscv32",
    not(target_os = "none")
))]
compile_error!("r86chip interpreter primitives require the single-hart bare-metal firmware");

#[cfg(all(feature = "r86chip-native", target_arch = "riscv32"))]
pub mod native;

#[cfg(chip_decode)]
pub mod probe;

/// Bind the one hart to this batch's live x86 registers. Rebind even
/// when two successive batches use the same guest page tables.
#[cfg(any(chip_decode, all(feature = "r86chip-native", target_arch = "riscv32")))]
#[inline(always)]
pub(crate) fn publish_regs(cpu: &crate::x86::Cpu) {
    unsafe {
        core::arch::asm!(".insn r 0x7b, 2, 0, x0, {registers}, x0",
            registers = in(reg) cpu.regs.as_ptr(), options(nostack));
    }
}

/// Call within the owning batch after rejecting register operands.
/// Read the current bytes and GPRs. A failed proof consumes no EIP.
/// Keep the EA operation and its scratch result in a single asm block.
#[cfg(any(chip_decode, all(feature = "r86chip-native", target_arch = "riscv32")))]
#[inline(always)]
pub(crate) fn ea(modrm: u8, eip: u32, address16: bool) -> Option<(u32, u32)> {
    #[inline(always)]
    fn read<const FORM: u32>(modrm: u8, eip: u32) -> Option<(u32, u32)> {
        let offset: u32;
        let info: u32;
        unsafe {
            core::arch::asm!(
                ".insn r 0x7b, 0, {form}, {offset}, {modrm}, {eip}",
                ".insn r 0x7b, 1, 0, {info}, x0, x0",
                form = const FORM, offset = lateout(reg) offset, info = lateout(reg) info,
                modrm = in(reg) u32::from(modrm), eip = in(reg) eip,
                options(nostack, readonly),
            );
        }
        if (info as i32) < 0 {
            None
        } else {
            Some((offset, info))
        }
    }

    #[cfg(chip_decode)]
    if address16 {
        read::<2>(modrm, eip)
    } else {
        read::<3>(modrm, eip)
    }
    #[cfg(not(chip_decode))]
    if address16 {
        None
    } else {
        read::<0>(modrm, eip)
    }
}

/// A single bare-metal CPU owns the window during an interpreter batch.
/// It carries no bytes, register frame, segment state or JIT permissions.
#[cfg(chip_jit)]
pub(crate) mod window {
    use core::arch::asm;

    #[inline(always)]
    pub fn publish(first: u32, backing: u32, len: u16, default16: bool) {
        // SAFETY: the ISS defines both words. The software cursor has
        // already qualified this page and bounded the count by 4096.
        unsafe {
            asm!(
                ".insn r 0x53, 3, 0, x0, {first}, {bias}",
                ".insn r 0x53, 4, 0, x0, {len}, {default16}",
                first = in(reg) first, bias = in(reg) backing.wrapping_sub(first),
                len = in(reg) u32::from(len), default16 = in(reg) u32::from(default16),
                options(nostack, nomem)
            );
        }
    }

    #[inline(always)]
    pub fn clear() {
        // SAFETY: zero bytes revoke every address.
        unsafe { asm!(".insn r 0x53, 4, 0, x0, x0, x0", options(nostack, nomem)) }
    }

    #[cfg(chip_decode)]
    #[inline(always)]
    pub fn save(len: u16, default16: bool) {
        // The current RAM window came from a live software fetch-cache row.
        // A cursor clear revokes all copies, including after a colliding fill.
        unsafe {
            asm!(".insn r 0x53, 4, 1, x0, {len}, {default16}",
                len = in(reg) u32::from(len), default16 = in(reg) u32::from(default16),
                options(nostack, nomem));
        }
    }

    #[cfg(chip_decode)]
    #[inline(always)]
    pub fn recall(eip: u32) -> Option<crate::x86::BackingToken> {
        let pointer: u32;
        // Reinstall a still-authorized span for subsequent operands in this
        // batch. The software cursor can republish its own span at reentry.
        unsafe {
            asm!(".insn r 0x53, 0, 1, {pointer}, {eip}, x0",
                pointer = lateout(reg) pointer, eip = in(reg) eip, options(nostack, nomem));
        }
        (pointer != 0).then_some(crate::x86::BackingToken(u64::from(pointer)))
    }

    #[cfg(chip_decode)]
    #[inline(always)]
    pub fn opcode(eip: u32) -> Option<u32> {
        // A recalled span carries its original CS default. Decode
        // fresh bytes from it before entering the software fetch path.
        bytes::<true>(eip).or_else(|| {
            recall(eip)?;
            bytes::<true>(eip)
        })
    }

    #[cfg(chip_decode)]
    #[inline(always)]
    pub fn bytes<const OPCODE: bool>(eip: u32) -> Option<u32> {
        let value: u32;
        // SAFETY: the cursor covers plain memory. This is a fresh read
        // at each use, including after a store into the code page.
        unsafe {
            asm!(
                ".insn r 0x53, 7, {op}, {value}, {eip}, x0",
                op = const OPCODE as u32, value = lateout(reg) value, eip = in(reg) eip,
                options(nostack, readonly)
            );
        }
        ((value as i32) >= 0).then_some(value)
    }

    #[inline(always)]
    pub fn lookup<const WIDTH: u32>(eip: u32) -> Option<crate::x86::BackingToken> {
        let pointer: u32;
        // SAFETY: XWADDR performs bounded arithmetic on the current cursor.
        // The caller does the actual read, including after a code write.
        unsafe {
            asm!(
                ".insn r 0x53, {width}, 0, {pointer}, {eip}, x0",
                width = const WIDTH, pointer = lateout(reg) pointer, eip = in(reg) eip,
                options(nostack, nomem)
            );
        }
        (pointer != 0).then_some(crate::x86::BackingToken(u64::from(pointer)))
    }
}

/// Evaluate the instruction byte's low nibble against live interpreter
/// EFLAGS. No synchronization with a native block's status is needed.
#[cfg(all(feature = "r86chip-flags", target_arch = "riscv32"))]
#[inline(always)]
pub(crate) fn condition(flags: u32, opcode: u8) -> bool {
    let taken: u32;
    // SAFETY: XCOND.R reads two integer registers and writes a boolean.
    unsafe {
        core::arch::asm!(
            ".insn r 0x0b, 7, 1, {result}, {flags}, {opcode}",
            result = lateout(reg) taken, flags = in(reg) flags, opcode = in(reg) u32::from(opcode),
            options(nostack, nomem, pure),
        );
    }
    taken != 0
}

/// Nonzero masked SHL/SHR/SAR. Keep the new flags private until the
/// destination write succeeds. Narrow inputs are already right justified.
#[cfg(chip_decode)]
#[inline(always)]
pub(crate) fn shift<const LANE: u32>(lhs: u32, op: u8, count: u8, previous: u32) -> (u32, u32) {
    #[inline(always)]
    fn run<const LANE: u32, const KIND: u32>(lhs: u32, count: u8, previous: u32) -> (u32, u32) {
        let (value, flags);
        // XSH writes value before XFGET consumes previous.
        unsafe {
            core::arch::asm!(
                ".insn r 0x3b, {kind}, {form}, {value}, {lhs}, {count}",
                ".insn r 0x0b, 5, 0, {flags}, {previous}, x0",
                kind = const KIND, form = const (LANE << 1),
                value = out(reg) value, flags = lateout(reg) flags,
                lhs = in(reg) lhs, count = in(reg) u32::from(count),
                previous = in(reg) (previous | 2), options(nostack, nomem),
            );
        }
        (value, flags)
    }
    match op {
        5 => run::<LANE, 1>(lhs, count, previous),
        7 => run::<LANE, 2>(lhs, count, previous),
        _ => run::<LANE, 0>(lhs, count, previous),
    }
}

/// Compute EFLAGS in a single asm block. Load CF only when it is consumed
/// or preserved. XALU.C discards the already computed result and XFGET
/// merges status into the control flags. Use only in the interpreter,
/// outside any resident bank-1 invocation.
#[cfg(all(feature = "r86chip-flags", target_arch = "riscv32"))]
#[inline(always)]
pub(crate) fn flags<const WIDTH: u32, const OP: u32>(
    lhs: u32,
    rhs: u32,
    carry: u32,
    previous: u32,
) -> u32 {
    let status;
    unsafe {
        if OP == 2 || OP == 3 || OP & 32 != 0 {
            core::arch::asm!(
                ".insn r 0x0b, 4, 0, x0, {carry}, x0",
                ".insn r 0x0b, {width}, {op}, x0, {lhs}, {rhs}",
                ".insn r 0x0b, 5, 0, {status}, {previous}, x0",
                width = const WIDTH, op = const (OP | 8),
                lhs = in(reg) lhs, rhs = in(reg) rhs, carry = in(reg) carry,
                previous = in(reg) previous, status = lateout(reg) status, options(nostack, nomem),
            );
        } else {
            core::arch::asm!(
                ".insn r 0x0b, {width}, {op}, x0, {lhs}, {rhs}",
                ".insn r 0x0b, 5, 0, {status}, {previous}, x0",
                width = const WIDTH, op = const (OP | 8),
                lhs = in(reg) lhs, rhs = in(reg) rhs,
                previous = in(reg) previous, status = lateout(reg) status, options(nostack, nomem),
            );
        }
    }
    status
}

/// Firmware observation counters, not architectural CPU state or guest time.
/// Only r86chip builds contain them. Native counts include the instructions
/// maintaining these counters; no work is subtracted from acceptance results.
#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    pub(crate) attempts: u64,
    pub fault_attempts: u64,
    pub repeat_chunks: u64,
    pub halted_polls: u64,
}

impl Counts {
    pub const ZERO: Self = Self {
        attempts: 0,
        fault_attempts: 0,
        repeat_chunks: 0,
        halted_polls: 0,
    };

    /// Subtract rare incomplete attempts only when observing a batch.
    /// Counters can wrap independently without changing a measured delta.
    pub fn completed(&self) -> u64 {
        self.attempts
            .wrapping_sub(self.fault_attempts)
            .wrapping_sub(self.repeat_chunks)
            .wrapping_sub(self.halted_polls)
    }
}

#[cfg(test)]
mod tests {
    use crate::x86::{Bus, Cpu, MemError, PhysAddr};
    struct Ram(alloc::vec::Vec<u8>);
    impl Bus for Ram {
        fn read_phys_u8(&mut self, addr: PhysAddr) -> Result<u8, MemError> {
            self.0
                .get(addr.0 as usize)
                .copied()
                .ok_or(MemError::OutOfRange { addr })
        }
        fn probe_phys_write_u8(&mut self, addr: PhysAddr) -> Result<(), MemError> {
            if addr.0 < self.0.len() as u64 {
                Ok(())
            } else {
                Err(MemError::OutOfRange { addr })
            }
        }
        fn write_phys_u8(&mut self, addr: PhysAddr, value: u8) -> Result<(), MemError> {
            self.probe_phys_write_u8(addr)?;
            self.0[addr.0 as usize] = value;
            Ok(())
        }
    }
    #[test]
    fn completion_counts_exclude_rep_chunks_faults_and_halted_polling() {
        use crate::x86::{Interpreter, Reg32};
        let mut cpu = Cpu::new();
        cpu.enter_protected_flat(0, 0);
        let mut ram = Ram(alloc::vec![0; 0x5000]);
        ram.0[..4].copy_from_slice(&[0xf3, 0xaa, 0xeb, 0xfe]);
        cpu.set_reg(
            Reg32::Ecx,
            crate::x86::interp::MAX_STRING_REPEAT_UNITS_PER_STEP + 2,
        );
        cpu.set_reg(Reg32::Edi, 0x1000);
        Interpreter::step(&mut cpu, &mut ram).unwrap();
        assert_eq!(
            (
                cpu.eip,
                cpu.chip_counts.completed(),
                cpu.chip_counts.repeat_chunks
            ),
            (0, 0, 1)
        );
        Interpreter::step(&mut cpu, &mut ram).unwrap();
        assert_eq!(
            (cpu.eip, cpu.chip_counts.completed(), cpu.reg(Reg32::Ecx)),
            (2, 1, 0)
        );
        Interpreter::step(&mut cpu, &mut ram).unwrap(); // completed self-branch
        assert_eq!((cpu.eip, cpu.chip_counts.completed()), (2, 2));
        ram.0[2] = 0xf4;
        Interpreter::step(&mut cpu, &mut ram).unwrap(); // executing HLT counts once
        Interpreter::step(&mut cpu, &mut ram).unwrap(); // waiting while halted does not
        assert_eq!(
            (cpu.chip_counts.completed(), cpu.chip_counts.halted_polls),
            (3, 1)
        );
        cpu.halted = false;
        ram.0[3..5].copy_from_slice(&[0xf0, 0x90]); // invalid LOCK NOP
        assert!(Interpreter::step(&mut cpu, &mut ram).is_err());
        assert_eq!(
            (cpu.chip_counts.completed(), cpu.chip_counts.fault_attempts),
            (3, 1)
        );
    }

    #[test]
    fn batched_completion_counts_include_hlt_once_and_rep_once() {
        use crate::x86::{BatchStop, Interpreter, Reg32};
        let mut cpu = Cpu::new();
        cpu.enter_protected_flat(0, 0);
        let mut ram = Ram(alloc::vec![0; 0x5000]);
        ram.0[..5].copy_from_slice(&[0x90, 0xf3, 0xaa, 0x90, 0xf4]);
        cpu.set_reg(
            Reg32::Ecx,
            2 * crate::x86::interp::MAX_STRING_REPEAT_UNITS_PER_STEP + 1,
        );
        cpu.set_reg(Reg32::Edi, 0x1000);
        // Exercise cumulative observations across counter wrap as well as
        // multiple incomplete and complete operations in one execution batch.
        cpu.chip_counts.attempts = u64::MAX - 5;
        cpu.chip_counts.repeat_chunks = u64::MAX - 1;
        assert_eq!(cpu.chip_counts.completed(), u64::MAX - 3);
        let result = Interpreter::run_batch(&mut cpu, &mut ram, 0, 64);
        assert!(matches!(result.stop, BatchStop::Step { .. }));
        assert_eq!((result.ran, cpu.tsc(), cpu.eip), (6, 6, 5));
        assert_eq!(cpu.chip_counts.completed(), 0); // NOP, REP, NOP, HLT
        assert_eq!(cpu.chip_counts.repeat_chunks, 0); // two incomplete chunks
        assert_eq!(cpu.reg(Reg32::Ecx), 0);
        assert!(cpu.halted);
        assert_eq!(Interpreter::run_batch(&mut cpu, &mut ram, 6, 0).ran, 0);
        assert_eq!(cpu.chip_counts.halted_polls, 0);
        assert_eq!(Interpreter::run_batch(&mut cpu, &mut ram, 6, 64).ran, 1);
        assert_eq!(
            (cpu.chip_counts.completed(), cpu.chip_counts.halted_polls),
            (0, 1)
        );
    }

    #[test]
    fn fault_after_completed_instructions_does_not_discard_their_count() {
        use crate::x86::{BatchStop, Interpreter};
        let mut cpu = Cpu::new();
        cpu.enter_protected_flat(0, 0);
        let mut ram = Ram(alloc::vec![0x90, 0x90, 0xf0, 0x90]);
        let result = Interpreter::run_batch(&mut cpu, &mut ram, 0, 64);
        assert!(matches!(result.stop, BatchStop::Step { .. }));
        assert_eq!(result.ran, 3);
        assert_eq!(
            (cpu.chip_counts.completed(), cpu.chip_counts.fault_attempts),
            (2, 1)
        );
    }
}
