//! Run the same x86 bytes through the interpreter and one native block. The
//! interpreter is the oracle for registers, all EFLAGS bits and EIP; inputs
//! cover carries, overflow, parity, partial registers and untouched flags.
//! Run under `qemu-arm -cpu arm11mpcore` to reject non-ARMv6K encodings.

use super::asm::{Assembler, Cond, Dp, LR, Operand, R0, R1, R2, R12, Reg, Shift};
use super::code::Arena;
use super::compile::{self, Frame, STACK_FACT};
use crate::x86::jit::decode;
use crate::x86::{BatchStop, Bus, Cpu, Interpreter, MemError, PhysAddr};
use alloc::vec::Vec;

struct Bytes(Vec<u8>);

impl Bus for Bytes {
    fn probe_phys_write_u8(&mut self, addr: PhysAddr) -> Result<(), MemError> {
        self.0
            .get(addr.0 as usize)
            .map(|_| ())
            .ok_or(MemError::OutOfRange { addr })
    }
    fn read_phys_u8(&mut self, addr: PhysAddr) -> Result<u8, MemError> {
        self.0
            .get(addr.0 as usize)
            .copied()
            .ok_or(MemError::OutOfRange { addr })
    }
    fn write_phys_u8(&mut self, addr: PhysAddr, value: u8) -> Result<(), MemError> {
        *self
            .0
            .get_mut(addr.0 as usize)
            .ok_or(MemError::OutOfRange { addr })? = value;
        Ok(())
    }
}

const ALL_FACTS: u32 = 0b1101 | 0b1101 << 8 | STACK_FACT;
const STATUS: u32 = 0x8d5;

#[test]
fn arm_cold_pm32_follows_untaken_jcc_until_a_transfer_page_or_budget_boundary() {
    for (start, bytes, budget, expected_steps, expected_eip) in [
        // XOR sets ZF. Skip the JNZ exit, execute INC, then take the next JNZ.
        (
            0x100,
            &[0x31, 0xc0, 0x75, 2, 0x40, 0x75, 2][..],
            16,
            4,
            0x109,
        ),
        // Near JZ in both operand sizes, followed by a short JMP.
        (0x100, &[0x0f, 0x84, 2, 0, 0, 0, 0xeb, 0][..], 16, 2, 0x108),
        (0x100, &[0x66, 0x0f, 0x84, 2, 0, 0xeb, 0][..], 16, 2, 0x107),
        (0x100, &[0x0f, 0x85, 2, 0, 0, 0][..], 16, 1, 0x108),
        (0x100, &[0x66, 0x0f, 0x85, 2, 0][..], 16, 1, 0x107),
        (0x100, &[0x74, 2, 0x40, 0x40][..], 2, 2, 0x103),
        (0xffe, &[0x74, 2, 0x40][..], 16, 1, 0x1000),
        (0xffe, &[0x40, 0x40, 0x40][..], 16, 2, 0x1000),
    ] {
        let mut bus = Bytes(alloc::vec![0; 0x2000]);
        bus.0[start..start + bytes.len()].copy_from_slice(bytes);
        let mut cpu = Cpu::new();
        cpu.enter_protected_flat(start as u32, 0);
        let mut reference = cpu.clone();
        let batch = Interpreter::run_cold(&mut cpu, &mut bus, 0, budget);
        assert_eq!(
            (batch.ran, batch.stop, cpu.eip),
            (expected_steps, BatchStop::Budget, expected_eip)
        );
        for step in 0..expected_steps {
            assert_eq!(Interpreter::run_one(&mut reference, &mut bus, step).ran, 1);
        }
        assert_eq!(
            (cpu.regs, cpu.effective_eflags(), cpu.tsc()),
            (
                reference.regs,
                reference.effective_eflags(),
                reference.tsc()
            )
        );
    }
}

fn initial(seed: u32) -> Cpu {
    let mut cpu = Cpu::new();
    cpu.enter_protected_flat(0x100, 0);
    let edges = [
        0,
        1,
        0x7f,
        0x80,
        0xff,
        0x7fff,
        0x8000,
        0xffff,
        0x7fff_ffff,
        0x8000_0000,
        u32::MAX,
        0x1234_5678,
        0x10,
    ];
    let mut random = seed.wrapping_mul(0x9e37_79b9).wrapping_add(17);
    for (index, register) in cpu.regs.iter_mut().enumerate() {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        *register = if seed < 2 * edges.len() as u32 {
            edges[(seed as usize + index * 3) % edges.len()]
        } else {
            random
        };
    }
    // Includes flags these operations never modify, and both incoming carries.
    cpu.replace_eflags(0x2402 | (seed.wrapping_mul(0x155) & STATUS) | (seed & 4) << 8);
    cpu
}

struct Fixture {
    _arena: Arena,
    entry: usize,
    dispatch: usize,
    guard_exit: u32,
    miss: u32,
    block: usize,
    count: u32,
    /// Empty dispatch plane: every chained exit returns to the test.
    table: Vec<[u32; 2]>,
}

impl Fixture {
    fn new(bytes: &[u8]) -> Self {
        let decoded = decode::block_arm(bytes, 0x100, 64);
        Self::from_block(bytes, decoded, ALL_FACTS)
    }

    fn from_block(bytes: &[u8], decoded: decode::Block, facts: u32) -> Self {
        assert_eq!(decoded.byte_len, bytes.len(), "decode {bytes:02x?}");
        let compiled =
            compile::block(&decoded, facts).unwrap_or_else(|| panic!("native block {bytes:02x?}"));
        assert_eq!(
            compiled.instructions as usize,
            decoded.instructions.len(),
            "partial block {bytes:02x?}"
        );
        let mut arena = Arena::new(1 << 16).unwrap();
        let shared = compile::shared();
        let entry = arena.publish(&shared.words).unwrap().unwrap();
        let block = arena.publish(&compiled.words).unwrap().unwrap();
        let miss = (entry + shared.miss * 4) as u32;
        Self {
            _arena: arena,
            entry,
            dispatch: entry + shared.dispatch * 4,
            guard_exit: (entry + shared.guard_exit * 4) as u32,
            miss,
            block,
            count: compiled.instructions,
            table: alloc::vec![[0, miss]; 1 << compile::TABLE_BITS],
        }
    }

    /// Execute from `cpu`'s state with `budget`; returns the frame and the
    /// number of completed instructions.
    fn run_with(&self, cpu: &mut Cpu, budget: u32) -> (Frame, u32) {
        let mut frame = Frame {
            regs: cpu.regs,
            eip: cpu.eip,
            remaining: budget,
            table: self.table.as_ptr() as usize as u32,
            dispatch: self.dispatch as u32,
            boundary: self.miss,
            guard_exit: self.guard_exit,
            popf_mask: crate::x86::interp::popfd_change_mask(cpu).unwrap_or(0),
            ..Frame::default()
        };
        frame.set_eflags(cpu.effective_eflags());
        let (tlb, state) = cpu.translation_cache.jit_view();
        frame.tlb = tlb as usize as u32;
        frame.tlb_state = state as u32;
        // The test owns the arena, table, frame and any installed RAM grants.
        unsafe {
            let entry: unsafe extern "C" fn(*mut Frame, usize) = core::mem::transmute(self.entry);
            entry(&mut frame, self.block);
        }
        let executed = budget - frame.remaining;
        (frame, executed)
    }

    fn run(&self, cpu: &mut Cpu) -> Frame {
        let (frame, executed) = self.run_with(cpu, self.count);
        if frame.exit == compile::EXIT_BOUNDARY {
            assert_eq!(executed, self.count);
        }
        frame
    }
}

#[test]
fn arm_jit_kernel_stack_and_flags_match_interpretation() {
    use crate::x86::LinearAddr;
    use crate::x86::cpu::{EFLAGS_IF, SegmentCache, SegmentReg};
    use crate::x86::mem::BackingToken;

    for bytes in [&[0x60][..], &[0x61], &[0x9c], &[0x9d], &[0xfa], &[0xfb]] {
        let fixture = Fixture::new(bytes);
        for (ring, iopl) in [(0, 0), (3, 0), (3, 3)] {
            for interrupt in [0, EFLAGS_IF] {
                let mut cpu = initial(19);
                cpu.set_seg_cache(
                    SegmentReg::Cs,
                    SegmentCache::new(8 | ring, 0, u32::MAX, 0xc09b | (ring << 5)),
                );
                cpu.regs[4] = 0x1081; // ARMv6 permits unaligned scalar words.
                let flags = 0x0001_0897 | (iopl << 12) | interrupt;
                cpu.replace_eflags(flags);
                let mut oracle = cpu.clone();
                let mut reference = Bytes((0..0x2000).map(|i| (i ^ (i >> 4)) as u8).collect());
                reference.0[0x100] = bytes[0];
                let image = 0x0025_7cd7u32; // RF, IOPL and status bits, TF and IF clear.
                reference.0[0x1081..0x1085].copy_from_slice(&image.to_le_bytes());
                let mut memory = reference.0.clone();
                cpu.fill_cached_write_translation(
                    LinearAddr(0x1000),
                    BackingToken(memory[0x1000..].as_mut_ptr() as usize as u64),
                    ring == 3,
                );
                let (frame, ran) = fixture.run_with(&mut cpu, 1);
                if ring > iopl as u16 && matches!(bytes[0], 0xfa | 0xfb) {
                    assert_eq!(
                        (ran, frame.exit, frame.eip),
                        (0, compile::EXIT_INTERPRET, 0x100)
                    );
                    assert_eq!(frame.eflags(), flags);
                    continue;
                }
                let expected = Interpreter::run_one(&mut oracle, &mut reference, 0);
                assert_eq!(ran as u64, expected.ran);
                assert_eq!(
                    (frame.eip, frame.regs, frame.eflags()),
                    (oracle.eip, oracle.regs, oracle.effective_eflags()),
                    "opcode {:02x} ring {ring}",
                    bytes[0]
                );
                assert_eq!(memory, reference.0);
                if bytes[0] == 0xfb {
                    assert_eq!(
                        frame.exit == compile::EXIT_STI_SHADOW,
                        oracle.interrupt_shadow()
                    );
                }
            }
        }
    }
}

#[test]
fn arm_jit_stack_runs_match_scalar_order_and_esp() {
    use crate::x86::LinearAddr;
    use crate::x86::mem::BackingToken;

    for bytes in [
        // PUSH ESP; PUSH imm32; PUSH ESP; PUSH -1; POP EDX; POP ECX; POP EAX.
        &[
            0x54, 0x68, 0x78, 0x56, 0x34, 0x12, 0x54, 0x6a, 0xff, 0x5a, 0x59, 0x58,
        ][..],
        // The same destination can be overwritten. INC and DEC delimit runs.
        &[0x40, 0x53, 0x50, 0x56, 0x58, 0x58, 0x59, 0x49],
        // POP ESP replaces the stack pointer before the last two POPs.
        &[0x58, 0x59, 0x5c, 0x5a, 0x5b],
        // PUSH [ESP] must see the two preceding stores.
        &[0x50, 0x51, 0xff, 0x34, 0x24, 0x52, 0x53],
    ] {
        let fixture = Fixture::new(bytes);
        let mut cpu = initial(19);
        cpu.regs[4] = 0x1081;
        let mut reference = Bytes((0..0x2000).map(|i| (i ^ (i >> 4)) as u8).collect());
        reference.0[0x100..0x100 + bytes.len()].copy_from_slice(bytes);
        reference.0[0x1089..0x108d].copy_from_slice(&0x1183u32.to_le_bytes());
        let mut oracle = cpu.clone();
        let mut memory = reference.0.clone();
        let page = BackingToken(memory[0x1000..].as_mut_ptr() as usize as u64);
        if bytes[0] == 0x58 {
            cpu.fill_cached_read_translation(LinearAddr(0x1000), page, false);
        } else {
            cpu.fill_cached_write_translation(LinearAddr(0x1000), page, false);
        }
        let (frame, ran) = fixture.run_with(&mut cpu, fixture.count);
        assert_eq!(ran, fixture.count, "{bytes:02x?}");
        let expected = Interpreter::run_batch(&mut oracle, &mut reference, 0, u64::from(ran));
        assert_eq!(expected.stop, BatchStop::Budget);
        assert_eq!(frame.regs, oracle.regs);
        assert_eq!(frame.eip, oracle.eip);
        assert_eq!(frame.eflags() | 2, oracle.effective_eflags());
        assert_eq!(memory, reference.0);
    }
}

#[test]
fn arm_jit_stack_run_miss_refunds_the_whole_run() {
    use crate::x86::LinearAddr;
    use crate::x86::mem::BackingToken;

    // The INC before the first stack operation commits on every guard miss.
    for (bytes, esp, writable) in [
        ([0x40, 0x50, 0x51], 0x1004, true),
        ([0x40, 0x58, 0x59], 0x1ffc, false),
        ([0x40, 0x50, 0x51], 0x1010, false),
    ] {
        let mut cpu = initial(19);
        cpu.regs[4] = esp;
        let mut reference = Bytes(alloc::vec![0; 0x2000]);
        reference.0[0x100..0x103].copy_from_slice(&bytes);
        let mut oracle = cpu.clone();
        Interpreter::run_one(&mut oracle, &mut reference, 0);
        let mut memory = reference.0.clone();
        let page = BackingToken(memory[0x1000..].as_mut_ptr() as usize as u64);
        if writable {
            cpu.fill_cached_write_translation(LinearAddr(0x1000), page, false);
        } else {
            cpu.fill_cached_read_translation(LinearAddr(0x1000), page, false);
        }
        let (frame, ran) = Fixture::new(&bytes).run_with(&mut cpu, 3);
        assert_eq!(
            (frame.exit, ran, frame.eip),
            (compile::EXIT_INTERPRET, 1, 0x101)
        );
        assert_eq!(frame.regs, oracle.regs);
        assert_eq!(frame.eflags() | 2, oracle.effective_eflags());
        assert_eq!(memory, reference.0);
    }
}

#[test]
fn arm_jit_stack_guards_precede_effects() {
    use crate::x86::LinearAddr;
    use crate::x86::mem::BackingToken;

    for (opcode, esp, image) in [
        (0x60, 0x1008, 0u32),
        (0x61, 0x1ff0, 0),
        (0x9d, 0x1100, 1 << 8),
        (0x9d, 0x1100, 1 << 9),
    ] {
        let mut cpu = initial(3);
        cpu.replace_eflags(2);
        cpu.regs[4] = esp;
        let mut memory = alloc::vec![0x5a; 0x3000];
        memory[esp as usize..esp as usize + 4].copy_from_slice(&image.to_le_bytes());
        let untouched = memory.clone();
        let first_page = if opcode == 0x60 { 0 } else { 0x1000 };
        cpu.fill_cached_write_translation(
            LinearAddr(first_page),
            BackingToken(memory[first_page as usize..].as_mut_ptr() as usize as u64),
            false,
        );
        let (frame, ran) = Fixture::new(&[opcode]).run_with(&mut cpu, 1);
        assert_eq!(
            (ran, frame.exit, frame.eip),
            (0, compile::EXIT_INTERPRET, 0x100)
        );
        assert_eq!((frame.regs, frame.eflags()), (cpu.regs, 2));
        assert_eq!(memory, untouched);
    }
}

#[cfg(arm32_pm16)]
#[test]
fn arm_jit_pm16_carry_rotates_and_loop_counts_match_interpreter() {
    use crate::x86::cpu::{SegmentCache, SegmentReg};
    for bytes in [
        &[0xd0, 0xd0][..],
        &[0xd0, 0xdc],
        &[0xd1, 0xd3],
        &[0xd1, 0xda],
        &[0xe0, 0x10],
        &[0xe1, 0x10],
        &[0xe2, 0x10],
        &[0x67, 0xe2, 0x10],
    ] {
        let decoded = decode::block_arm_code16(bytes, 0x100, 1);
        let fixture = Fixture::from_block(bytes, decoded, compile::CODE16 | 0xffff0000);
        let mut mem = Bytes(alloc::vec![0; 0x1000]);
        mem.0[0x100..0x100 + bytes.len()].copy_from_slice(bytes);
        for seed in 0..64 {
            let mut cpu = initial(seed);
            cpu.set_seg_cache(SegmentReg::Cs, SegmentCache::new(8, 0, 0xffff, 0x9b));
            cpu.set_seg_cache(SegmentReg::Ss, SegmentCache::new(16, 0, 0xffff, 0x93));
            cpu.regs[1] = [0, 1, 2, 0x43210001][seed as usize % 4];
            let mut oracle = cpu.clone();
            let got = fixture.run(&mut cpu);
            assert_eq!(
                Interpreter::run_batch(&mut oracle, &mut mem, 0, 1).stop,
                BatchStop::Budget
            );
            assert_eq!(
                (got.eip, got.regs, got.eflags() | 2),
                (oracle.eip, oracle.regs, oracle.effective_eflags()),
                "{bytes:02x?} seed={seed}"
            );
        }
    }
}

fn compare(bytes: &[u8], seeds: u32) {
    let fixture = Fixture::new(bytes);
    let count = u64::from(fixture.count);
    let mut memory = Bytes(alloc::vec![0; 0x10000]);
    memory.0[0x100..0x100 + bytes.len()].copy_from_slice(bytes);
    for seed in 0..seeds {
        let mut expected = initial(seed);
        let mut start = expected.clone();
        let actual = fixture.run(&mut start);
        let stop = Interpreter::run_batch(&mut expected, &mut memory, 0, count).stop;
        assert_eq!(stop, BatchStop::Budget, "{bytes:02x?}");
        assert_eq!(
            actual.exit,
            compile::EXIT_BOUNDARY,
            "seed={seed} bytes={bytes:02x?}"
        );
        assert_eq!(actual.regs, expected.regs, "seed={seed} bytes={bytes:02x?}");
        assert_eq!(
            actual.eflags() | 2,
            expected.effective_eflags(),
            "seed={seed} bytes={bytes:02x?} start={:#x}",
            initial(seed).effective_eflags()
        );
        assert_eq!(actual.eip, expected.eip, "seed={seed} bytes={bytes:02x?}");
    }
}

#[test]
fn encodings_are_armv6k() {
    // Spot-check against the ARM ARM; QEMU's arm11mpcore model rejects
    // ARMv6T2/ARMv7 encodings at execution time.
    let mut a = Assembler::new();
    a.dp(Dp::Add, true, R0, R1, Operand::Reg(R12, Shift::Lsl(24)));
    a.mov_imm(R0, 0x1234_5678);
    a.mov_cond(Cond::Ne, R1, Operand::Imm(0xff00));
    a.extend(8, false, R0, Reg(4), 8);
    a.pkhbt(Reg(4), R0, Reg(4));
    a.pkhtb16(Reg(4), Reg(4), R0);
    a.ldrd(R2, LR, 64);
    let words = a.finish().unwrap();
    assert_eq!(
        &words[..],
        &[
            0xe091_0c0c,
            0xe59f_0010,
            0x13a0_1cff,
            0xe6ef_0474,
            0xe680_4014,
            0xe684_4850,
            0xe1ce_24d0,
            0x1234_5678
        ]
    );
}

#[test]
fn register_alu_matches_interpreter() {
    for op in [0x00, 0x08, 0x10, 0x18, 0x20, 0x28, 0x30, 0x38] {
        for (dst, src) in [(0, 1), (2, 2), (3, 6), (7, 4), (5, 0)] {
            let modrm = 0xc0 | src << 3 | dst;
            compare(&[op | 1, modrm], 40);
            compare(&[op | 3, modrm], 40);
            // Narrow ADC/SBB stay interpreted.
            if !matches!(op, 0x10 | 0x18) {
                compare(&[0x66, op | 1, modrm], 40);
                compare(&[op, modrm], 40);
            }
        }
        compare(&[op | 5, 0x78, 0x56, 0x34, 0x12], 30);
        compare(&[0x83, 0xc0 | op | 1, 0x80], 30);
        compare(&[0x81, 0xc0 | op | 3, 0x01, 0x00, 0x00, 0x80], 30);
        if !matches!(op, 0x10 | 0x18) {
            compare(&[op | 4, 0x7f], 30);
            compare(&[0x80, 0xc0 | op | 4, 0x81], 30);
            compare(&[0x66, 0x81, 0xc0 | op | 6, 0x34, 0x92], 30);
        }
    }
    for modrm in [0xc0, 0xc8, 0xe3, 0xfc] {
        compare(&[0x85, modrm], 30);
        compare(&[0x84, modrm], 30);
        compare(&[0xa9, 0x00, 0x80, 0x00, 0x00], 10);
        compare(&[0xa8, 0x81], 10);
    }
}

#[test]
fn carry_chains_and_partial_flag_writers_match_interpreter() {
    let sequences: &[&[u8]] = &[
        &[0x01, 0xc8, 0x11, 0xd3],                   // add eax,ecx; adc ebx,edx
        &[0x29, 0xc8, 0x19, 0xd3],                   // sub; sbb
        &[0x01, 0xc8, 0x19, 0xd3],                   // add; sbb
        &[0x29, 0xc8, 0x11, 0xd3],                   // sub; adc
        &[0x40, 0x11, 0xd3],                         // inc eax; adc
        &[0x39, 0xc8, 0x48, 0x19, 0xd3],             // cmp; dec eax; sbb
        &[0x01, 0xc8, 0x41, 0x42],                   // add; inc ecx; inc edx
        &[0x21, 0xc8, 0x11, 0xd3],                   // and; adc
        &[0xf9, 0x11, 0xd3],                         // stc; adc
        &[0xf8, 0x19, 0xd3],                         // clc; sbb
        &[0xf5, 0x11, 0xd3],                         // cmc; adc
        &[0x01, 0xc8, 0xf5],                         // add; cmc
        &[0x29, 0xc8, 0xf5],                         // sub; cmc
        &[0xfe, 0xc4, 0xfe, 0xcb],                   // inc ah; dec bl
        &[0x66, 0x40, 0x66, 0x4b],                   // inc ax; dec bx
        &[0xf7, 0xd8, 0xf6, 0xdc],                   // neg eax; neg ah
        &[0x66, 0xf7, 0xdb],                         // neg bx
        &[0xf7, 0xd0, 0xf6, 0xd4, 0x66, 0xf7, 0xd1], // not
        &[0xfc, 0xfd, 0xfc],                         // cld; std; cld
    ];
    for sequence in sequences {
        compare(sequence, 60);
    }
}

#[test]
fn conditions_branch_set_and_move_like_the_interpreter() {
    for cc in 0..16u8 {
        for writer in [
            &[0x39, 0xc8][..],
            &[0x01, 0xc8],
            &[0x85, 0xc8],
            &[0x48],
            &[0x40],
            &[0xf9],
            &[0xd1, 0xe0],
        ] {
            let mut setcc = writer.to_vec();
            setcc.extend([0x0f, 0x90 | cc, 0xc2, 0x0f, 0x90 | cc, 0xf7]);
            compare(&setcc, 30);
            let mut cmov = writer.to_vec();
            cmov.extend([0x0f, 0x40 | cc, 0xde]);
            compare(&cmov, 30);
            let mut branch = writer.to_vec();
            branch.extend([0x70 | cc, 0x10]);
            compare(&branch, 30);
            let mut long = writer.to_vec();
            long.extend([0x0f, 0x80 | cc, 0x00, 0x10, 0x00, 0x00]);
            compare(&long, 20);
        }
        compare(&[0x0f, 0x90 | cc, 0xc0], 30);
    }
    compare(&[0xe3, 0x05], 30);
    compare(&[0xeb, 0xfe], 4);
    compare(&[0xe9, 0x00, 0x00, 0x00, 0x80], 4);
}

#[test]
fn shifts_multiplies_and_bit_operations_match_interpreter() {
    for group in [4, 5, 7] {
        for count in [1, 2, 7, 31] {
            for dst in [0, 3, 7] {
                compare(&[0xc1, 0xc0 | group << 3 | dst, count], 40);
            }
        }
        compare(&[0xd1, 0xc0 | group << 3 | 1], 40);
        compare(&[0xc1, 0xc0 | group << 3, 0], 10);
    }
    // Shifts and rotates by CL, including masked zero counts that keep flags.
    for group in [0, 1, 4, 5, 7] {
        for count in [0, 1, 2, 31, 32, 33, 0xff] {
            for dst in [0, 2, 7] {
                compare(&[0xb1, count, 0xd3, 0xc0 | group << 3 | dst], 30);
                compare(
                    &[0xb1, count, 0x01, 0xd8, 0xd3, 0xc0 | group << 3 | dst],
                    20,
                );
            }
        }
        compare(&[0xd3, 0xc0 | group << 3 | 6], 40);
    }
    for group in [0, 1] {
        for count in [1, 2, 31] {
            compare(&[0xc1, 0xc0 | group << 3 | 3, count], 40);
            compare(
                &[
                    0x01,
                    0xc8,
                    0xc1,
                    0xc0 | group << 3 | 3,
                    count,
                    0x0f,
                    0x92,
                    0xc1,
                ],
                30,
            );
        }
    }
    // Narrow SHL/SHR/SAR, including AH and counts beyond the width.
    for group in [4, 5, 7] {
        for dst in [0, 4, 7] {
            for count in [1, 2, 7, 8, 9, 16, 17, 31] {
                compare(&[0xc0, 0xc0 | group << 3 | dst, count], 30);
                compare(&[0x66, 0xc1, 0xc0 | group << 3 | dst, count], 30);
                compare(&[0xb1, count, 0xd2, 0xc0 | group << 3 | dst], 20);
                compare(&[0xb1, count, 0x66, 0xd3, 0xc0 | group << 3 | dst], 20);
            }
            compare(&[0xd0, 0xc0 | group << 3 | dst, 0x01, 0xd8], 20);
            compare(&[0x66, 0xd1, 0xc0 | group << 3 | dst], 30);
        }
    }
    // SHLD/SHRD by immediate and CL, including dst == src and CL operands;
    // the trailing ADD leaves the shift's own flags dead.
    for op in [0xa4, 0xac] {
        for modrm in [0xd0, 0xc0, 0xc9, 0xc1] {
            for count in [0, 1, 2, 31] {
                compare(&[0x0f, op, modrm, count], 30);
                compare(&[0x0f, op, modrm, count, 0x01, 0xd8], 10);
            }
            for count in [0, 1, 2, 31, 32, 33] {
                compare(&[0xb1, count, 0x0f, op | 1, modrm], 30);
                compare(&[0xb1, count, 0x01, 0xd8, 0x0f, op | 1, modrm], 20);
                compare(&[0xb1, count, 0x0f, op | 1, modrm, 0x01, 0xd8], 10);
            }
        }
    }
    for (dst, src) in [(0, 1), (2, 2), (6, 7)] {
        compare(&[0x0f, 0xaf, 0xc0 | dst << 3 | src], 40);
        compare(&[0x6b, 0xc0 | dst << 3 | src, 0x85], 40);
        compare(&[0x69, 0xc0 | dst << 3 | src, 0x01, 0x00, 0x01, 0x00], 40);
    }
    for src in [0, 1, 2, 3] {
        compare(&[0xf7, 0xe0 | src], 40);
        compare(&[0xf7, 0xe8 | src], 40);
    }
    for op in [0xa3, 0xab, 0xb3, 0xbb] {
        compare(&[0x0f, op, 0xc8], 40);
        compare(&[0x0f, op, 0xd9], 40);
        compare(&[0x66, 0x0f, op, 0xc8], 40);
    }
    for group in 4..8 {
        for bit in [0, 5, 31, 33] {
            compare(&[0x0f, 0xba, 0xc0 | group << 3 | 2, bit], 30);
        }
    }
    for op in [0xbc, 0xbd] {
        compare(&[0x0f, op, 0xc1], 40);
        compare(&[0x0f, op, 0xd2], 40);
    }
}

#[test]
fn moves_extensions_and_exchanges_match_interpreter() {
    let sequences: &[&[u8]] = &[
        &[0x89, 0xc8],
        &[0x88, 0xe0],
        &[0x88, 0xc4],
        &[0x8a, 0xfc],
        &[0x66, 0x89, 0xd8],
        &[0xb4, 0x99, 0xb0, 0x11, 0x66, 0xb9, 0x34, 0x12],
        &[0xbb, 0x78, 0x56, 0x34, 0x12],
        &[0x0f, 0xb6, 0xc4],
        &[0x0f, 0xbe, 0xc4],
        &[0x0f, 0xb7, 0xd9],
        &[0x0f, 0xbf, 0xd9],
        &[0x66, 0x0f, 0xb6, 0xc3],
        &[0x98, 0x66, 0x98, 0x99, 0x66, 0x99],
        &[0x0f, 0xc9, 0x0f, 0xc8],
        &[0x87, 0xd9, 0x91, 0x90],
        &[0x0f, 0xc1, 0xd9],
        &[0x0f, 0xc1, 0xc0],
        &[0x0f, 0xb1, 0xd9],
        &[0x0f, 0xb1, 0xc0],
        &[0x39, 0xc1, 0x0f, 0xb1, 0xd9],
        &[0x8d, 0x44, 0x8b, 0x10],
        &[0x8d, 0x04, 0x05, 0x00, 0x01, 0x00, 0x00],
        &[0x8d, 0x80, 0x78, 0x56, 0x34, 0x12],
        &[0x66, 0x8d, 0x43, 0xff],
        &[0x8d, 0x05, 0x10, 0x00, 0x00, 0x00],
    ];
    for sequence in sequences {
        compare(sequence, 40);
    }
}

#[test]
fn memory_operands_exit_before_the_access_without_a_translation() {
    // INC EAX; MOV EAX,[EBX]; with an empty TLB the block stops at the load.
    let bytes = [0x40, 0x8b, 0x03, 0x89, 0x0a];
    let fixture = Fixture::new(&bytes);
    for seed in 0..8 {
        let mut expected = initial(seed);
        let mut start = expected.clone();
        let actual = fixture.run(&mut start);
        let mut memory = Bytes(alloc::vec![0; 0x10000]);
        memory.0[0x100..0x105].copy_from_slice(&bytes);
        Interpreter::run_batch(&mut expected, &mut memory, 0, 1);
        assert_eq!(actual.exit, compile::EXIT_INTERPRET);
        assert_eq!(actual.regs, expected.regs);
        assert_eq!(actual.eflags() | 2, expected.effective_eflags());
        assert_eq!(actual.eip, 0x101);
    }
    let fixture = Fixture::new(&[0x50]);
    let mut cpu = initial(3);
    let before = cpu.clone();
    let (actual, executed) = fixture.run_with(&mut cpu, 1);
    assert_eq!(
        (actual.exit, executed, actual.regs, actual.eip),
        (compile::EXIT_INTERPRET, 0, before.regs, 0x100)
    );
}

#[test]
fn arm_jit_jcc_chains_both_ways_and_preserves_eip_on_a_miss() {
    // A backward short branch and a near branch with a wide displacement.
    for (bytes, target) in [
        (&[0x75, 0x80][..], 0x82),
        (&[0x0f, 0x85, 0x3a, 0x6a, 0x45, 0x80], 0x8045_6b40),
    ] {
        let next = 0x100 + bytes.len() as u32;
        let mut fixture = Fixture::new(bytes);
        for (eip, opcode) in [(next, 0x40), (target, 0x41)] {
            let block = decode::block_arm(&[opcode], eip, 1);
            let compiled = compile::block(&block, ALL_FACTS).unwrap();
            let code = fixture._arena.publish(&compiled.words).unwrap().unwrap();
            fixture.table[compile::table_slot(eip)] = [eip, code as u32];
        }
        for (zf, eip, reg) in [(0, target, 1), (0x40, next, 0)] {
            let mut cpu = initial(5);
            cpu.replace_eflags(3 | zf);
            let (short, steps) = fixture.run_with(&mut cpu, 1);
            assert_eq!(
                (steps, short.eip, short.exit),
                (1, eip, compile::EXIT_BOUNDARY)
            );
            assert_eq!(short.eflags() | 2, 3 | zf);
            let (full, steps) = fixture.run_with(&mut cpu, 2);
            let mut expected = cpu.regs;
            expected[reg] = expected[reg].wrapping_add(1);
            assert_eq!((steps, full.eip, full.regs), (2, eip + 1, expected));

            // A different EIP in the same slot must not execute its code.
            fixture.table[compile::table_slot(eip)][0] ^= 0x4000_0000;
            let (miss, steps) = fixture.run_with(&mut cpu, 2);
            assert_eq!((steps, miss.eip, miss.regs), (1, eip, cpu.regs));
            assert_eq!(miss.eflags() | 2, 3 | zf);
        }
    }
}

#[test]
fn arm_jit_chained_budget_returns_the_destination_before_its_first_instruction() {
    // Both the inline static edge and the computed edge reach the same target.
    for source in [&[0xeb, 0x1e][..], &[0xff, 0xe2]] {
        let mut fixture = Fixture::new(source);
        let target = 0x120;
        let decoded = decode::block_arm(&[0x40, 0x41, 0x42], target, 3);
        let next = compile::block(&decoded, ALL_FACTS).unwrap();
        let code = fixture._arena.publish(&next.words).unwrap().unwrap();
        fixture.table[compile::table_slot(target)] = [target, code as u32];
        for budget in [1, 2, 3] {
            let mut cpu = initial(5);
            cpu.regs[2] = target;
            let (frame, executed) = fixture.run_with(&mut cpu, budget);
            assert_eq!(
                (frame.exit, frame.eip, executed),
                (compile::EXIT_BOUNDARY, target, 1)
            );
            assert_eq!(frame.regs, cpu.regs);
            assert_eq!(frame.eflags() | 2, cpu.effective_eflags());
        }
    }
}

#[test]
fn blocks_reserve_their_whole_length_from_the_budget() {
    let fixture = Fixture::new(&[0x40, 0x41, 0x42]);
    for budget in [0, 1, 2] {
        let mut cpu = initial(5);
        let before = cpu.clone();
        let (frame, executed) = fixture.run_with(&mut cpu, budget);
        assert_eq!(
            (frame.exit, executed, frame.eip, frame.regs),
            (compile::EXIT_BOUNDARY, 0, 0x100, before.regs)
        );
        assert_eq!(frame.eflags() | 2, before.effective_eflags());
    }
    let mut cpu = initial(5);
    let (frame, executed) = fixture.run_with(&mut cpu, 7);
    assert_eq!((frame.remaining, executed, frame.eip), (4, 3, 0x103));
}
