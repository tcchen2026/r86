//! Differential block tests against the shared interpreter. `ALL` lists them
//! for the bare-metal runner (`esp32/firmware/check.rs`). They started as a
//! copy of the Thumb-2 tests.

use super::arena::Arena;
use super::lower::{self, Frame, STACK_FACT, STACK32_FACT};
use crate::machine::Machine;
use crate::x86::cpu::{SegmentCache, SegmentReg};
use crate::x86::jit::decode;
use crate::x86::{BackingToken, BatchStop, Bus, Cpu, Interpreter, LinearAddr, MemError, PhysAddr};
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

struct Snapshot {
    regs: [u32; 8],
    frame: Frame,
}

impl core::ops::Deref for Snapshot {
    type Target = Frame;

    fn deref(&self) -> &Frame {
        &self.frame
    }
}

struct Fixture {
    _arena: Arena,
    entry: usize,
    dispatch: usize,
    block: usize,
    count: u32,
    /// Empty dispatch plane: every chained exit returns to the test.
    table: Vec<[u32; 2]>,
}

impl Fixture {
    fn new(bytes: &[u8]) -> Self {
        Self::at(bytes, 0x100)
    }

    fn at(bytes: &[u8], eip: u32) -> Self {
        Self::with_facts(bytes, eip, ALL_FACTS)
    }

    fn with_facts(bytes: &[u8], eip: u32, facts: u32) -> Self {
        let decoded = decode::block_extended(bytes, eip, 64);
        assert_eq!(decoded.byte_len, bytes.len(), "decode {bytes:02x?}");
        let compiled =
            lower::block(&decoded, facts).unwrap_or_else(|| panic!("native block {bytes:02x?}"));
        assert_eq!(
            compiled.instructions as usize,
            decoded.instructions.len(),
            "partial block {bytes:02x?}"
        );
        Self::publish(compiled)
    }

    fn publish(compiled: lower::Compiled) -> Self {
        let mut arena = Arena::new(1 << 16).unwrap();
        let shared = lower::shared();
        let entry = arena.publish(&shared.code).unwrap();
        let block = arena.publish(&compiled.code).unwrap();
        let miss = (entry + shared.miss * 2) as u32;
        Self {
            _arena: arena,
            entry,
            dispatch: entry + shared.dispatch * 2,
            block,
            count: compiled.instructions,
            table: alloc::vec![[0, miss]; 1 << lower::TABLE_BITS],
        }
    }

    /// Execute from `cpu`'s state with `budget`; returns the frame and the
    /// number of completed instructions.
    fn run_with(&self, cpu: &mut Cpu, budget: u32) -> (Snapshot, u32) {
        self.run_quiet(cpu, budget, false)
    }

    fn run_quiet(&self, cpu: &mut Cpu, budget: u32, quiet: bool) -> (Snapshot, u32) {
        let initial = cpu.regs;
        let mut frame = Frame {
            eip: cpu.eip,
            remaining: budget,
            table: self.table.as_ptr() as usize as u32,
            dispatch: self.dispatch as u32,
            popf_mask: crate::x86::interp::popfd_change_mask(cpu).unwrap_or(0),
            quiet: u32::from(quiet),
            selectors: [
                SegmentReg::Es,
                SegmentReg::Cs,
                SegmentReg::Ss,
                SegmentReg::Ds,
                SegmentReg::Fs,
                SegmentReg::Gs,
            ]
            .map(|seg| u32::from(cpu.seg(seg).selector)),
            ..Frame::default()
        };
        frame.set_eflags(cpu.effective_eflags());
        frame.set_segments(cpu, 0x3f);
        let (tlb, state) = cpu.translation_cache.jit_view();
        frame.tlb = tlb as usize as u32;
        frame.tlb_state = state as u32;
        frame.cpu = core::ptr::from_mut(cpu) as usize as u32;
        // SAFETY: test-owned arena, table, CPU and frame. TLB rows are either empty
        // or point into a live test buffer that is not resized during the call.
        unsafe {
            let entry: unsafe extern "C" fn(*mut Frame, usize) = core::mem::transmute(self.entry);
            entry(&mut frame, self.block);
        }
        let executed = budget - frame.remaining;
        let regs = core::mem::replace(&mut cpu.regs, initial);
        (Snapshot { regs, frame }, executed)
    }

    fn run(&self, cpu: &mut Cpu) -> Snapshot {
        let (frame, executed) = self.run_with(cpu, self.count);
        if frame.exit == lower::EXIT_BOUNDARY {
            assert_eq!(executed, self.count);
        }
        frame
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
            lower::EXIT_BOUNDARY,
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

fn chained_conditions_consume_incoming_flags() {
    // The second block has no compile-time knowledge of the flag writer.
    // Read CF, ZF and SF separately, then request the complete record for OF.
    let reads = [
        0x0f, 0x92, 0xc2, // SETB DL
        0x0f, 0x94, 0xc6, // SETZ DH
        0x0f, 0x98, 0xc3, // SETS BL
        0x0f, 0x90, 0xc7, // SETO BH
    ];
    let mut memory = Bytes(alloc::vec![0; 0x10000]);
    for writer in [
        &[0x00, 0xc8][..],         // ADD AL, CL
        &[0x66, 0x29, 0xc8],       // SUB AX, CX
        &[0x85, 0xc8],             // TEST EAX, ECX
        &[0x11, 0xc8],             // ADC EAX, ECX
        &[0xd1, 0xe0],             // SHL EAX, 1
        &[0x40],                   // INC EAX preserves CF.
        &[0x39, 0xc8, 0xf9],       // CMP followed by STC replaces CF.
        &[0x40, 0x0f, 0xbc, 0xd9], // BSF EBX, ECX replaces ZF.
    ] {
        let mut first = Fixture::new(writer);
        let at = 0x100 + writer.len();
        let next = Fixture::at(&reads, at as u32);
        first.table[lower::table_slot(at as u32)] = [at as u32, next.block as u32];
        memory.0[0x100..at].copy_from_slice(writer);
        memory.0[at..at + reads.len()].copy_from_slice(&reads);
        let steps = first.count + next.count;
        for seed in 0..30 {
            let mut cpu = initial(seed);
            let mut expected = cpu.clone();
            let (actual, ran) = first.run_with(&mut cpu, steps);
            let batch = Interpreter::run_batch(&mut expected, &mut memory, 0, u64::from(steps));
            assert_eq!(batch.ran, u64::from(steps));
            assert_eq!((actual.exit, ran), (lower::EXIT_BOUNDARY, steps));
            assert_eq!(actual.regs, expected.regs, "{writer:02x?} seed={seed}");
            assert_eq!(actual.eip, expected.eip);
            assert_eq!(actual.eflags() | 2, expected.effective_eflags());
        }
    }
}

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

fn extended_loop_decode_is_isolated() {
    for opcode in 0xe0..=0xe2 {
        let bytes = [opcode, 0xfe, 0x90];
        assert!(decode::block(&bytes, 0x100, 3).instructions.is_empty());
        let block = decode::block_extended(&bytes, 0x100, 3);
        assert_eq!(block.byte_len, 2);
        assert_eq!(block.instructions.len(), 1);
        assert_eq!(
            block.instructions[0].op,
            decode::Op::Loop {
                counter_bits: 32,
                target: 0x100,
                zero: match opcode {
                    0xe0 => Some(false),
                    0xe1 => Some(true),
                    _ => None,
                },
            }
        );
        for prefix in [0x66, 0xf0] {
            assert!(
                decode::block_extended(&[prefix, opcode, 0], 0x100, 1)
                    .instructions
                    .is_empty()
            );
        }
        compare(&[0x67, opcode, 5], 16);
    }
    compare(&[0x67, 0xe3, 5], 16);
    compare(&[0x67, 0x8d, 0x42, 0xfe], 16); // LEA EAX,[BP+SI-2]
    for op in [0xa4, 0xaa, 0xad] {
        assert!(
            decode::block_extended(&[0x67, op], 0x100, 1)
                .instructions
                .is_empty()
        );
    }
}

fn loops_preserve_flags_and_wrap_ecx() {
    for opcode in 0xe0..=0xe2 {
        let bytes = [opcode, 0xfe];
        let fixture = Fixture::new(&bytes);
        for count in [1, 2, 0] {
            for flags in [0x402, 0x402 | STATUS] {
                let mut expected = initial(0);
                expected.regs[1] = count;
                expected.replace_eflags(flags);
                let mut start = expected.clone();
                // One step bounds the count-zero wraparound loop.
                let (actual, executed) = fixture.run_with(&mut start, 1);
                let mut memory = Bytes(alloc::vec![0; 0x10000]);
                memory.0[0x100..0x102].copy_from_slice(&bytes);
                assert_eq!(
                    Interpreter::run_batch(&mut expected, &mut memory, 0, 1).ran,
                    1
                );
                assert_eq!((actual.exit, executed), (lower::EXIT_BOUNDARY, 1));
                assert_eq!(
                    actual.regs, expected.regs,
                    "opcode={opcode:x} count={count}"
                );
                assert_eq!(actual.eflags() | 2, expected.effective_eflags());
                assert_eq!(actual.eip, expected.eip);
            }
        }
        // A writer before the loop and consumers in its successor must see
        // the same status, whether ECX reaches zero or the branch is taken.
        let first = [0x01, 0xd8, opcode, 0]; // ADD EAX,EBX; LOOP(E/NE) next
        let second = [0x0f, 0x92, 0xc2, 0x0f, 0x94, 0xc3, 0x11, 0xf8];
        let writer = Fixture::new(&first);
        let consumer = Fixture::at(&second, 0x104); // SETB DL; SETE BL; ADC EAX,EDI
        for seed in 0..30 {
            let mut expected = initial(seed);
            let mut start = expected.clone();
            let frame = writer.run(&mut start);
            start.regs = frame.regs;
            start.eip = frame.eip;
            start.replace_eflags(frame.eflags());
            let actual = consumer.run(&mut start);
            let mut memory = Bytes(alloc::vec![0; 0x10000]);
            memory.0[0x100..0x104].copy_from_slice(&first);
            memory.0[0x104..0x10c].copy_from_slice(&second);
            assert_eq!(
                Interpreter::run_batch(&mut expected, &mut memory, 0, 5).ran,
                5
            );
            assert_eq!(actual.exit, lower::EXIT_BOUNDARY);
            assert_eq!(actual.regs, expected.regs, "opcode={opcode:x} seed={seed}");
            assert_eq!(actual.eflags() | 2, expected.effective_eflags());
            assert_eq!(actual.eip, expected.eip);
        }
    }
}

fn pushad_popad_restore_registers_and_skip_saved_esp() {
    for opcode in [0x60, 0x61] {
        assert!(decode::block(&[opcode], 0x100, 1).instructions.is_empty());
        let narrow = decode::block_extended(&[0x66, opcode], 0x100, 1);
        assert_eq!(narrow.instructions.len(), 1);
        assert!(lower::block(&narrow, ALL_FACTS).is_none());
    }
    let push = Fixture::new(&[0x60]);
    let pop = Fixture::at(&[0x61], 0x101);
    for stack in [0x5000, 0x5fff] {
        for seed in [0, 7, 29] {
            let mut expected = initial(seed);
            expected.regs[4] = stack;
            let original = expected.regs;
            let mut start = expected.clone();
            let mut memory = Bytes(alloc::vec![0xa5; 0x10000]);
            memory.0[0x100..0x102].copy_from_slice(&[0x60, 0x61]);
            let mut actual_memory = memory.0.clone();
            let page = (stack - 32) & !4095;
            start.fill_cached_write_translation(
                LinearAddr(page),
                BackingToken(actual_memory.as_mut_ptr() as u64 + u64::from(page)),
                false,
            );
            let frame = push.run(&mut start);
            assert_eq!(frame.exit, lower::EXIT_BOUNDARY);
            assert_eq!(
                Interpreter::run_batch(&mut expected, &mut memory, 0, 1).ran,
                1
            );
            assert_eq!(frame.regs, expected.regs);
            assert_eq!(frame.eflags() | 2, expected.effective_eflags());
            assert_eq!(actual_memory, memory.0);
            for (slot, register) in [7, 6, 5, 4, 3, 2, 1, 0].into_iter().enumerate() {
                let offset = (stack - 32) as usize + slot * 4;
                assert_eq!(
                    &actual_memory[offset..offset + 4],
                    &original[register].to_le_bytes()
                );
            }
            // Change every restorable register and corrupt the skipped ESP
            // slot: POPAD must restore the other seven and advance its own ESP.
            start.regs = initial(seed + 11).regs;
            start.regs[4] = frame.regs[4];
            start.eip = frame.eip;
            start.replace_eflags(frame.eflags());
            expected.regs = start.regs;
            let saved_esp = (stack - 20) as usize;
            actual_memory[saved_esp..saved_esp + 4].fill(0xde);
            memory.0[saved_esp..saved_esp + 4].fill(0xde);
            let frame = pop.run(&mut start);
            assert_eq!(frame.exit, lower::EXIT_BOUNDARY);
            assert_eq!(
                Interpreter::run_batch(&mut expected, &mut memory, 1, 1).ran,
                1
            );
            assert_eq!(frame.regs, original);
            assert_eq!(frame.regs, expected.regs);
            assert_eq!(frame.eip, expected.eip);
            assert_eq!(frame.eflags() | 2, expected.effective_eflags());
            assert_eq!(actual_memory, memory.0);
        }
    }
}

fn pushad_popad_page_splits_exit_before_any_effect() {
    for (opcode, stack, base) in [(0x60, 0x500f, 0x4fef), (0x61, 0x4ff0, 0x4ff0)] {
        let fixture = Fixture::new(&[opcode]);
        let mut expected = initial(9);
        expected.regs[4] = stack;
        let mut start = expected.clone();
        let mut memory = Bytes((0..0x10000).map(|i| (i * 37) as u8).collect());
        memory.0[0x100] = opcode;
        let mut actual_memory = Bytes(memory.0.clone());
        // Both pages are cached, but one native guard must reject their range.
        for page in [base & !4095, (base + 31) & !4095] {
            start.fill_cached_write_translation(
                LinearAddr(page),
                BackingToken(actual_memory.0.as_mut_ptr() as u64 + u64::from(page)),
                false,
            );
        }
        let (frame, executed) = fixture.run_with(&mut start, 1);
        assert_eq!((frame.exit, executed), (lower::EXIT_INTERPRET, 0));
        assert_eq!(frame.regs, start.regs);
        assert_eq!(frame.eip, start.eip);
        assert_eq!(frame.eflags() | 2, start.effective_eflags());
        assert_eq!(actual_memory.0, memory.0);
        // Bytes uses physical-address tokens. Discard the native pointer rows
        // before exercising the ordinary interpreter handoff on this bus.
        start.invalidate_translation_cache();
        assert_eq!(
            Interpreter::run_batch(&mut start, &mut actual_memory, 0, 1).ran,
            1
        );
        assert_eq!(
            Interpreter::run_batch(&mut expected, &mut memory, 0, 1).ran,
            1
        );
        assert_eq!(start.regs, expected.regs);
        assert_eq!(start.eip, expected.eip);
        assert_eq!(start.effective_eflags(), expected.effective_eflags());
        assert_eq!(actual_memory.0, memory.0);
    }
}

fn pushfd_images_match_interpreter() {
    fn check(bytes: &[u8], mut cpu: Cpu) {
        let fixture = Fixture::new(bytes);
        cpu.regs[4] = 0x5000;
        let mut expected = cpu.clone();
        let mut memory = Bytes(alloc::vec![0; 0x10000]);
        memory.0[0x100..0x100 + bytes.len()].copy_from_slice(bytes);
        let mut actual_memory = memory.0.clone();
        cpu.fill_cached_write_translation(
            LinearAddr(0x4000),
            BackingToken(actual_memory.as_mut_ptr() as u64 + 0x4000),
            false,
        );
        let actual = fixture.run(&mut cpu);
        let batch = Interpreter::run_batch(&mut expected, &mut memory, 0, u64::from(fixture.count));
        assert_eq!(batch.ran, u64::from(fixture.count));
        assert_eq!(actual.exit, lower::EXIT_BOUNDARY);
        assert_eq!(actual.regs, expected.regs);
        assert_eq!(actual.eip, expected.eip);
        assert_eq!(actual.eflags() | 2, expected.effective_eflags());
        assert_eq!(actual_memory, memory.0);
        let image = u32::from_le_bytes(actual_memory[0x4ffc..0x5000].try_into().unwrap());
        assert_eq!(image & (3 << 16), 0, "PUSHFD image clears RF/VM");
    }
    for flag in [
        0,
        1,
        4,
        0x10,
        0x40,
        0x80,
        0x800,
        0x400,
        STATUS | 0x400 | 0x10000,
    ] {
        let mut cpu = initial(7);
        cpu.replace_eflags(2 | flag);
        check(&[0x9c], cpu);
    }
    // Exercise full arithmetic result/auxiliary values, not only the compact
    // representation set at entry. PUSHFD must keep every prior status bit live.
    for seed in 0..30 {
        // Repeating the same writer checks that materializing the previous
        // record did not leave its operation in the kind register.
        for op in [0x00, 0x01, 0x28, 0x29, 0x30, 0x31] {
            check(&[op, 0xd8, 0x9c, op, 0xd8], initial(seed));
            if op & 1 != 0 {
                check(&[0x66, op, 0xd8, 0x9c], initial(seed));
            }
        }
        check(&[0x40, 0x9c], initial(seed)); // INC preserves the incoming CF.
        check(&[0x11, 0xd8, 0x9c], initial(seed)); // ADC uses the carry-in.
    }
}

fn flag_cpu(cpl: u16, flags: u32) -> Cpu {
    let mut cpu = initial(7);
    cpu.regs[4] = 0x5000;
    if cpl == 3 {
        cpu.set_seg_cache(SegmentReg::Cs, SegmentCache::new(0x0b, 0, u32::MAX, 0xc0fb));
        cpu.set_seg_cache(SegmentReg::Ss, SegmentCache::new(0x13, 0, u32::MAX, 0xc0f3));
    }
    cpu.replace_eflags(flags);
    assert_eq!(u16::from(cpu.cpl()), cpl);
    cpu
}

fn popfd_bits_privilege_and_precise_exits_match_interpreter() {
    let bytes = [0x90, 0x9d, 0x0f, 0x92, 0xc2]; // NOP; POPFD; SETB DL
    let fixture = Fixture::new(&bytes);
    for cpl in [0, 3] {
        for old_if in [0, 1 << 9] {
            for bit in 0..32 {
                let image = 1u32 << bit;
                let mut cpu = flag_cpu(cpl, 2 | STATUS | 0x400 | 0x10000 | old_if);
                let mut expected = cpu.clone();
                let mut memory = Bytes(alloc::vec![0; 0x10000]);
                memory.0[0x100..0x105].copy_from_slice(&bytes);
                memory.0[0x5000..0x5004].copy_from_slice(&image.to_le_bytes());
                let mut actual_memory = memory.0.clone();
                cpu.fill_cached_read_translation(
                    LinearAddr(0x5000),
                    BackingToken(actual_memory.as_mut_ptr() as u64 + 0x5000),
                    cpl == 3,
                );
                let (actual, completed) = fixture.run_with(&mut cpu, 3);
                let (exit, count) = if bit == 8 {
                    (lower::EXIT_INTERPRET, 1) // TF image: only the preceding NOP ran.
                } else if cpl == 0 && old_if == 0 && bit == 9 {
                    (lower::EXIT_ATTENTION, 2) // POPFD completed; SETB is refunded.
                } else {
                    (lower::EXIT_BOUNDARY, 3)
                };
                assert_eq!(
                    (actual.exit, completed),
                    (exit, count),
                    "cpl={cpl} IF={old_if} bit={bit}"
                );
                assert_eq!(
                    Interpreter::run_batch(&mut expected, &mut memory, 0, u64::from(count)).ran,
                    u64::from(count)
                );
                assert_eq!(actual.regs, expected.regs);
                assert_eq!(actual.eip, expected.eip);
                assert_eq!(
                    actual.eflags() | 2,
                    expected.effective_eflags(),
                    "cpl={cpl} IF={old_if} bit={bit}"
                );
                assert_eq!(actual_memory, memory.0);
                if cpl == 3 {
                    assert_eq!(
                        actual.eflags() & 0x3200,
                        old_if,
                        "IF and IOPL are not writable"
                    );
                }
            }
        }
    }
}

fn cli_sti_privilege_and_exit_kinds_match_interpreter() {
    for opcode in [0xfa, 0xfb] {
        let fixture = Fixture::new(&[opcode]);
        for cpl in [0, 3] {
            for old_if in [0, 1 << 9] {
                let mut cpu = flag_cpu(cpl, 2 | STATUS | 0x400 | old_if);
                let mut expected = cpu.clone();
                let (actual, count) = fixture.run_with(&mut cpu, 1);
                let mut memory = Bytes(alloc::vec![0; 0x10000]);
                memory.0[0x100] = opcode;
                if cpl == 3 {
                    assert_eq!((actual.exit, count), (lower::EXIT_INTERPRET, 0));
                    assert_eq!(actual.regs, expected.regs);
                    assert_eq!(actual.eip, expected.eip);
                    assert_eq!(actual.eflags() | 2, expected.effective_eflags());
                    assert!(matches!(
                        Interpreter::step(&mut expected, &mut memory),
                        Err(crate::x86::StepError::GeneralProtection { .. })
                    ));
                } else {
                    let exit = if opcode == 0xfa {
                        lower::EXIT_BOUNDARY
                    } else if old_if == 0 {
                        lower::EXIT_SHADOW
                    } else {
                        lower::EXIT_ATTENTION
                    };
                    assert_eq!((actual.exit, count), (exit, 1));
                    assert_eq!(
                        Interpreter::run_batch(&mut expected, &mut memory, 0, 1).ran,
                        1
                    );
                    assert_eq!(actual.regs, expected.regs);
                    assert_eq!(actual.eip, expected.eip);
                    assert_eq!(actual.eflags() | 2, expected.effective_eflags());
                }
            }
        }
    }
}

// Common boot sector for the Machine tests. Enter flat 32-bit protected
// mode with ESP=0x9004. After 12 instructions execution reaches 0x7c4f.
fn protected_sector() -> [u8; 512] {
    let mut sector = [0u8; 512];
    let setup16 = [
        0xfa, 0x0f, 0x01, 0x16, 0x20, 0x7d, 0x0f, 0x01, 0x1e, 0x26, 0x7d, 0x0f, 0x20, 0xc0, 0x66,
        0x83, 0xc8, 1, 0x0f, 0x22, 0xc0, 0x66, 0xea, 0x40, 0x7c, 0, 0, 8, 0,
    ];
    sector[..setup16.len()].copy_from_slice(&setup16);
    sector[0x40..0x4f].copy_from_slice(&[
        0x66, 0xb8, 0x10, 0, 0x8e, 0xd8, 0x8e, 0xc0, 0x8e, 0xd0, 0xbc, 4, 0x90, 0, 0,
    ]);
    for (offset, descriptor) in [(0x108, 0x00cf9b000000ffffu64), (0x110, 0x00cf93000000ffff)] {
        sector[offset..offset + 8].copy_from_slice(&descriptor.to_le_bytes());
    }
    sector[0x120..0x126].copy_from_slice(&[23, 0, 0, 0x7d, 0, 0]);
    sector[0x126..0x12c].copy_from_slice(&[0x0f, 1, 0xe0, 0x7c, 0, 0]);
    sector[510..512].copy_from_slice(&[0x55, 0xaa]);
    sector
}

fn native_steps(machine: &Machine) -> u64 {
    machine
        .jit_report()
        .split("native_steps: ")
        .nth(1)
        .unwrap()
        .split(',')
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

fn split_stack_runs_resume_at_budget_boundaries() {
    let mut sector = protected_sector();
    // Five words fit above the page edge. The sixth straddles it.
    sector[0x4b..0x4f].copy_from_slice(&0x9015u32.to_le_bytes());
    sector[0x4f..0x66].copy_from_slice(&[
        0x43, 0x01, 0xd8, // INC EBX, ADD EAX,EBX
        0x50, 0x51, 0x52, 0x53, 0x55, 0x56, 0x57, 0x50, 0x59, 0x5f, 0x5e, 0x5d, 0x5b, 0x5a, 0x59,
        0x58, 0x11, 0xd0, 0xeb, 0xe9, // ADC EAX,EDX, repeat
    ]);
    let mut reference = Machine::new(0x10000);
    let mut native = Machine::new(0x10000);
    for (machine, jit) in [(&mut reference, false), (&mut native, true)] {
        machine.load_bootsector(&sector).unwrap();
        machine.enter_bootsector();
        machine.set_jit_enabled(jit).unwrap();
        warm_loop(machine, 12, 20);
    }
    let before = native_steps(&native);
    for budget in [40, 6, 1, 3, 8, 2, 1017, 3] {
        for machine in [&mut reference, &mut native] {
            assert_eq!(machine.run_steps(budget).unwrap().ran, budget);
        }
        let (a, b) = (reference.cpu(), native.cpu());
        assert_eq!((a.eip, a.tsc()), (b.eip, b.tsc()));
        assert_eq!(a.regs, b.regs);
        assert_eq!(a.effective_eflags(), b.effective_eflags());
        assert_eq!(
            &reference.ram()[0x8ff0..0x9020],
            &native.ram()[0x8ff0..0x9020]
        );
    }
    assert!(native_steps(&native) > before);
    assert_eq!(native.cpu().eip, 0x7c4f);
}

fn tsc_wraps_across_native_and_interpreted_steps() {
    let mut sector = protected_sector();
    // WRMSR and RDTSC run in the interpreter between native prefixes.
    sector[0x4f..0x65].copy_from_slice(&[
        0xb9, 0x10, 0, 0, 0, // MSR_TSC
        0xb8, 0xfe, 0xff, 0xff, 0xff, 0xba, 0xff, 0xff, 0xff, 0xff, // EDX:EAX = MAX-1
        0x0f, 0x30, 0x0f, 0x31, // write MAX-1, read MAX
        0x43, 0xeb, 0xea, // INC EBX, repeat
    ]);
    let mut m = Machine::new(0x10000);
    m.load_bootsector(&sector).unwrap();
    m.enter_bootsector();
    m.set_jit_enabled(true).unwrap();
    warm_loop(&mut m, 12, 7);
    let before = native_steps(&m);
    m.run_steps(1024 * 7).unwrap();
    assert!(native_steps(&m) > before);
    assert_eq!((m.cpu().eip, m.cpu().tsc()), (0x7c4f, 1));
    m.run_steps(4).unwrap();
    assert_eq!(m.cpu().tsc(), u64::MAX - 1);
    m.run_steps(1).unwrap();
    assert_eq!((m.cpu().regs[0], m.cpu().regs[2]), (u32::MAX, u32::MAX));
    m.run_steps(2).unwrap();
    assert_eq!(m.cpu().tsc(), 1);
}

fn cold_write_retires_a_native_target() {
    let mut sector = protected_sector();
    // The hot loop crosses two pages. Its cold exit changes INC EBX on
    // the other page to DEC EBX, then returns through the original head.
    sector[0x4f..0x6c].copy_from_slice(&[
        0x31, 0xdb, 0xb9, 0, 4, 0, 0, // EBX = 0, ECX = 1024
        0x49, 0x74, 5, // 7c56: DEC ECX, JZ cold
        0xe9, 0xa2, 0xa3, 0xff, 0xff, // JMP 2000
        0xc6, 5, 0, 0x20, 0, 0, 0x4b, // cold: MOV byte [2000],4b
        0xb9, 0, 4, 0, 0, 0xeb, 0xea, // reset ECX, JMP 7c56
    ]);
    let mut m = Machine::new(0x10000);
    m.load_bootsector(&sector).unwrap();
    m.enter_bootsector();
    m.write_memory(0x2000, &[0x43, 0xe9, 0x50, 0x5c, 0, 0], false)
        .unwrap();
    m.set_jit_enabled(true).unwrap();
    m.run_steps(12 + 2 + 5 * 1023 + 2).unwrap();
    assert!(native_steps(&m) > 0);
    assert_eq!((m.cpu().eip, m.cpu().regs[3]), (0x7c5e, 1023));
    m.run_steps(3).unwrap();
    assert_eq!(m.cpu().eip, 0x7c56);
    m.run_steps(5 * 4).unwrap();
    assert_eq!((m.cpu().eip, m.cpu().regs[3]), (0x7c56, 1019));
}

fn reenable_jit_reads_current_segments() {
    let mut sector = protected_sector();
    // Read DS and CS without changing any segment between engines.
    sector[0x4f..0x55].copy_from_slice(&[0x8c, 0xd8, 0x8c, 0xcb, 0xeb, 0xfa]);
    let mut m = Machine::new(0x10000);
    m.load_bootsector(&sector).unwrap();
    m.enter_bootsector();
    m.run_steps(12).unwrap();
    for _ in 0..2 {
        m.set_jit_enabled(true).unwrap();
        warm_loop(&mut m, 0, 3);
        let before = native_steps(&m);
        assert_eq!(m.run_steps(256 * 3).unwrap().ran, 256 * 3);
        assert!(native_steps(&m) > before);
        assert_eq!(m.cpu().regs[0], 0x10);
        assert_eq!(m.cpu().regs[3], 8);
        m.set_jit_enabled(false).unwrap();
    }
}

fn real_mode_with_cached_32_bit_cs_stays_interpreted() {
    let mut sector = protected_sector();
    sector[0x4f..0x5a].copy_from_slice(&[
        0x0f, 0x20, 0xc0, 0x24, 0xfe, 0x0f, 0x22, 0xc0, // clear PE, keep CS
        0x43, 0xeb, 0xfd, // INC EBX and repeat
    ]);
    let mut m = Machine::new(0x10000);
    m.load_bootsector(&sector).unwrap();
    m.enter_bootsector();
    m.run_steps(15).unwrap();
    assert!(!m.cpu().code_default16());
    assert_eq!(m.cpu().cr0 & 1, 0);
    let before = m.cpu().regs[3];
    m.set_jit_enabled(true).unwrap();
    assert_eq!(m.run_steps(512).unwrap().ran, 512);
    assert_eq!(m.cpu().regs[3], before.wrapping_add(256));
    assert_eq!(native_steps(&m), 0);
}

// Probe the entry exercised by the short runs below. A single long
// warmup can sample a different instruction on every cold batch.
fn warm_loop(machine: &mut Machine, setup: u64, body: u64) {
    assert_eq!(machine.run_steps(setup).unwrap().ran, setup);
    for _ in 0..256 {
        assert_eq!(machine.run_steps(body).unwrap().ran, body);
    }
}

fn only_ram_can_supply_native_segment_descriptors() {
    struct Table;
    impl Bus for Table {
        fn linear_translation_cache_enabled(&self) -> bool {
            true
        }
        fn read_phys_u8(&mut self, _: PhysAddr) -> Result<u8, MemError> {
            unreachable!()
        }
        fn probe_phys_write_u8(&mut self, _: PhysAddr) -> Result<(), MemError> {
            unreachable!()
        }
        fn write_phys_u8(&mut self, _: PhysAddr, _: u8) -> Result<(), MemError> {
            unreachable!()
        }
        fn read_backing_token_u32(&mut self, token: BackingToken) -> u32 {
            match token.0 {
                8 => 0xffff,
                12 => 0x00cf_9300,
                _ => panic!("native descriptor read crossed into device backing"),
            }
        }
    }

    let mut cpu = initial(7);
    cpu.gdtr.limit = 15;
    for page in [31, 32, 63, 64] {
        let row = LinearAddr(page << 12);
        cpu.gdtr.base = row.0;
        cpu.fill_cached_read_translation(row, BackingToken(4096), false);
        cpu.translation_cache.mark_ioram(row);
        let load = |cpu: &mut Cpu| {
            crate::x86::interp::try_load_cached_segment(cpu, &mut Table, SegmentReg::Fs, 8)
        };
        assert!(!load(&mut cpu));
        cpu.fill_cached_read_translation(row, BackingToken(0), false);
        assert!(load(&mut cpu));
        assert_eq!(cpu.seg(SegmentReg::Fs).selector, 8);
    }
}

fn live_fs_gs_in_32_bit_chains() {
    let mut sector = protected_sector();
    // Selector 18h uses base 1000h, initially with the accessed bit clear.
    sector[0x118..0x120].copy_from_slice(&0x00cf92001000ffffu64.to_le_bytes());
    sector[0x120] = 31;
    sector[0x4f..0x5e]
        .copy_from_slice(&[0xbb, 16, 0, 0, 0, 0xb9, 24, 0, 0, 0, 0xa1, 0x18, 0x7d, 0, 0]);
    sector[0x5e..0x7e].copy_from_slice(&[
        0x53, 0x0f, 0xa1, 0x8e, 0xeb, // PUSH EBX, POP FS, MOV GS,BX
        0x65, 0xa1, 0, 2, 0, 0, // EAX = GS:[200h]
        0x51, 0x0f, 0xa9, // PUSH ECX, POP GS
        0x65, 0x8b, 0x15, 0, 2, 0, 0, // EDX = GS:[200h]
        0x64, 0x8b, 0x35, 0, 2, 0, 0, // ESI = FS:[200h]
        0x87, 0xcb, 0xeb, 0xe0, // XCHG EBX,ECX and repeat
    ]);
    for jit in [false, true] {
        let mut m = Machine::new(0x10000);
        m.load_bootsector(&sector).unwrap();
        m.enter_bootsector();
        m.write_memory(0x200, &[1, 0, 0, 0], false).unwrap();
        m.write_memory(0x1200, &[2, 0, 0, 0], false).unwrap();
        m.set_jit_enabled(jit).unwrap();
        warm_loop(&mut m, 15, 10);
        assert_eq!(m.ram()[0x7d1d], 0x93);
        let before = jit.then(|| native_steps(&m));
        for (a, b) in [(1, 2), (2, 1)] {
            assert_eq!(m.run_steps(10).unwrap().ran, 10);
            let cpu = m.cpu();
            assert_eq!(cpu.eip, 0x7c5e);
            assert_eq!(cpu.regs[4], 0x9004);
            assert_eq!((cpu.regs[0], cpu.regs[2], cpu.regs[6]), (a, b, a));
        }
        if let Some(before) = before {
            assert_eq!(native_steps(&m) - before, 20);
        }
    }
}

fn reloaded_fs_reads_the_current_descriptor() {
    let mut sector = protected_sector();
    // Put the GDT outside the watched code page. Change the base under a
    // live FS selector. Only reloading FS may expose the new base.
    sector[0x118..0x120].copy_from_slice(&0x00cf93001000ffffu64.to_le_bytes());
    sector[0x120..0x126].copy_from_slice(&[31, 0, 0, 0x30, 0, 0]);
    sector[0x4f..0x6e].copy_from_slice(&[
        0xb9, 0x18, 0, 0, 0, // ECX = 18h
        0x8e, 0xe1, // MOV FS,CX
        0x64, 0xa1, 0, 2, 0, 0, // EAX = FS:[200h]
        0x66, 0x81, 0x35, 0x1a, 0x30, 0, 0, 0, 0x30, // XOR word [301ah],3000h
        0x64, 0x8b, 0x15, 0, 2, 0, 0, // EDX = FS:[200h]
        0xeb, 0xe6, // repeat
    ]);
    let mut m = Machine::new(0x10000);
    m.load_bootsector(&sector).unwrap();
    m.enter_bootsector();
    m.write_memory(0x3000, &sector[0x100..0x120], false)
        .unwrap();
    m.write_memory(0x1200, &[1], false).unwrap();
    m.write_memory(0x2200, &[2], false).unwrap();
    m.set_jit_enabled(true).unwrap();
    warm_loop(&mut m, 13, 5);
    let before = native_steps(&m);
    for expected in [1, 2] {
        m.run_steps(5).unwrap();
        assert_eq!((m.cpu().regs[0], m.cpu().regs[2]), (expected, expected));
    }
    assert_eq!(native_steps(&m) - before, 10);
}

fn sti_shadow_and_popfd_pending_irq() {
    const ENTRY: u32 = 0x7c58;
    const HANDLER: u32 = 0x7c80;

    fn machine(jit: bool, popfd: bool) -> Machine {
        let mut sector = protected_sector();
        // Prepare the POPFD image and unmask IRQ1.
        sector[0x4f..0x58].copy_from_slice(&[0x68, 2, 2, 0, 0, 0xb0, 0xfd, 0xe6, 0x21]);
        // LAHF ends the compiled POPFD prefix so POPFD itself fits the
        // pending-attention limit of one instruction.
        let loop_steps = if popfd {
            sector[0x58..0x62].copy_from_slice(&[0x9d, 0x9f, 0xfa, 0x68, 2, 2, 0, 0, 0xeb, 0xf6]);
            5
        } else {
            sector[0x58..0x5d].copy_from_slice(&[0xfb, 0x90, 0xfa, 0xeb, 0xfb]);
            4
        };
        sector[0x80] = 0xf4; // IRQ handler: HLT.
        // IDT vector 0x21 at 0x7ce0 + 0x108 points to the handler, selector 8.
        sector[0x1e8..0x1ec].copy_from_slice(&(HANDLER | 8 << 16).to_le_bytes());
        sector[0x1ec..0x1f0].copy_from_slice(&0x8e00u32.to_le_bytes());
        let mut machine = Machine::new(0x10000);
        machine.load_bootsector(&sector).unwrap();
        machine.enter_bootsector();
        machine.set_jit_enabled(jit).unwrap();
        warm_loop(&mut machine, 7 + 8, loop_steps);
        assert_eq!(machine.cpu().eip, ENTRY);
        assert_eq!(machine.cpu().effective_eflags() & (1 << 9), 0);
        machine
    }
    for popfd in [false, true] {
        let mut expected = machine(false, popfd);
        let mut native = machine(true, popfd);
        let before = native_steps(&native);
        assert!(before > 256);
        for machine in [&mut expected, &mut native] {
            machine.inject_scancode_set2(&[0x1c]);
            assert_eq!(machine.run_steps(1).unwrap().ran, 1); // STI or POPFD
            if !popfd {
                assert!(machine.cpu().interrupt_shadow());
                assert_eq!(machine.cpu().eip, ENTRY + 1, "IRQ must not precede NOP");
            }
        }
        assert_eq!(
            native_steps(&native),
            before + 1,
            "the IF-enable instruction must execute natively"
        );
        for machine in [&mut expected, &mut native] {
            if !popfd {
                assert_eq!(machine.run_steps(1).unwrap().ran, 1); // NOP, then IRQ1
            }
            assert_eq!(machine.cpu().eip, HANDLER);
            assert!(!machine.cpu().interrupt_shadow());
            let sp = machine.cpu().regs[4] as usize;
            let return_eip = u32::from_le_bytes(machine.ram()[sp..sp + 4].try_into().unwrap());
            assert_eq!(return_eip, if popfd { ENTRY + 1 } else { ENTRY + 2 });
        }
        assert_eq!(native.cpu().regs, expected.cpu().regs);
        assert_eq!(
            native.cpu().effective_eflags(),
            expected.cpu().effective_eflags()
        );
        assert_eq!(native.cpu().tsc(), expected.cpu().tsc());
        assert_eq!(native.ram(), expected.ram());
    }
}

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

// A memory operation or a stack sequence, with native pointer rows separate from the oracle's
// physical-address bus. A miss must leave every architectural effect untouched.
fn compare_memory_instruction(bytes: &[u8], mut cpu: Cpu, pages: &[(u32, bool)], native: bool) {
    let fixture = Fixture::new(bytes);
    let mut expected = cpu.clone();
    let mut memory = Bytes(
        (0..0x10000)
            .map(|i| (i * 37 + (i >> 12) + 11) as u8)
            .collect(),
    );
    memory.0[0x100..0x100 + bytes.len()].copy_from_slice(bytes);
    let mut actual_memory = Bytes(memory.0.clone());
    // Leave a gap between adjacent linear pages. Each row has its own bias.
    let mut mapped = alloc::vec![0x5b; 0x1000 + pages.len() * 0x2000];
    for (&(page, write), slot) in pages.iter().zip(mapped[0x1000..].chunks_exact_mut(0x2000)) {
        let start = page as usize;
        slot[..0x1000].copy_from_slice(&actual_memory.0[start..start + 0x1000]);
        let backing = BackingToken(slot.as_mut_ptr() as u64);
        if write {
            cpu.fill_cached_write_translation(LinearAddr(page), backing, false);
        } else {
            cpu.fill_cached_read_translation(LinearAddr(page), backing, false);
        }
    }
    let steps = u64::from(fixture.count);
    let (frame, count) = fixture.run_with(&mut cpu, fixture.count);
    assert!(mapped[..0x1000].iter().all(|&b| b == 0x5b));
    for (&(page, _), slot) in pages.iter().zip(mapped[0x1000..].chunks_exact(0x2000)) {
        let start = page as usize;
        actual_memory.0[start..start + 0x1000].copy_from_slice(&slot[..0x1000]);
        assert!(slot[0x1000..].iter().all(|&b| b == 0x5b));
    }
    if !native {
        assert_eq!(actual_memory.0, memory.0);
    }
    assert_eq!(
        Interpreter::run_batch(&mut expected, &mut memory, 0, steps).ran,
        steps
    );
    if native {
        assert_eq!(
            (frame.exit, count),
            (lower::EXIT_BOUNDARY, fixture.count),
            "{bytes:02x?}"
        );
        assert_eq!(frame.regs, expected.regs, "{bytes:02x?}");
        assert_eq!(frame.eip, expected.eip);
        assert_eq!(frame.eflags() | 2, expected.effective_eflags());
    } else {
        assert_eq!(
            (frame.exit, count),
            (lower::EXIT_INTERPRET, 0),
            "{bytes:02x?}"
        );
        assert_eq!(frame.regs, cpu.regs);
        assert_eq!(frame.eip, cpu.eip);
        assert_eq!(frame.eflags() | 2, cpu.effective_eflags());
        cpu.invalidate_translation_cache();
        assert_eq!(
            Interpreter::run_batch(&mut cpu, &mut actual_memory, 0, steps).ran,
            steps
        );
        assert_eq!(cpu.regs, expected.regs);
        assert_eq!(cpu.eip, expected.eip);
        assert_eq!(cpu.effective_eflags(), expected.effective_eflags());
    }
    assert_eq!(actual_memory.0, memory.0, "{bytes:02x?}");
}

fn flat_stack_sequences_check_both_pages_before_the_first_access() {
    let mut cpu = initial(11);
    let stack = [(0x4000, true), (0x5000, true)];
    for (ops, split) in [
        (&[0x50, 0x6a, 0xf1, 0x53][..], 0x5008), // PUSH EAX, -15, EBX
        (&[0x58, 0x59, 0x58][..], 0x4ff8),       // POP EAX, ECX, EAX
        (&[0x51, 0xe8, 0x0c, 0, 0, 0][..], 0x5004), // PUSH ECX; CALL
        (&[0x5a, 0xc2, 0x08, 0][..], 0x4ffc),    // POP EDX; RET 8
    ] {
        cpu.regs[4] = 0x4fef;
        compare_memory_instruction(ops, cpu.clone(), &stack, true);
        cpu.regs[4] = split;
        compare_memory_instruction(ops, cpu.clone(), &stack, true);
        compare_memory_instruction(ops, cpu.clone(), &stack[..1], false);
        compare_memory_instruction(ops, cpu.clone(), &stack[1..], false);
        for delta in 1..=3 {
            cpu.regs[4] = split + delta;
            compare_memory_instruction(ops, cpu.clone(), &stack, true);
            compare_memory_instruction(ops, cpu.clone(), &stack[..1], false);
        }
    }
    for bytes in [1, 4, 63, 64, 125, 127] {
        cpu.regs[4] = 0x5000 + bytes;
        compare_memory_instruction(&[0x51; 32], cpu.clone(), &stack, true);
        cpu.regs[4] -= 128;
        compare_memory_instruction(&[0x59; 32], cpu.clone(), &stack, true);
    }
    for i in 1..4 {
        cpu.regs[4] = 0x5000 + i * 4;
        let pushes = &[0x50, 0x51, 0x52, 0x53];
        compare_memory_instruction(pushes, cpu.clone(), &stack, true);
        for pages in [
            [(0x4000, false), (0x5000, true)],
            [(0x4000, true), (0x5000, false)],
        ] {
            compare_memory_instruction(pushes, cpu.clone(), &pages, false);
        }
        cpu.regs[4] = 0x5000 - i * 4;
        compare_memory_instruction(
            &[0x58, 0x59, 0x5a, 0x5b],
            cpu.clone(),
            &[(0x4000, false), (0x5000, false)],
            true,
        );
    }
    // The wrap is between instructions. Offset zero and the top dword
    // are both legal, with unrelated backing and a changed stack order.
    let mut high = alloc::vec![0u32; 1024];
    let mut low = alloc::vec![0u32; 1024];
    let mut wrap = cpu.clone();
    wrap.fill_cached_write_translation(
        LinearAddr(0xffff_f000),
        BackingToken(high.as_mut_ptr() as u64),
        false,
    );
    wrap.fill_cached_write_translation(LinearAddr(0), BackingToken(low.as_mut_ptr() as u64), false);
    // A wrap within an individual dword must take the fault path.
    wrap.regs[4] = 2;
    let fault = Fixture::new(&[0x50, 0x51]).run(&mut wrap);
    assert_eq!((fault.exit, fault.regs), (lower::EXIT_INTERPRET, wrap.regs));
    assert_eq!((low[0], high[1023]), (0, 0));
    wrap.regs[4] = 4;
    let pushed = Fixture::new(&[0x50, 0x51]).run(&mut wrap);
    assert_eq!(
        (pushed.exit, pushed.regs[4]),
        (lower::EXIT_BOUNDARY, 0xffff_fffc)
    );
    assert_eq!((low[0], high[1023]), (wrap.regs[0], wrap.regs[1]));
    wrap.regs[4] = pushed.regs[4];
    let popped = Fixture::new(&[0x5a, 0x5b]).run(&mut wrap);
    assert_eq!((popped.exit, popped.regs[4]), (lower::EXIT_BOUNDARY, 4));
    assert_eq!(
        (popped.regs[2], popped.regs[3]),
        (wrap.regs[1], wrap.regs[0])
    );

    cpu.regs[4] = 0x4ff0;
    compare_memory_instruction(&[0x50, 0x51], cpu.clone(), &[(0x4000, false)], false);
    compare_memory_instruction(&[0x50, 0x54, 0x51], cpu.clone(), &stack, true);
    compare_memory_instruction(&[0x5a, 0x59], cpu, &[(0x4000, false)], true);
}

fn stack_spans_recheck_access_after_native_return() {
    let code = Fixture::new(&[0x50, 0x51, 0x5a, 0x5b]);
    let pops = Fixture::new(&[0x5a, 0x5b]);
    for top in [0x5004, 0x5008] {
        let mut cpu = initial(9);
        let mut lower = alloc::vec![0u32; 1024];
        let mut upper = alloc::vec![0u32; 1024];
        let lo = BackingToken(lower.as_mut_ptr() as u64);
        let hi = BackingToken(upper.as_mut_ptr() as u64);
        cpu.regs[4] = top;
        cpu.fill_cached_write_translation(LinearAddr(0x4000), lo, false);
        cpu.fill_cached_write_translation(LinearAddr(0x5000), hi, false);
        let first = code.run(&mut cpu);
        let saved = (cpu.regs[1], cpu.regs[0]);
        assert_eq!(first.exit, lower::EXIT_BOUNDARY);
        assert_eq!((first.regs[2], first.regs[3]), saved);

        // Run the same native code after revoking the upper write.
        let before = (lower[1023], upper[0], upper[1]);
        cpu.regs[0] ^= 0x1234;
        cpu.regs[1] ^= 0x4321;
        cpu.invalidate_translation_cache();
        cpu.fill_cached_write_translation(LinearAddr(0x4000), lo, false);
        cpu.fill_cached_read_translation(LinearAddr(0x5000), hi, false);
        let (miss, ran) = code.run_with(&mut cpu, code.count);
        assert_eq!((miss.exit, ran), (lower::EXIT_INTERPRET, 0));
        assert_eq!(miss.regs, cpu.regs);
        assert_eq!((lower[1023], upper[0], upper[1]), before);

        // POP must also forget both addresses across a native return.
        cpu.regs[4] = top - 8;
        let previous = pops.run(&mut cpu);
        assert_eq!((previous.regs[2], previous.regs[3]), saved);
        let mut replacement = alloc::vec![0x1212_3434u32; 1024];
        replacement[1] = 0x789a_bcde;
        cpu.invalidate_translation_cache();
        cpu.fill_cached_read_translation(LinearAddr(0x4000), lo, false);
        cpu.fill_cached_read_translation(
            LinearAddr(0x5000),
            BackingToken(replacement.as_mut_ptr() as u64),
            false,
        );
        let (after, ran) = pops.run_with(&mut cpu, pops.count);
        assert_eq!((after.exit, ran), (lower::EXIT_BOUNDARY, 2));
        let expected = if top == 0x5004 {
            (saved.0, replacement[0])
        } else {
            (replacement[0], replacement[1])
        };
        assert_eq!((after.regs[2], after.regs[3]), expected);
    }
}

fn memory_bit_strings_use_signed_indices() {
    for opcode in [0xa3, 0xab, 0xb3, 0xbb] {
        let write = opcode != 0xa3;
        for (index, page) in [(u32::MAX, 0x3000), (32, 0x4000)] {
            let mut cpu = initial(1);
            cpu.regs[3] = 0x4000;
            cpu.regs[1] = index;
            compare_memory_instruction(&[0x0f, opcode, 0x0b], cpu, &[(page, write)], true);
        }
        // CX = -1 selects the top bit of the previous word. BX = 0
        // makes the displacement wrap to fffeh, ignoring ECX's high half.
        let mut cpu = initial(2);
        cpu.regs[3] = 0xfeed_0000;
        cpu.regs[1] = 0x1234_ffff;
        let op = [0x67, 0x66, 0x0f, opcode, 0x0f];
        compare_memory_instruction(&op, cpu.clone(), &[(0xf000, write)], true);
        if write {
            compare_memory_instruction(&op, cpu, &[(0xf000, false)], false);
        }
    }
}

fn xchg16_preserves_high_halves_and_memory_boundaries() {
    for src in 0..8 {
        for dst in 0..8 {
            compare(&[0x66, 0x87, 0xc0 | src << 3 | dst], 30);
        }
        if src != 0 {
            compare(&[0x66, 0x90 | src], 30);
        }
        for address in [0x4008, 0x4ffe, 0x4fff] {
            let mut cpu = initial(7);
            cpu.regs[3] = address;
            compare_memory_instruction(
                &[0x66, 0x87, src << 3 | 3],
                cpu,
                &[(0x4000, true), (0x5000, true)],
                address != 0x4fff,
            );
        }
    }
    let mut cpu = initial(7);
    cpu.regs[3] = 0x4008;
    compare_memory_instruction(&[0x66, 0x87, 3], cpu, &[(0x4000, false)], false);
}

fn push_segment_only_writes_the_selector_word() {
    for opcode in [0x0e, 0x16] {
        assert!(decode::block(&[opcode], 0x100, 1).instructions.is_empty());
    }
    for (segment, bytes) in [
        (SegmentReg::Es, &[0x06][..]),
        (SegmentReg::Cs, &[0x0e][..]),
        (SegmentReg::Ss, &[0x16][..]),
        (SegmentReg::Ds, &[0x1e][..]),
        (SegmentReg::Fs, &[0x0f, 0xa0][..]),
        (SegmentReg::Gs, &[0x0f, 0xa8][..]),
    ] {
        for stack in [0x5000, 0x5002, 0x5003] {
            let mut cpu = initial(9);
            cpu.regs[4] = stack;
            cpu.set_seg_cache(
                segment,
                SegmentCache {
                    selector: 0xabc0 + 8 * segment as u16,
                    ..cpu.seg(segment)
                },
            );
            // At 0x5002 the untouched upper word is in an uncached page.
            // At 0x5003 the selector itself crosses the page and must miss.
            compare_memory_instruction(bytes, cpu, &[(0x4000, true)], stack != 0x5003);
        }
    }
}

fn rcl_rcr_one_match_interpreter_and_preserve_other_flags() {
    for group in [2, 3] {
        for reg in 0..8 {
            let modrm = 0xc0 | group << 3 | reg;
            compare(&[0xd1, modrm], 40);
            compare(&[0xc1, modrm, 1], 40);
            compare(&[0x01, 0xc8, 0xd1, modrm, 0x11, 0xcb], 40);
            // CF is a value input even with all rotate output flags dead.
            compare(&[0xf9, 0xd1, modrm, 0x31, 0xd2], 30);
        }
    }
}

fn lods_stos_width_direction_and_precise_misses() {
    for load in [false, true] {
        for bits in [8, 16, 32] {
            let mut bytes = Vec::new();
            if bits == 16 {
                bytes.push(0x66);
            }
            bytes.push(match (load, bits) {
                (true, 8) => 0xac,
                (true, _) => 0xad,
                (false, 8) => 0xaa,
                (false, _) => 0xab,
            });
            for backward in [false, true] {
                for address in [0x4008, 0x4fff] {
                    let mut cpu = initial(9);
                    cpu.replace_eflags(0x202 | STATUS | if backward { 0x400 } else { 0 });
                    cpu.regs[if load { 6 } else { 7 }] = address;
                    let native = address != 0x4fff || bits == 8;
                    compare_memory_instruction(
                        &bytes,
                        cpu.clone(),
                        &[(0x4000, !load), (0x5000, !load)],
                        native,
                    );
                    compare_memory_instruction(&bytes, cpu, &[], false);
                }
            }
            if load {
                let mut cpu = initial(4);
                cpu.regs[6] = 0x3008;
                cpu.set_seg_cache(
                    SegmentReg::Fs,
                    SegmentCache {
                        base: 0x1000,
                        limit: 0x3fff,
                        ..cpu.seg(SegmentReg::Fs)
                    },
                );
                bytes.insert(0, 0x64);
                compare_memory_instruction(&bytes, cpu, &[(0x4000, false)], true);
            }
        }
    }
}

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
        assert_eq!(actual.exit, lower::EXIT_INTERPRET);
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
        (lower::EXIT_INTERPRET, 0, before.regs, 0x100)
    );
}

fn blocks_reserve_their_whole_length_from_the_budget() {
    let fixture = Fixture::new(&[0x40, 0x41, 0x42]);
    for budget in [0, 1, 2] {
        let mut cpu = initial(5);
        let before = cpu.clone();
        let (frame, executed) = fixture.run_with(&mut cpu, budget);
        assert_eq!(
            (frame.exit, executed, frame.eip, frame.regs),
            (lower::EXIT_BOUNDARY, 0, 0x100, before.regs)
        );
        assert_eq!(frame.eflags() | 2, before.effective_eflags());
    }
    let mut cpu = initial(5);
    let (frame, executed) = fixture.run_with(&mut cpu, 7);
    assert_eq!((frame.remaining, executed, frame.eip), (4, 3, 0x103));
}

/// The block leaves before its last instruction, having completed the others
/// exactly as the interpreter does.
fn leaves_before_last(bytes: &[u8], completed: u32) {
    let fixture = Fixture::new(bytes);
    let mut memory = Bytes(alloc::vec![0; 0x10000]);
    memory.0[0x100..0x100 + bytes.len()].copy_from_slice(bytes);
    for seed in 0..8 {
        let mut expected = initial(seed);
        let mut start = expected.clone();
        let (actual, executed) = fixture.run_with(&mut start, fixture.count);
        Interpreter::run_batch(&mut expected, &mut memory, 0, u64::from(completed));
        assert_eq!(
            (actual.exit, executed),
            (lower::EXIT_INTERPRET, completed),
            "seed={seed} bytes={bytes:02x?}"
        );
        assert_eq!(actual.regs, expected.regs, "seed={seed} bytes={bytes:02x?}");
        assert_eq!(
            actual.eflags() | 2,
            expected.effective_eflags(),
            "seed={seed} bytes={bytes:02x?}"
        );
        assert_eq!(actual.eip, expected.eip, "seed={seed} bytes={bytes:02x?}");
    }
}

fn division_matches_interpreter_and_leaves_before_a_fault() {
    for divisor in [
        1u32,
        2,
        3,
        7,
        0x10,
        0x7fff_ffff,
        0x8000_0000,
        0xffff_fffe,
        0x1234_5678,
    ] {
        // mov ecx,divisor; xor edx,edx; div ecx
        let mut unsigned = alloc::vec![0xb9];
        unsigned.extend(divisor.to_le_bytes());
        unsigned.extend([0x31, 0xd2, 0xf7, 0xf1]);
        compare(&unsigned, 40);
        // mov ecx,divisor; cdq; idiv ecx
        let mut signed = alloc::vec![0xb9];
        signed.extend(divisor.to_le_bytes());
        signed.extend([0x99, 0xf7, 0xf9]);
        compare(&signed, 40);
    }
    // The divisor may be the dividend's own registers.
    compare(&[0xb8, 0x39, 0x30, 0x00, 0x00, 0x31, 0xd2, 0xf7, 0xf0], 8); // div eax
    compare(&[0xb8, 0x39, 0x30, 0x00, 0x00, 0x99, 0xf7, 0xf8], 8); // idiv eax
    // mov ecx,0; xor edx,edx; div ecx: #DE belongs to the interpreter.
    leaves_before_last(&[0xb9, 0, 0, 0, 0, 0x31, 0xd2, 0xf7, 0xf1], 2);
    // mov edx,1; div ecx: the dividend does not fit 32 bits.
    leaves_before_last(&[0xba, 1, 0, 0, 0, 0xf7, 0xf1], 1);
    // mov edx,5; idiv ecx: EDX is not the sign of EAX.
    leaves_before_last(&[0xba, 5, 0, 0, 0, 0xf7, 0xf9], 1);
    // mov eax,80000000h; mov ecx,-1; cdq; idiv ecx: the quotient overflows.
    leaves_before_last(
        &[
            0xb8, 0, 0, 0, 0x80, 0xb9, 0xff, 0xff, 0xff, 0xff, 0x99, 0xf7, 0xf9,
        ],
        3,
    );
}

// A sparse two-page bus exercises the top of the 32-bit offset space without
// a 4 GiB allocation. Native TLB rows point at a separate, stable byte buffer.
#[derive(Clone)]
struct SegmentMemory {
    code: Vec<u8>,
    data: Vec<u8>,
    page: u32,
}
impl Bus for SegmentMemory {
    fn read_phys_u8(&mut self, addr: PhysAddr) -> Result<u8, MemError> {
        if let Some(&byte) = self.code.get(addr.0.wrapping_sub(0x100) as usize) {
            return Ok(byte);
        }
        self.data
            .get((addr.0 as u32).wrapping_sub(self.page) as usize)
            .copied()
            .ok_or(MemError::OutOfRange { addr })
    }
    fn probe_phys_write_u8(&mut self, addr: PhysAddr) -> Result<(), MemError> {
        self.data
            .get((addr.0 as u32).wrapping_sub(self.page) as usize)
            .map(|_| ())
            .ok_or(MemError::OutOfRange { addr })
    }
    fn write_phys_u8(&mut self, addr: PhysAddr, value: u8) -> Result<(), MemError> {
        *self
            .data
            .get_mut((addr.0 as u32).wrapping_sub(self.page) as usize)
            .ok_or(MemError::OutOfRange { addr })? = value;
        Ok(())
    }
}

fn cs_override_checks_live_rights_and_last_byte() {
    use crate::x86::StepError;

    for code16 in [true, false] {
        let (rm, last, big) = if code16 {
            (7, 0x3fe, 0)
        } else {
            (3, 0x3fc, 0x4000)
        };
        let facts = if code16 {
            lower::CODE16 | (0x3ff << 16)
        } else {
            ALL_FACTS
        };
        let decode = if code16 {
            decode::block_code16
        } else {
            decode::block_extended
        };
        let load = [0x2e, 0x8b, rm]; // MOV AX/EAX, CS:[BX/EBX]
        let store = [0x2e, 0x89, rm];
        let fixture = Fixture::publish(lower::block(&decode(&load, 0x100, 1), facts).unwrap());
        assert!(lower::block(&decode(&store, 0x100, 1), facts).is_none());
        for (bytes, flags, offset, valid) in [
            (&load, 0x9b, last, true),
            (&load, 0x9f, last, true),
            (&load, 0x9b, last + 1, false),
            (&load, 0x99, last, false),
            (&store, 0x9b, last, false),
        ] {
            let mut cpu = initial(1);
            cpu.set_seg_cache(
                SegmentReg::Cs,
                SegmentCache::new(8, 0x2000, 0x3ff, big | flags),
            );
            cpu.set_seg_cache(SegmentReg::Ss, SegmentCache::flat(16, big | 0x93));
            cpu.regs[3] = offset;
            let mut oracle = cpu.clone();
            let mut memory = Bytes(alloc::vec![0; 0x3000]);
            memory.0[0x2100..0x2103].copy_from_slice(bytes);
            memory.0[0x23fc..0x2400].copy_from_slice(&[1, 2, 3, 4]);
            let result = Interpreter::step(&mut oracle, &mut memory);
            if !valid {
                assert_eq!(
                    result,
                    Err(StepError::GeneralProtection {
                        eip: 0x100,
                        code: 0
                    })
                );
            }
            if bytes == &store {
                continue;
            }
            cpu.fill_cached_read_translation(
                LinearAddr(0x2000),
                BackingToken(memory.0[0x2000..].as_ptr() as u64),
                false,
            );
            let (frame, count) = fixture.run_with(&mut cpu, 1);
            if valid {
                assert!(result.is_ok());
                assert_eq!((frame.exit, count), (lower::EXIT_BOUNDARY, 1));
                assert_eq!(frame.eip, oracle.eip);
            } else {
                assert_eq!((frame.exit, count), (lower::EXIT_INTERPRET, 0));
                // Retry at the fault EIP, before the interpreter's fetch.
                assert_eq!(frame.eip, cpu.eip);
            }
            assert_eq!(frame.regs, oracle.regs);
        }
    }
}

fn checked_data_segments_match_interpreter_ranges_and_faults() {
    use crate::x86::StepError;
    // Also cover a 32-bit address in a Win16 code segment. The segment's
    // D/B bit determines the upper bound for expand-down data.
    for (segment, prefix) in [
        (SegmentReg::Ds, None),
        (SegmentReg::Ss, None),
        (SegmentReg::Es, Some(0x26)),
        (SegmentReg::Fs, Some(0x64)),
        (SegmentReg::Gs, Some(0x65)),
    ] {
        for write in [false, true] {
            for width in [1u32, 2, 4] {
                let mut bytes = Vec::new();
                if let Some(prefix) = prefix {
                    bytes.extend([prefix, 0x67]);
                    if width == 4 {
                        bytes.push(0x66);
                    }
                } else if width == 2 {
                    bytes.push(0x66);
                }
                bytes.push(match (write, width) {
                    (false, 1) => 0x8a,
                    (true, 1) => 0x88,
                    (false, _) => 0x8b,
                    (true, _) => 0x89,
                });
                if segment == SegmentReg::Ss {
                    bytes.extend([0x45, 0]);
                }
                // [EBP]
                else {
                    bytes.push(3);
                } // [EBX]
                // One compiled block must work through all descriptor states,
                // including flat after an earlier non-flat or null segment.
                let fixture = if prefix.is_some() {
                    let block = decode::block_code16(&bytes, 0x100, 1);
                    Fixture::publish(lower::block(&block, lower::CODE16 | 0xffff_0000).unwrap())
                } else {
                    Fixture::with_facts(&bytes, 0x100, 0)
                };
                for (base, limit, flags, selector, offset, inside) in [
                    (0, 0x3fff, 0xc096, 0x10, 0x3fff, false),
                    (0, 0x3fff, 0xc096, 0x10, 0x4000, true),
                    (0, 0x3fff, 0xc096, 0x10, u32::MAX - width + 1, true),
                    (0, 0x3fff, 0xc096, 0x10, u32::MAX, width == 1),
                    (0, u32::MAX, 0xc096, 0x10, u32::MAX, false),
                    (0, 0x3fff, 0x8096, 0x10, 0x3fff, false),
                    (0, 0x3fff, 0x8096, 0x10, 0x4000, true),
                    (0, 0x3fff, 0x8096, 0x10, 0x10000 - width, true),
                    (0, 0x3fff, 0x8096, 0x10, 0xffff, width == 1),
                    (0, 0x3fff, 0x8096, 0x10, 0x10000, false),
                    (0, 0xffff, 0x8096, 0x10, 0xffff, false),
                    (0, 0x1ffff, 0x8096, 0x10, 0x20000, false),
                    (0x2000, 0xff, 0xc092, 0x10, 0x100 - width, true),
                    (0x2000, 0xff, 0xc092, 0x10, 0xff, width == 1),
                    (0x2000, 0xff, 0xc092, 0x10, 0x100, false),
                    (0x2000, 0xff, 0xc090, 0x10, 0x40, !write),
                    (0, 0, 0, 0, 0x4000, false),
                    (0, u32::MAX, 0xc092, 0x10, 0x4000, true),
                ] {
                    let mut cpu = initial(7);
                    if prefix.is_some() {
                        cpu.set_seg_cache(SegmentReg::Cs, SegmentCache::new(8, 0, 0xffff, 0x9b));
                        cpu.set_seg_cache(SegmentReg::Ss, SegmentCache::new(16, 0, 0xffff, 0x93));
                    }
                    cpu.regs[if segment == SegmentReg::Ss { 5 } else { 3 }] = offset;
                    cpu.set_seg_cache(segment, SegmentCache::new(selector, base, limit, flags));
                    let mut expected = cpu.clone();
                    let mut memory = SegmentMemory {
                        code: bytes.clone(),
                        data: (0..8192).map(|i| (i * 37 + 11) as u8).collect(),
                        page: base.wrapping_add(offset) & !0xfff,
                    };
                    let original = memory.clone();
                    let mut native = memory.clone();
                    for page in [0, 4096] {
                        cpu.fill_cached_write_translation(
                            LinearAddr(memory.page.wrapping_add(page)),
                            BackingToken(native.data.as_mut_ptr() as u64 + u64::from(page)),
                            false,
                        );
                    }
                    let (frame, count) = fixture.run_with(&mut cpu, 1);
                    let oracle = Interpreter::step(&mut expected, &mut memory);
                    if inside {
                        assert!(
                            oracle.is_ok(),
                            "{segment:?} {write} {width} {offset:x}: {oracle:?}"
                        );
                        assert_eq!(
                            (frame.exit, count),
                            (lower::EXIT_BOUNDARY, 1),
                            "{segment:?} write={write} width={width} offset={offset:x} flags={flags:x}"
                        );
                        assert_eq!(frame.regs, expected.regs);
                        assert_eq!(frame.eip, expected.eip);
                        assert_eq!(frame.eflags() | 2, expected.effective_eflags());
                    } else {
                        assert_eq!((frame.exit, count), (lower::EXIT_INTERPRET, 0));
                        assert_eq!(frame.regs, cpu.regs);
                        assert_eq!(frame.eip, cpu.eip);
                        assert_eq!(frame.eflags() | 2, cpu.effective_eflags());
                        assert_eq!(native.data, original.data);
                        let fault = if segment == SegmentReg::Ss {
                            StepError::StackFault {
                                eip: 0x100,
                                code: 0,
                            }
                        } else {
                            StepError::GeneralProtection {
                                eip: 0x100,
                                code: 0,
                            }
                        };
                        assert_eq!(oracle, Err(fault.clone()));
                        cpu.invalidate_translation_cache();
                        assert_eq!(Interpreter::step(&mut cpu, &mut native), Err(fault));
                        assert_eq!(cpu.regs, expected.regs);
                        assert_eq!(cpu.eip, expected.eip);
                    }
                    assert_eq!(native.data, memory.data);
                }
            }
        }
    }
}

fn quiet_sti_and_popfd_continue_in_the_native_chain() {
    for old_if in [0, 1 << 9] {
        let mut sti = Fixture::new(&[0xfb]);
        let next = Fixture::at(&[0x40], 0x101); // INC EAX must complete before yielding.
        sti.table[lower::table_slot(0x101)] = [0x101, next.block as u32];
        let mut cpu = flag_cpu(0, 2 | STATUS | old_if);
        let mut expected = cpu.clone();
        let mut memory = Bytes(alloc::vec![0; 0x10000]);
        memory.0[0x100..0x102].copy_from_slice(&[0xfb, 0x40]);
        let (frame, ran) = sti.run_quiet(&mut cpu, 2, true);
        Interpreter::step(&mut expected, &mut memory).unwrap();
        Interpreter::step(&mut expected, &mut memory).unwrap();
        assert_eq!((frame.exit, ran), (lower::EXIT_BOUNDARY, 2));
        assert_eq!(frame.regs, expected.regs);
        assert_eq!(frame.eip, expected.eip);
        assert_eq!(frame.eflags() | 2, expected.effective_eflags());
        // No room for the following instruction: IF 0->1 retains the shadow.
        let (frame, ran) = sti.run_quiet(&mut cpu, 1, true);
        assert_eq!(ran, 1);
        assert_eq!(
            frame.exit,
            if old_if == 0 {
                lower::EXIT_SHADOW
            } else {
                lower::EXIT_BOUNDARY
            }
        );
    }
    let popfd = Fixture::new(&[0x9d, 0x40]);
    for old_if in [0, 1 << 9] {
        let mut cpu = flag_cpu(0, 2 | STATUS | old_if);
        cpu.regs[4] = 0x5000;
        let mut expected = cpu.clone();
        let mut memory = Bytes(alloc::vec![0; 0x10000]);
        memory.0[0x100..0x102].copy_from_slice(&[0x9d, 0x40]);
        memory.0[0x5000..0x5004].copy_from_slice(&(0x602u32 | STATUS).to_le_bytes());
        let mut native_memory = memory.0.clone();
        cpu.fill_cached_read_translation(
            LinearAddr(0x5000),
            BackingToken(native_memory.as_mut_ptr() as u64 + 0x5000),
            false,
        );
        let (frame, ran) = popfd.run_quiet(&mut cpu, 2, true);
        Interpreter::step(&mut expected, &mut memory).unwrap();
        Interpreter::step(&mut expected, &mut memory).unwrap();
        assert_eq!((frame.exit, ran), (lower::EXIT_BOUNDARY, 2));
        assert_eq!(frame.regs, expected.regs);
        assert_eq!(frame.eip, expected.eip);
        assert_eq!(frame.eflags() | 2, expected.effective_eflags());
        assert_eq!(native_memory, memory.0);
    }
}

const CHECKED_STACK_OPS: &[&[u8]] = &[
    &[0x50],                         // PUSH EAX
    &[0x54],                         // PUSH ESP
    &[0x68, 0x34, 0x12, 0x78, 0x56], // PUSH imm32
    &[0x6a, 0xff],                   // PUSH sign-extended imm8
    &[0xff, 0x74, 0x24, 4],          // PUSH [ESP+4]
    &[0x58],
    &[0x5c], // POP EAX, POP ESP
    &[0x60],
    &[0x61], // PUSHAD, POPAD
    &[0x9c],
    &[0x9d], // PUSHFD, POPFD
    &[0x06],
    &[0x0e],
    &[0x16],
    &[0x1e],
    &[0x0f, 0xa0],
    &[0x0f, 0xa8],
    &[0xe8, 0x7b, 0, 0, 0], // CALL 180h
    &[0xff, 0xd0],          // CALL EAX
    &[0xff, 0xd4],          // CALL ESP (target read before decrement)
    &[0xff, 0x14, 0x24],    // CALL [ESP]
    &[0xc3],
    &[0xc2, 16, 0], // RET, RET imm16
    &[0xc9],        // LEAVE
];

fn stack_memory(bytes: &[u8], stack: SegmentCache, offset: u32) -> SegmentMemory {
    SegmentMemory {
        code: bytes.to_vec(),
        // A valid POPFD value (TF clear), also a valid near transfer target.
        data: 0x246u32.to_le_bytes().repeat(8192 / 4),
        page: stack.base.wrapping_add(offset.wrapping_sub(32)) & !0xfff,
    }
}

fn checked_stack_case(bytes: &[u8], stack: SegmentCache, esp: u32, ebp: u32, fault: bool) {
    let fixture = Fixture::with_facts(bytes, 0x100, STACK32_FACT);
    let mut cpu = flag_cpu(3, 0x202);
    cpu.set_seg_cache(SegmentReg::Ss, stack);
    cpu.regs[0] = 0x180;
    cpu.regs[4] = esp;
    cpu.regs[5] = ebp;
    let mut expected = cpu.clone();
    let mut memory = stack_memory(bytes, stack, esp);
    let original = memory.data.clone();
    let mut native = memory.clone();
    for offset in [0u32, 4096] {
        cpu.fill_cached_write_translation(
            LinearAddr(memory.page.wrapping_add(offset)),
            BackingToken(native.data.as_mut_ptr() as u64 + u64::from(offset)),
            true,
        );
    }
    let (frame, count) = fixture.run_with(&mut cpu, 1);
    let oracle = Interpreter::step(&mut expected, &mut memory);
    if fault {
        assert_eq!(
            (frame.exit, count),
            (lower::EXIT_INTERPRET, 0),
            "{bytes:02x?}"
        );
        assert_eq!(frame.regs, cpu.regs);
        assert_eq!(frame.eip, cpu.eip);
        assert_eq!(frame.eflags() | 2, cpu.effective_eflags());
        assert_eq!(native.data, original);
        let error = crate::x86::StepError::StackFault {
            eip: 0x100,
            code: 0,
        };
        assert_eq!(oracle, Err(error.clone()), "{bytes:02x?} esp={esp:x}");
        cpu.invalidate_translation_cache();
        assert_eq!(Interpreter::step(&mut cpu, &mut native), Err(error));
        assert_eq!(cpu.regs, expected.regs);
        assert_eq!(cpu.eip, expected.eip);
        assert_eq!(cpu.effective_eflags(), expected.effective_eflags());
    } else {
        assert!(oracle.is_ok(), "{bytes:02x?} esp={esp:x}: {oracle:?}");
        assert_eq!(
            (frame.exit, count),
            (lower::EXIT_BOUNDARY, 1),
            "{bytes:02x?}"
        );
        assert_eq!(frame.regs, expected.regs, "{bytes:02x?}");
        assert_eq!(frame.eip, expected.eip, "{bytes:02x?}");
        assert_eq!(
            frame.eflags() | 2,
            expected.effective_eflags(),
            "{bytes:02x?}"
        );
    }
    assert_eq!(native.data, memory.data, "{bytes:02x?}");
}

fn checked_stack_operations_match_ring3_interpreter() {
    for stack in [
        SegmentCache::new(0x013f, 0, 0xce60, 0xc0f6),
        SegmentCache::new(0x013f, 0x0020_0000, 0x000f_ffff, 0xc0f2),
    ] {
        for bytes in CHECKED_STACK_OPS {
            checked_stack_case(bytes, stack, 0x10100, 0x10120, false);
        }
    }
}

fn checked_stack_limits_preserve_precise_fault_state() {
    let down = SegmentCache::new(0x013f, 0, 0xce60, 0xc0f6);
    for bytes in [
        &[0x50][..],
        &[0x54],
        &[0x60],
        &[0x9c],
        &[0x1e],
        &[0xe8, 0x7b, 0, 0, 0],
        &[0xff, 0xd0],
        &[0xff, 0xd4],
    ] {
        checked_stack_case(bytes, down, 0xce61, 0xce61, true);
    }
    // Last legal dword: the load succeeds and ESP wraps. One byte later
    // the segment range fails, before any native register or memory commit.
    for bytes in [&[0x58][..], &[0xc3], &[0xc2, 16, 0]] {
        checked_stack_case(bytes, down, u32::MAX - 3, u32::MAX - 3, false);
        checked_stack_case(bytes, down, u32::MAX - 2, u32::MAX - 2, true);
    }
    let up = SegmentCache::new(0x013f, 0x0020_0000, 0x000f_ffff, 0xc0f2);
    for bytes in [&[0x58][..], &[0xc3], &[0x61], &[0x9d], &[0xc9]] {
        checked_stack_case(bytes, up, 0x000f_fffe, 0x000f_fffe, true);
    }
    for bytes in [&[0x50][..], &[0x60]] {
        checked_stack_case(bytes, up, 0x0010_0001, 0x0010_0001, true);
    }
}

fn word_stack_or_operand_ends_before_stack_operation() {
    for word_operand in [false, true] {
        let operations = if word_operand {
            // Immediate and relative encodings here have their word width.
            &[
                &[0x50][..],
                &[0x58],
                &[0x60],
                &[0x61],
                &[0x9c],
                &[0x9d],
                &[0x1e],
                &[0xe8, 0, 0],
                &[0xff, 0xd0],
                &[0xc3],
                &[0xc2, 8, 0],
                &[0xc9],
            ][..]
        } else {
            CHECKED_STACK_OPS
        };
        for op in operations {
            let mut bytes = alloc::vec![0x90];
            if word_operand {
                bytes.push(0x66);
            }
            bytes.extend_from_slice(op);
            let facts = if word_operand { STACK32_FACT } else { 0 };
            let decoded = decode::block_extended(&bytes, 0x100, 64);
            assert_eq!(decoded.byte_len, bytes.len());
            let compiled = lower::block(&decoded, facts).unwrap();
            assert_eq!(
                (compiled.instructions, compiled.bytes),
                (1, 1),
                "{bytes:02x?}"
            );
            let fixture = Fixture::publish(compiled);
            let mut cpu = flag_cpu(3, 0x202);
            let stack = SegmentCache::new(
                0x013f,
                0x0020_0000,
                0xffff,
                if word_operand { 0xc0f2 } else { 0x80f2 },
            );
            cpu.set_seg_cache(SegmentReg::Ss, stack);
            cpu.regs[0] = 0x180;
            cpu.regs[4] = if word_operand { 0xed00 } else { 0xabcd_ed00 };
            cpu.regs[5] = if word_operand { 0xed20 } else { 0xabcd_ed20 };
            let mut expected = cpu.clone();
            let mut memory = stack_memory(&bytes, stack, 0xed00);
            let mut native = memory.clone();
            let (frame, count) = fixture.run_with(&mut cpu, 2);
            assert_eq!(
                (frame.exit, count, frame.eip),
                (lower::EXIT_BOUNDARY, 1, 0x101)
            );
            assert_eq!(frame.regs, cpu.regs);
            assert_eq!(frame.eflags() | 2, cpu.effective_eflags());
            cpu.regs = frame.regs;
            cpu.eip = frame.eip;
            cpu.replace_eflags(frame.eflags() | 2);
            Interpreter::step(&mut expected, &mut memory).unwrap(); // NOP
            let oracle = Interpreter::step(&mut expected, &mut memory);
            let fallback = Interpreter::step(&mut cpu, &mut native);
            assert_eq!(fallback, oracle, "{bytes:02x?}");
            if !word_operand && matches!(*op, [0xff, 0x74, 0x24, 4] | [0xff, 0x14, 0x24]) {
                // SS.B selects SP for the implicit stack access, but the
                // explicit memory operand still uses the full 32-bit ESP.
                assert_eq!(
                    oracle,
                    Err(crate::x86::StepError::StackFault {
                        eip: 0x101,
                        code: 0,
                    }),
                    "{bytes:02x?}"
                );
            } else {
                assert!(oracle.is_ok(), "{bytes:02x?}: {oracle:?}");
            }
            assert_eq!(cpu.regs, expected.regs, "{bytes:02x?}");
            assert_eq!(cpu.eip, expected.eip);
            assert_eq!(cpu.effective_eflags(), expected.effective_eflags());
            assert_eq!(native.data, memory.data);
        }
    }
}

fn narrow_rotates_exchanges_and_segment_reads_match_interpreter() {
    for group in 0..4 {
        for register in [0, 3, 4, 7] {
            let modrm = 0xc0 | group << 3 | register;
            for opcode in [0xd0, 0xd1] {
                compare(&[0x66, opcode, modrm], 40);
                // A following consumer sees CF and OF through the record.
                compare(
                    &[0x66, opcode, modrm, 0x0f, 0x92, 0xc2, 0x0f, 0x90, 0xc1],
                    40,
                );
            }
            if group < 2 {
                for opcode in [0xd2, 0xd3] {
                    for count in [0, 1, 7, 8, 9, 15, 16, 17, 31, 32] {
                        compare(&[0xb1, count, 0x66, opcode, modrm], 12);
                    }
                }
                for count in [1, 8, 13, 16, 24, 31] {
                    compare(&[0xc0, modrm, count], 12);
                    compare(&[0x66, 0xc1, modrm, count], 12);
                }
            }
        }
    }
    for modrm in [0xc0, 0xc4, 0xe0, 0xe4, 0xd9, 0xfb, 0xc3] {
        compare(&[0x86, modrm], 20);
    }
    for segment in [0, 1, 2, 3, 5] {
        compare(&[0x8c, 0xc0 | segment << 3 | 2], 4);
        compare(&[0x66, 0x8c, 0xc0 | segment << 3 | 2], 4);
    }
}

pub const ALL: &[(&str, fn())] = &[
    (
        "register_alu_matches_interpreter",
        register_alu_matches_interpreter,
    ),
    (
        "carry_chains_and_partial_flag_writers_match_interpreter",
        carry_chains_and_partial_flag_writers_match_interpreter,
    ),
    (
        "chained_conditions_consume_incoming_flags",
        chained_conditions_consume_incoming_flags,
    ),
    (
        "conditions_branch_set_and_move_like_the_interpreter",
        conditions_branch_set_and_move_like_the_interpreter,
    ),
    (
        "extended_loop_decode_is_isolated",
        extended_loop_decode_is_isolated,
    ),
    (
        "loops_preserve_flags_and_wrap_ecx",
        loops_preserve_flags_and_wrap_ecx,
    ),
    (
        "pushad_popad_restore_registers_and_skip_saved_esp",
        pushad_popad_restore_registers_and_skip_saved_esp,
    ),
    (
        "pushad_popad_page_splits_exit_before_any_effect",
        pushad_popad_page_splits_exit_before_any_effect,
    ),
    (
        "flat_stack_sequences_check_both_pages_before_the_first_access",
        flat_stack_sequences_check_both_pages_before_the_first_access,
    ),
    (
        "stack_spans_recheck_access_after_native_return",
        stack_spans_recheck_access_after_native_return,
    ),
    (
        "pushfd_images_match_interpreter",
        pushfd_images_match_interpreter,
    ),
    (
        "popfd_bits_privilege_and_precise_exits_match_interpreter",
        popfd_bits_privilege_and_precise_exits_match_interpreter,
    ),
    (
        "cli_sti_privilege_and_exit_kinds_match_interpreter",
        cli_sti_privilege_and_exit_kinds_match_interpreter,
    ),
    (
        "only_ram_can_supply_native_segment_descriptors",
        only_ram_can_supply_native_segment_descriptors,
    ),
    ("live_fs_gs_in_32_bit_chains", live_fs_gs_in_32_bit_chains),
    (
        "reloaded_fs_reads_the_current_descriptor",
        reloaded_fs_reads_the_current_descriptor,
    ),
    (
        "split_stack_runs_resume_at_budget_boundaries",
        split_stack_runs_resume_at_budget_boundaries,
    ),
    (
        "tsc_wraps_across_native_and_interpreted_steps",
        tsc_wraps_across_native_and_interpreted_steps,
    ),
    (
        "cold_write_retires_a_native_target",
        cold_write_retires_a_native_target,
    ),
    (
        "reenable_jit_reads_current_segments",
        reenable_jit_reads_current_segments,
    ),
    (
        "real_mode_with_cached_32_bit_cs_stays_interpreted",
        real_mode_with_cached_32_bit_cs_stays_interpreted,
    ),
    (
        "sti_shadow_and_popfd_pending_irq",
        sti_shadow_and_popfd_pending_irq,
    ),
    (
        "shifts_multiplies_and_bit_operations_match_interpreter",
        shifts_multiplies_and_bit_operations_match_interpreter,
    ),
    (
        "memory_bit_strings_use_signed_indices",
        memory_bit_strings_use_signed_indices,
    ),
    (
        "xchg16_preserves_high_halves_and_memory_boundaries",
        xchg16_preserves_high_halves_and_memory_boundaries,
    ),
    (
        "push_segment_only_writes_the_selector_word",
        push_segment_only_writes_the_selector_word,
    ),
    (
        "rcl_rcr_one_match_interpreter_and_preserve_other_flags",
        rcl_rcr_one_match_interpreter_and_preserve_other_flags,
    ),
    (
        "lods_stos_width_direction_and_precise_misses",
        lods_stos_width_direction_and_precise_misses,
    ),
    (
        "moves_extensions_and_exchanges_match_interpreter",
        moves_extensions_and_exchanges_match_interpreter,
    ),
    (
        "memory_operands_exit_before_the_access_without_a_translation",
        memory_operands_exit_before_the_access_without_a_translation,
    ),
    (
        "blocks_reserve_their_whole_length_from_the_budget",
        blocks_reserve_their_whole_length_from_the_budget,
    ),
    (
        "division_matches_interpreter_and_leaves_before_a_fault",
        division_matches_interpreter_and_leaves_before_a_fault,
    ),
    (
        "cs_override_checks_live_rights_and_last_byte",
        cs_override_checks_live_rights_and_last_byte,
    ),
    (
        "checked_data_segments_match_interpreter_ranges_and_faults",
        checked_data_segments_match_interpreter_ranges_and_faults,
    ),
    (
        "quiet_sti_and_popfd_continue_in_the_native_chain",
        quiet_sti_and_popfd_continue_in_the_native_chain,
    ),
    (
        "checked_stack_operations_match_ring3_interpreter",
        checked_stack_operations_match_ring3_interpreter,
    ),
    (
        "checked_stack_limits_preserve_precise_fault_state",
        checked_stack_limits_preserve_precise_fault_state,
    ),
    (
        "word_stack_or_operand_ends_before_stack_operation",
        word_stack_or_operand_ends_before_stack_operation,
    ),
    (
        "narrow_rotates_exchanges_and_segment_reads_match_interpreter",
        narrow_rotates_exchanges_and_segment_reads_match_interpreter,
    ),
];
