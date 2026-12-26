use super::{
    memory::Memory,
    rv32::{Cause, Core},
};
use r86::chipjit::compile;
use r86::x86::jit::rv32::store;
#[path = "../jit/cache.rs"]
mod cache;
use r86::x86::{Bus, Cpu, Interpreter, MemError, PhysAddr};

struct Ram(Vec<u8>);
impl Bus for Ram {
    fn read_phys_u8(&mut self, addr: PhysAddr) -> Result<u8, MemError> {
        self.0
            .get(addr.0 as usize)
            .copied()
            .ok_or(MemError::OutOfRange { addr })
    }
    fn probe_phys_write_u8(&mut self, addr: PhysAddr) -> Result<(), MemError> {
        self.0
            .get(addr.0 as usize)
            .map(|_| ())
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
fn words(memory: &mut Memory, at: u32, data: &[u32]) {
    memory
        .write(
            at,
            &data
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<_>>(),
        )
        .unwrap();
}
const BACKING: usize = 0x10000;
fn word(core: &mut Core, memory: &mut Memory, instruction: u32, a: u32, b: u32) {
    words(memory, 0x7fc, &[0x0000100f, instruction]);
    core.pc = 0x7fc;
    core.x[1] = a;
    core.x[2] = b;
    assert!(core.step(memory).unwrap().is_none()); // FENCE.I publishes the replaced setup word.
    let trap = core.step(memory).unwrap();
    assert!(
        trap.is_none(),
        "word={instruction:08x} a={a:08x} b={b:08x}: {trap:?}"
    );
}
fn r(op: u32, f: u32, k: u32, rd: u32, a: u32, b: u32) -> u32 {
    op | rd << 7 | f << 12 | a << 15 | b << 20 | k << 25
}
fn i(op: u32, f: u32, rd: u32, a: u32, imm: u32) -> u32 {
    op | rd << 7 | f << 12 | a << 15 | (imm & 4095) << 20
}
fn native_fixture(
    block: &compile::Block,
    regs: [u32; 8],
    flags: u32,
    ram: &[u8],
    bases: [u32; 6],
    ticks: u32,
) -> (Core, Memory) {
    let mut core = Core::new(0x1000);
    let mut memory = Memory::new(0x20000);
    memory.ram[BACKING..BACKING + ram.len()].copy_from_slice(ram);
    words(&mut memory, 0x2000, &block.words);
    word(
        &mut core,
        &mut memory,
        r(0x2b, 4, 0, 0, 1, 2),
        BACKING as u32,
        0x20000,
    );
    word(&mut core, &mut memory, r(0x2b, 5, 0, 0, 1, 2), 1, 1);
    for (seg, base) in bases.into_iter().enumerate() {
        // Match enter_protected_flat, including FS and GS.
        word(
            &mut core,
            &mut memory,
            i(0x7b, 7, compile::SELECTOR + seg as u32, 1, 0),
            if seg == 1 { 0x10 } else { 0x18 },
            0,
        );
        word(
            &mut core,
            &mut memory,
            r(0x2b, 6, 3, seg as u32, 1, 2),
            base,
            u32::MAX,
        );
    }
    for page in (0..0x10000).step_by(4096) {
        word(
            &mut core,
            &mut memory,
            r(0x2b, 1, 0, 0, 1, 2),
            page,
            (BACKING as u32 + page) | 3,
        );
    }
    for (n, value) in regs.into_iter().enumerate() {
        word(
            &mut core,
            &mut memory,
            i(0x7b, 7, n as u32 + 8, 1, 0),
            value,
            0,
        );
    }
    word(&mut core, &mut memory, i(0x7b, 7, 16, 1, 0), 0x1000, 0);
    let step = if flags & 0x400 != 0 { u32::MAX } else { 1 };
    word(&mut core, &mut memory, i(0x7b, 7, 17, 1, 0), step, 0);
    word(&mut core, &mut memory, i(0x7b, 7, 18, 1, 0), flags, 0);
    word(&mut core, &mut memory, i(0x7b, 7, 19, 1, 0), 0x257fd5, 0);
    for (n, value) in compile::LITERALS.into_iter().enumerate() {
        word(
            &mut core,
            &mut memory,
            i(0x7b, 7, 20 + n as u32, 1, 0),
            value,
            0,
        );
    }
    word(&mut core, &mut memory, i(0x0b, 4, 0, 1, 0), flags, 0);
    word(&mut core, &mut memory, i(0x6b, 5, 0, 1, 0), ticks, 0);
    words(&mut memory, 0x1000, &[i(0x7b, 4, 0, 10, 0), 0x00100073]);
    core.pc = 0x1000;
    core.x[10] = 0x2000 + compile::ENTRY_OFFSET;
    (core, memory)
}
fn differential(bytes: &[u8], regs: [u32; 8], flags: u32, limit: usize) {
    differential_memory(bytes, regs, flags, limit, &[], [0; 6]);
}
fn differential_memory(
    bytes: &[u8],
    regs: [u32; 8],
    flags: u32,
    limit: usize,
    data: &[(usize, u32)],
    bases: [u32; 6],
) {
    let block =
        compile::block(bytes, 0x1000, bases[1], u32::MAX, limit).expect("nonempty native block");
    let mut oracle = Cpu::new();
    oracle.enter_protected_flat(0x1000, 0);
    oracle.regs = regs;
    oracle.replace_eflags(flags);
    for (n, seg) in [
        r86::x86::SegmentReg::Es,
        r86::x86::SegmentReg::Cs,
        r86::x86::SegmentReg::Ss,
        r86::x86::SegmentReg::Ds,
        r86::x86::SegmentReg::Fs,
        r86::x86::SegmentReg::Gs,
    ]
    .into_iter()
    .enumerate()
    {
        let mut cache = oracle.seg(seg);
        cache.base = bases[n];
        oracle.set_seg_cache(seg, cache);
    }
    let initial_flags = oracle.effective_eflags();
    let mut bus = Ram(vec![0; 65536]);
    bus.0[0x1000..0x1000 + bytes.len()].copy_from_slice(bytes);
    for &(at, value) in data {
        bus.0[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    let (mut native, mut memory) = native_fixture(
        &block,
        regs,
        initial_flags,
        &bus.0,
        bases,
        block.instructions,
    );
    for _ in 0..block.instructions {
        Interpreter::step(&mut oracle, &mut bus).unwrap();
    }
    let original_bank = native.x;
    assert_eq!(
        native.run(&mut memory, 100000).unwrap().cause,
        Cause::Breakpoint,
        "code={bytes:02x?}"
    );
    assert_eq!(native.x, original_bank, "runtime bank clobbered");
    assert_eq!(native.bank_enters, 1);
    let banks = native.register_banks();
    word(
        &mut native,
        &mut memory,
        i(0x0b, 5, 3, 1, 0),
        banks[1][18],
        0,
    );
    assert_eq!(
        (&banks[1][8..16], banks[1][16], native.x[3]),
        (&oracle.regs[..], oracle.eip, oracle.effective_eflags()),
        "code={bytes:02x?} input={regs:08x?} flags={initial_flags:x}"
    );
    assert_eq!(
        &memory.ram[BACKING..BACKING + 65536],
        &bus.0,
        "guest memory: {bytes:02x?}"
    );
}
fn random(seed: &mut u32) -> u32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    *seed
}

#[test]
fn b1_native_register_lowering_matches_shared_interpreter() {
    let mut programs: Vec<Vec<u8>> = vec![
        vec![0x90],
        vec![0xb8, 0xff, 0xff, 0xff, 0xff],
        vec![0x66, 0xb8, 0x34, 0x12],
        vec![0xb4, 0xa5],
        vec![0x89, 0xc8],
        vec![0x88, 0xe0],
        vec![0x88, 0xc4],
        vec![0x8d, 0x44, 0x8b, 0xfc],
        vec![0x66, 0x8d, 0x44, 0x8b, 0xfc],
        vec![0x40],
        vec![0x48],
        vec![0x66, 0x40],
        vec![0xfe, 0xc4],
        vec![0xfe, 0xcc],
        vec![0x85, 0xc8],
        vec![0x84, 0xe0],
        vec![0x83, 0xc0, 0xff, 0x89, 0xc3, 0x43, 0x39, 0xc3, 0x75, 0xf7],
    ];
    for op in [
        0x00, 0x01, 0x02, 0x03, 0x08, 0x09, 0x10, 0x11, 0x12, 0x13, 0x18, 0x19, 0x1a, 0x1b, 0x20,
        0x21, 0x28, 0x29, 0x30, 0x31, 0x38, 0x39,
    ] {
        programs.push(vec![op, 0xc8]);
        programs.push(vec![op, 0xe0]);
        if op & 1 != 0 {
            programs.push(vec![0x66, op, 0xc8]);
        }
    }
    let edges = [
        0, 1, 0x7f, 0x80, 0xff, 0x100, 0x7fff, 0x8000, 0xffff, 0x10000, 0x7fffffff, 0x80000000,
        0xffffffff,
    ];
    let mut seed = 0x87344;
    for program in &programs {
        for &a in &edges {
            for &b in &edges {
                let mut regs = core::array::from_fn(|_| random(&mut seed));
                regs[0] = a;
                regs[1] = b;
                differential(program, regs, 0x202 | (random(&mut seed) & 0x8d5), 16);
            }
        }
    }
}

#[test]
fn b1_unary_test_extend_and_near_conditions_match_interpreter() {
    let mut programs = Vec::new();
    for prefix in [&[][..], &[0x66][..]] {
        for reg in 0..8 {
            for group in [2, 3] {
                programs.push([prefix, &[0xf7, 0xc0 | group << 3 | reg]].concat());
                programs.push(vec![0xf6, 0xc0 | group << 3 | reg]);
            }
            let imm = if prefix.is_empty() {
                &[0x81, 0x80, 0, 0x80][..]
            } else {
                &[0x81, 0x80][..]
            };
            programs.push([prefix, &[0xf7, 0xc0 | reg], imm].concat());
            programs.push(vec![0xf6, 0xc0 | reg, 0x81]);
            for opcode in [0xb6, 0xb7, 0xbe, 0xbf] {
                programs.push([prefix, &[0x0f, opcode, 0xc0 | reg]].concat());
            }
        }
    }
    for value in [0, 1, 0x80, 0xff, 0x8000, 0xffff, 0x80000000, u32::MAX] {
        for flags in [2, 0x8d7] {
            for bytes in &programs {
                differential(bytes, [value; 8], flags, 1);
            }
        }
    }
    for cc in 0..16 {
        for status in 0..64 {
            let flags = [0, 2, 4, 6, 7, 11]
                .iter()
                .enumerate()
                .fold(2, |f, (i, bit)| f | ((status >> i) & 1) << bit);
            differential(&[0x0f, 0x80 | cc, 0xff, 0xff, 0x7f, 0], [0; 8], flags, 1);
            differential_memory(
                &[0x0f, 0x90 | cc, 0x43, 4],
                [0, 0, 0, 0x4080, 0, 0, 0, 0],
                flags,
                1,
                &[(0x4084, 0x12345678)],
                [0; 6],
            );
        }
    }
}

#[test]
fn b1_native_branches_match_all_status_combinations() {
    for condition in 0..16 {
        for bits in 0..64 {
            let flags = [0, 2, 4, 6, 7, 11]
                .iter()
                .enumerate()
                .fold(0x202, |flags, (n, shift)| {
                    flags | ((bits >> n) & 1) << shift
                });
            differential(&[0x70 + condition, 0x80], [0; 8], flags, 16);
        }
    }
    differential(&[0xe9, 0xfb, 0xef, 0xff, 0xff], [0; 8], 0x202, 16);
}

#[test]
fn b1_carry_chains_cross_partial_updates_and_plain_rv_operations() {
    // ADD sets carry; INC and MOV must preserve it; ADC/SBB consume the most
    // recently committed status. Finish with each condition to observe flags.
    let mut seed = 0x578abcd;
    for value in [0, 1, 0xff, 0xffff, 0x7fffffff, 0x80000000, u32::MAX] {
        for condition in 0..16 {
            for prefix in [&[][..], &[0x66][..]] {
                let mut bytes = vec![
                    0xb8, 0xff, 0xff, 0xff, 0xff, 0x83, 0xc0, 1, 0x41, 0x89, 0xff,
                ];
                bytes.extend_from_slice(prefix);
                bytes.extend_from_slice(&[0x83, 0xd2, 0, 0x80, 0xdc, 0, 0x70 + condition, 0x10]);
                let mut regs = core::array::from_fn(|_| random(&mut seed));
                regs[2] = value;
                differential(&bytes, regs, 0x203, 16);
            }
        }
    }
}

#[test]
fn b1_sign_extended_immediates_use_guest_width_for_carry_and_borrow() {
    for group in [0u8, 1, 2, 3, 4, 5, 6, 7] {
        for immediate in [0x80, 0xff, 0, 1, 0x7f] {
            for value in [
                0u32,
                1,
                0x7f,
                0x80,
                0xff,
                0x7fff,
                0x8000,
                0xff80,
                0xffff,
                u32::MAX,
            ] {
                let regs = [value, 0, 0, 0, 0, 0, 0, 0];
                for flags in [2, 0x8d7] {
                    differential(&[0x66, 0x83, 0xc0 | group << 3, immediate], regs, flags, 16);
                    differential(&[0x83, 0xc0 | group << 3, immediate], regs, flags, 16);
                    differential(&[0x80, 0xc0 | group << 3, immediate], regs, flags, 16);
                }
            }
        }
    }
}

#[test]
fn b1_native_stops_before_unsupported_and_instruction_limits() {
    for bytes in [
        &[0x66, 0xf7, 0xe0][..], // Word MUL and DIV remain interpreted.
        &[0x66, 0xf7, 0xf0],
        &[0xcd, 0x80],
        &[0x0f, 0x20, 0xc0],
        &[0xf4],
        &[0xd2, 0xd0],    // RCL AL, CL.
        &[0xc0, 0xd8, 2], // RCR AL, 2.
    ] {
        assert!(
            compile::block(bytes, 0x1000, 0, u32::MAX, 16).is_none(),
            "{bytes:02x?}"
        );
        let mut prefix = vec![0x40];
        prefix.extend_from_slice(bytes);
        let block = compile::block(&prefix, 0x1000, 0, u32::MAX, 16).unwrap();
        assert_eq!((block.instructions, block.source_bytes), (1, 1));
        differential(&prefix, [0; 8], 0x202, 16);
    }
    assert!(compile::block(&[0x90], 0x1000, 0, u32::MAX, 0).is_none());
    assert_eq!(
        compile::block(&[0x40; 32], 0x1000, 0, u32::MAX, 100)
            .unwrap()
            .instructions,
        32
    );
    differential(&[0x40; 32], [0; 8], 0x203, 3);
}

#[test]
fn b1_moves_preserve_other_lanes_and_flags_for_all_register_aliases() {
    let regs = [
        0x807f12a5, 0xfecdbc01, 0x01020304, 0xffeeddcc, 0x12345678, 0x87654321, 0x7fff8000,
        0x0000ffff,
    ];
    for dst in 0..8 {
        for src in 0..8 {
            for flags in [2, 0x8d7] {
                differential(&[0x88, 0xc0 | src << 3 | dst], regs, flags, 16);
                differential(&[0x66, 0x89, 0xc0 | src << 3 | dst], regs, flags, 16);
                differential(&[0x89, 0xc0 | src << 3 | dst], regs, flags, 16);
            }
        }
    }
}

#[test]
fn b1_scaled_lea_preserves_flags_wraps_and_reads_old_aliases() {
    let regs = [
        0x80000001, 0x7fffffff, 0xffff0001, 0x12345678, 0xabcdefff, 0xfffffff0, 0x01020304,
        0xdeadbeef,
    ];
    for base in 0..8 {
        for index in 0..8 {
            for scale in 0..4 {
                for dst in [base, index] {
                    let instruction = [0x8d, 0x44 | dst << 3, scale << 6 | index << 3 | base, 0x80];
                    differential(&instruction, regs, 0x8d7, 16);
                    let mut narrow = vec![0x66];
                    narrow.extend_from_slice(&instruction);
                    differential(&narrow, regs, 0x8d7, 16);
                }
            }
        }
    }
    // Absent base with scaled index, and absolute disp32; neither may read a
    // nonexistent guest base or lose the upper half of a word destination.
    for bytes in [
        &[0x8d, 0x04, 0xc5, 0xfc, 0xff, 0xff, 0xff][..],
        &[0x66, 0x8d, 0x05, 0xff, 0xff, 0xff, 0xff],
    ] {
        differential(bytes, regs, 0x8d7, 16);
    }
}

#[test]
fn b1_memory_mov_extend_alu_and_stack_match_interpreter() {
    let mut programs = vec![
        vec![0x8b, 0x00],
        vec![0x89, 0x18],
        vec![0x88, 0x20],
        vec![0x8a, 0x20],
        vec![0x66, 0x89, 0x08],
        vec![0x66, 0x8b, 0x08],
        vec![0xc7, 0x00, 0xff, 0xff, 0xff, 0xff],
        vec![0xc6, 0x00, 0x80],
        vec![0x66, 0xc7, 0x00, 0x34, 0x12],
        vec![0x8b, 0x44, 0x8b, 0xfc],
        vec![0x89, 0x44, 0x8b, 0xfc],
        vec![0x8b, 0x85, 0x00, 0x10, 0, 0],
        vec![0x89, 0x85, 0x00, 0x10, 0, 0],
        vec![0xff, 0x00],
        vec![0xff, 0x08],
        vec![0xfe, 0x00],
        vec![0xfe, 0x08],
        vec![0x66, 0xff, 0x00],
        vec![0x66, 0xff, 0x08],
        vec![0xff, 0x30],
        vec![0x68, 0xff, 0xff, 0xff, 0xff],
        vec![0x6a, 0x80],
        vec![0xff, 0x74, 0x24, 0x04], // PUSH [ESP+4] reads before changing ESP.
    ];
    for op in [0xb6, 0xb7, 0xbe, 0xbf] {
        programs.push(vec![0x0f, op, 0x08]);
        programs.push(vec![0x66, 0x0f, op, 0x08]);
        programs.push(vec![0x0f, op, 0xcc]); // high/word source alias
    }
    for group in 0..8 {
        for (op, modrm) in [
            (group * 8 + 1, 0x08),
            (group * 8 + 3, 0x08),
            (group * 8, 0x20),
            (group * 8 + 2, 0x20),
        ] {
            programs.push(vec![op, modrm]);
            if op & 1 != 0 {
                programs.push(vec![0x66, op, modrm]);
            }
        }
        programs.push(vec![0x83, group << 3, 0xff]);
        programs.push(vec![0x66, 0x83, group << 3, 0xff]);
        programs.push(vec![0x80, group << 3, 0xff]);
    }
    programs.extend([
        vec![0x85, 0x08],
        vec![0x84, 0x20],
        vec![0xf7, 0x00, 0xff, 0, 0, 0],
        vec![0x66, 0xf7, 0x00, 0xff, 0],
        vec![0xf6, 0x00, 0x80],
    ]);
    for reg in 0..8 {
        programs.push(vec![0x50 + reg]);
        programs.push(vec![0x58 + reg]);
    }
    for value in [0, 1, 0x80, 0xffff, 0x80000000, 0xffffffff] {
        for flags in [0x202, 0xad7] {
            for program in &programs {
                let regs = [0x4080, 7, value, 0x4200, 0x4800, 0x4300, value, value];
                let data = [
                    (0x4080, value),
                    (0x4800, value),
                    (0x4804, value),
                    (0x4218, value),
                    (0x5300, value),
                ];
                differential_memory(program, regs, flags, 16, &data, [0; 6]);
            }
        }
    }
    // Other-segment XLD/XSW and based DS/SS use the same guest offset rules.
    for (prefix, seg) in [(0x26, 0), (0x36, 2), (0x3e, 3), (0x64, 4), (0x65, 5)] {
        let mut bases = [0; 6];
        bases[seg] = 0x1000;
        for program in [
            [prefix, 0x8b, 0x08],
            [prefix, 0x89, 0x08],
            [prefix, 0x01, 0x08],
            [prefix, 0x02, 0x20],
        ] {
            differential_memory(
                &program,
                [0x4080, 0xfeca1234, 0, 0, 0x4800, 0, 0, 0],
                0xad7,
                16,
                &[(0x5080, 0x817fff80)],
                bases,
            );
        }
    }
}

#[test]
fn b1_shifts_preserve_neighbour_bytes_and_read_zero_count_memory() {
    for count in [0, 1, 4, 8, 16, 17, 31, 32, 255] {
        let regs = [
            0x4080,
            0xa53c8100 | u32::from(count),
            0xabcd0180,
            0,
            0,
            0,
            0,
            0,
        ];
        for bytes in [
            &[0xd0, 0xe9][..],
            &[0xc0, 0xea, count],
            &[0xd2, 0xfd],
            &[0xd2, 0xc1],
            &[0x66, 0xd3, 0xca],
            &[0x66, 0xc1, 0xe2, count],
            &[0xc0, 0x38, count],
            &[0x66, 0xc1, 0x20, count],
            &[0xc1, 0x28, count],
            &[0xc0, 0x08, count],
            &[0x66, 0xc1, 0x00, count],
            &[0xc1, 0x08, count],
        ] {
            differential_memory(bytes, regs, 0xad7, 16, &[(0x4080, 0xdead81ff)], [0; 6]);
        }
    }
}

#[test]
fn b1_carry_rotates_and_double_shifts_read_old_inputs() {
    for count in [0, 1, 2, 31, 32, 33, 255] {
        let regs = [0x4080, 0x7fffee00 | count, 0x80000001, 0, 0, 0, 0, 0];
        for flags in [0x202, 0xad7] {
            for code in [
                &[0x0f, 0xa5, 0xd1][..], // SHLD ECX, EDX, CL
                &[0x0f, 0xad, 0xca],     // SHRD EDX, ECX, CL
                &[0x0f, 0xa4, 0xd1, count as u8],
                &[0x0f, 0xac, 0xd2, count as u8],
                &[0xd0, 0xd5, 0x66, 0xd1, 0xda, 0xd1, 0xd1],
            ] {
                differential(code, regs, flags, 16);
            }
        }
    }
    for code in [&[0xd0, 0x10][..], &[0x66, 0xd1, 0x18], &[0xd1, 0x10]] {
        differential_memory(
            code,
            [0x4080, 0, 0, 0, 0, 0, 0, 0],
            0xad7,
            16,
            &[(0x4080, 0x80417f01)],
            [0; 6],
        );
    }
}

#[test]
fn b1_rotate_full_turn_reads_without_a_write_grant() {
    let regs = [0x4080, 0, 0, 0, 0, 0, 0, 0];
    for (count, cause) in [
        (0, Cause::Breakpoint),
        (8, Cause::Breakpoint),
        (1, Cause::GuestService),
    ] {
        let code = [0xc0, 0x08, count]; // ROR byte [EAX], imm8
        let block = compile::block(&code, 0x1000, 0, u32::MAX, 1).unwrap();
        let (mut c, mut m) = native_fixture(&block, regs, 0x202, &[0; 65536], [0; 6], 1);
        m.ram[0x14080] = 0x81;
        word(&mut c, &mut m, r(0x2b, 1, 0, 0, 1, 2), 0x4000, 0x14001);
        c.pc = 0x1000;
        assert_eq!(c.run(&mut m, 1000).unwrap().cause, cause);
        assert_eq!(m.ram[0x14080], 0x81);
        word(&mut c, &mut m, i(0x0b, 5, 3, 1, 0), 0x202, 0);
        assert_eq!(c.x[3], if count == 8 { 0xa03 } else { 0x202 });
    }
}

#[test]
fn b1_dword_shifts_rotates_and_setcc_match_interpreter() {
    for group in [0, 1, 4, 5, 7] {
        for count in [0, 1, 2, 7, 16, 31, 32, 33, 255] {
            for value in [0, 1, 0x80000000, 0x7fffffff, 0xffffffff] {
                for flags in [0x202, 0xad7] {
                    let regs = [value, count, 0, 0, 0, 0, 0, 0];
                    differential(&[0xc1, 0xc0 | group << 3, count as u8], regs, flags, 16);
                    differential(&[0xd3, 0xc0 | group << 3], regs, flags, 16);
                }
            }
        }
    }
    for cc in 0..16 {
        for state in 0..64 {
            let flags = [0, 2, 4, 6, 7, 11]
                .into_iter()
                .enumerate()
                .fold(0x202, |f, (n, bit)| f | ((state >> n) & 1) << bit);
            for reg in 0..8 {
                differential(&[0x0f, 0x90 + cc, 0xc0 | reg], [0xaabbccdd; 8], flags, 16);
            }
        }
    }
}

#[test]
fn b1_call_jump_return_and_stack_aliases_match_interpreter() {
    for bytes in [
        &[0xe8, 0x40, 0, 0, 0][..],
        &[0xff, 0xd0],
        &[0xff, 0xd4],
        &[0xff, 0x10],
        &[0xff, 0x54, 0x24, 4],
        &[0xc3],
        &[0xc2, 0x34, 0x12],
        &[0xff, 0xe0],
        &[0xff, 0x20],
    ] {
        differential_memory(
            bytes,
            [0x4080, 0, 0, 0, 0x4800, 0, 0, 0],
            0xad7,
            16,
            &[(0x4080, 0x2000), (0x4800, 0x3000), (0x4804, 0x4000)],
            [0; 6],
        );
    }
    // CALL target; ADD EAX,2; HLT; target: ADD EAX,3; RET.
    // The hardware return stack returns into the caller's adjacent stable stub,
    // which dispatches the return block without copying any guest registers.
    let code = [0xe8, 4, 0, 0, 0, 0x83, 0xc0, 2, 0xf4, 0x83, 0xc0, 3, 0xc3];
    let entry = compile::block(&code, 0x1000, 0, u32::MAX, 16).unwrap();
    let target = compile::block(&code[9..], 0x1009, 0, u32::MAX, 16).unwrap();
    let ret = compile::block(&code[5..9], 0x1005, 0, u32::MAX, 16).unwrap();
    let regs = [7, 0, 0, 0, 0x4800, 0, 0, 0];
    let mut ram = vec![0; 65536];
    ram[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let (mut native, mut memory) = native_fixture(&entry, regs, 0x203, &ram, [0; 6], 4);
    words(&mut memory, 0x6000, &target.words);
    words(&mut memory, 0x7000, &ret.words);
    word(
        &mut native,
        &mut memory,
        r(0x6b, 1, 0, 0, 1, 2),
        0x1009,
        0x6000 + compile::ENTRY_OFFSET,
    );
    word(
        &mut native,
        &mut memory,
        r(0x6b, 1, 0, 0, 1, 2),
        0x1005,
        0x7000 + compile::ENTRY_OFFSET,
    );
    native.pc = 0x1000;
    assert_eq!(
        native.run(&mut memory, 1000).unwrap().cause,
        Cause::Breakpoint
    );
    assert_eq!(native.bank_enters, 1);
    let mut oracle = Cpu::new();
    oracle.enter_protected_flat(0x1000, 0x4800);
    oracle.regs = regs;
    oracle.replace_eflags(0x203);
    let mut bus = Ram(ram);
    for _ in 0..4 {
        Interpreter::step(&mut oracle, &mut bus).unwrap();
    }
    let banks = native.register_banks();
    word(&mut native, &mut memory, i(0x0b, 5, 3, 1, 0), 0x203, 0);
    assert_eq!(
        (&banks[1][8..16], banks[1][16], native.x[3]),
        (&oracle.regs[..], oracle.eip, oracle.effective_eflags())
    );
    assert_eq!(&memory.ram[BACKING..BACKING + 65536], &bus.0);
}

#[test]
fn b1_direct_miss_footer_qualifies_based_cs_and_names_patch() {
    // A based CS puts the source and target on different linear pages even
    // though their EIPs share a page. The runtime must not make a direct link.
    let code = [0xe9, 0xfb, 0x00, 0, 0]; // 1000 -> 1100
    let block = compile::block(&code, 0x1000, 0xff0, u32::MAX, 16).unwrap();
    let footer = *block.words.last().unwrap();
    assert_eq!(footer & !4095, 0x1000);
    assert_eq!(0x1100u32.wrapping_add(0xff0) & !4095, 0x2000);
    assert_eq!(
        (block.words.len() as u32 - 1) * 4 - (footer & 4095),
        block.links[0].start
    );
    // An indirect exit has no patch address, but keeps the source page tag.
    let indirect = compile::block(&[0xff, 0xe0], 0x1000, 0xff0, u32::MAX, 16).unwrap();
    assert_eq!(*indirect.words.last().unwrap(), 0x1000);
}

#[test]
fn b1_tick_and_service_keep_precise_instruction_boundaries() {
    let code = [0x40, 0x01, 0x0b, 0x42]; // INC; ADD [EBX],ECX; INC
    let block = compile::block(&code, 0x1000, 0, u32::MAX, 16).unwrap();
    let regs = [0x7fffffff, 1, 7, 0x4080, 0x4800, 0, 0, 0];
    for ticks in [0, 2] {
        let (mut core, mut memory) =
            native_fixture(&block, regs, 0x203, &[0; 65536], [0; 6], ticks);
        assert_eq!(
            core.run(&mut memory, 1000).unwrap().cause,
            Cause::Breakpoint
        );
        assert_eq!(&core.register_banks()[1][8..16], &regs);
        word(&mut core, &mut memory, r(0x7b, 6, 1, 3, 0, 0), 0, 0);
        assert_eq!(core.x[3], compile::TICK);
        word(&mut core, &mut memory, r(0x7b, 6, 1, 3, 1, 0), 0, 0);
        assert_eq!(core.x[3], 0x2000 + compile::ENTRY_OFFSET);
    }
    let (mut core, mut memory) = native_fixture(&block, regs, 0x203, &[0; 65536], [0; 6], 3);
    // Read-only data proof forces the RMW load to request service before either
    // its flags or store commit. The side table identifies instruction 1.
    word(
        &mut core,
        &mut memory,
        r(0x2b, 1, 0, 0, 1, 2),
        0x4000,
        0x14001,
    );
    words(&mut memory, 0x9000, &[i(0x7b, 5, 0, 0, compile::SERVICE)]);
    word(&mut core, &mut memory, r(0x2b, 7, 0, 0, 1, 0), 0x9000, 0);
    core.pc = 0x1000;
    assert_eq!(
        core.run(&mut memory, 1000).unwrap().cause,
        Cause::Breakpoint
    );
    let bank = core.register_banks()[1];
    assert_eq!(bank[8], 0x80000000);
    assert_eq!(bank[10], 7);
    assert_eq!(memory.read(0x14080, 32), 0);
    word(&mut core, &mut memory, r(0x2b, 7, 1, 3, 0, 0), 0, 0);
    let site = block.site(core.x[3] - 0x2000);
    assert_eq!((site.eip, site.index), (0x1001, 1));
    word(&mut core, &mut memory, i(0x0b, 5, 3, 1, 0), 0x203, 0);
    assert_eq!(core.x[3] & 0x8d5, 0x895);
}

#[test]
fn b1_rv32_integer_forms_preserve_aliases_and_status() {
    let mut seed = 0x12345678;
    for x in [0, 1, 2, u32::MAX, 0x80000000, 0x7fffffff, 0xfedcba98] {
        let mut regs = core::array::from_fn(|_| random(&mut seed));
        regs[0] = x;
        regs[1] = x;
        regs[3] = 0x4000;
        regs[4] = 0x4800;
        regs[5] = 0x4900;
        for flags in [2, 0x8d7] {
            for bytes in [
                &[0x6b, 0xc0, 0xff][..],
                &[0x69, 0xd0, 0x78, 0x56, 0x34, 0x12],
                &[0x0f, 0xaf, 0xc0],
                &[0x0f, 0xaf, 0x03],
                &[0x6b, 0x1b, 0x7f],
                &[0x0f, 0x44, 0x03],
                &[0x66, 0x0f, 0x45, 0xc2],
                &[0x99],
                &[0x66, 0x99],
                &[0xc9],
                &[0x66, 0x54],
                &[0x66, 0x5c],
                &[0x86, 0xc4],
                &[0x86, 0x23],
                &[0x87, 0x1b],
                &[0x91],
                &[0xf5],
                &[0xf8],
                &[0xf9],
                &[0xe0, 0x22],
                &[0xe1, 0x22],
                &[0xe2, 0x22],
                &[0xe3, 0x22],
            ] {
                differential_memory(
                    bytes,
                    regs,
                    flags,
                    1,
                    &[(0x4000, x), (0x4800, x), (0x4900, x)],
                    [0; 6],
                );
            }
        }
    }
}

#[test]
fn b1_scalar_strings_use_live_direction_and_source_segment() {
    let regs = [0x87654321, 3, 0, 0, 0x4800, 0, 0x4000, 0x5000];
    let bases = [0x1000, 0, 0, 0x2000, 0x3000, 0];
    for bytes in [
        &[0xa4][..],
        &[0x64, 0x66, 0xa5],
        &[0xfd, 0xa5],
        &[0xfc, 0xa5],
        &[0xaa],
        &[0x66, 0xab],
        &[0xfd, 0xab],
        &[0x64, 0xac],
        &[0xad],
        &[0xa6],
        &[0x64, 0xa6],
        &[0xae],
        &[0xaf],
    ] {
        for flags in [2, 0xcd7] {
            differential_memory(
                bytes,
                regs,
                flags,
                4,
                &[(0x6000, 0x8011fefd), (0x7000, 0x12345678)],
                bases,
            );
        }
    }
    // Zero count must also skip the firmware service, even with DF set.
    let mut empty = regs;
    empty[1] = 0;
    empty[6] = !0;
    empty[7] = !0;
    for bytes in [&[0xf3, 0xa5][..], &[0x64, 0xf3, 0xa4], &[0x66, 0xf3, 0xab]] {
        differential_memory(bytes, empty, 0xcd7, 1, &[], bases);
    }
}

#[test]
fn b1_repeat_compare_stops_before_the_next_element() {
    let bases = [0x1000, 0, 0, 0, 0x2000, 0];
    let data = [
        (0x6000, 0xf0225521),
        (0x7000, 0x01225521),
        (0x7004, 0xa511a511),
    ];
    for prefix in [0xf2, 0xf3] {
        for (start, flags) in [(0, 0xad7), (4, 0xed7)] {
            let regs = [
                0x01225521,
                5,
                0,
                0,
                0x4800,
                0,
                0x4000 + start,
                0x6000 + start,
            ];
            for code in [
                &[0x64, prefix, 0xa6][..],
                &[prefix, 0xae],
                &[prefix, 0x66, 0xaf],
                &[prefix, 0xaf],
            ] {
                differential_memory(code, regs, flags, 1, &data, bases);
            }
        }
    }
    // Count zero skips both invalid pointers. An early match must also
    // finish a search whose initial count exceeds the chunk limit.
    let empty = [1, 0, 0, 0, 0x4800, 0, !0, !0];
    differential(&[0xf3, 0xa6], empty, 0xad7, 1);
    differential(&[0xf2, 0xaf], empty, 0xed7, 1);
    let search = [0x21, !0, 0, 0, 0x4800, 0, 0, 0x6000];
    differential_memory(&[0xf2, 0xae], search, 0x202, 1, &data, bases);
}

#[test]
fn b1_repeat_compare_returns_long_runs_with_original_state() {
    let code = [0xf3, 0xa6];
    let block = compile::block(&code, 0x1000, 0, u32::MAX, 1).unwrap();
    let mut regs = [0, 4096, 0, 0, 0x4800, 0, 0x5000, 0x8000];
    differential(&code, regs, 0xad7, 1);
    regs[1] += 1;
    let (mut core, mut memory) = native_fixture(&block, regs, 0xad7, &[0; 65536], [0; 6], 1);
    assert_eq!(
        core.run(&mut memory, 100000).unwrap().cause,
        Cause::Breakpoint
    );
    assert_eq!(core.register_banks()[1][8..16], regs);
    word(&mut core, &mut memory, r(0x7b, 6, 1, 3, 0, 0), 0, 0);
    assert_eq!(core.x[3], compile::RETRY);
    word(&mut core, &mut memory, i(0x0b, 5, 3, 1, 0), 0x202, 0);
    assert_eq!(core.x[3], 0xad7);
}

#[test]
fn b1_system_boundaries_require_complete_valid_operands() {
    for bytes in [
        &[0x0f, 1, 0xf8][..],
        &[0x0f, 1, 0x3c],
        &[0x0f, 1, 0x3d, 0, 0, 0],
        &[0xf0, 0x0f, 1, 0x38],
        &[0xf0, 0x0f, 0x31],
        &[0xf0, 0xee],
        &[0xef],
        &[0x0f, 1, 0x10],
    ] {
        assert!(compile::block(bytes, 0x1000, 0, u32::MAX, 16).is_none());
    }
    for bytes in [
        &[0x0f, 1, 0x38][..],
        &[0x0f, 1, 0x7c, 0x8d, 4],
        &[0xee],
        &[0x0f, 0x31],
    ] {
        let block = compile::block(bytes, 0x1000, 0, u32::MAX, 16).unwrap();
        assert_eq!(block.source_bytes, bytes.len());
        assert_eq!(block.instructions, 1);
    }
}

#[test]
fn b1_bounded_cs_checks_fetch_and_branches_before_commit() {
    assert!(compile::block(&[0xeb, 1], 0x1000, 0, 0x1002, 2).is_none());
    assert!(compile::block(&[0xeb, 1], 0x1000, 0, 0x1003, 2).is_some());
    assert!(compile::block(&[0x0f, 0x31], 0x1000, 0, 0x1000, 2).is_none());
    for target in [0x1fffu32, 0x2000] {
        for (bytes, delta) in [
            (&[0xff, 0xd0][..], -4),
            (&[0xff, 0xe0][..], 0),
            (&[0xc3][..], 4),
        ] {
            let mut ram = vec![0; 65536];
            ram[0x4800..0x4804].copy_from_slice(&target.to_le_bytes());
            let block = compile::block(bytes, 0x1000, 0, 0x1fff, 2).unwrap();
            let regs = [target, 0, 0, 0, 0x4800, 0, 0, 0];
            let (mut core, mut memory) = native_fixture(&block, regs, 0x202, &ram, [0; 6], 1);
            assert_eq!(core.run(&mut memory, 100).unwrap().cause, Cause::Breakpoint);
            let bank = core.register_banks()[1];
            word(&mut core, &mut memory, r(0x7b, 6, 1, 3, 0, 0), 0, 0);
            if target <= 0x1fff {
                assert_eq!((core.x[3], bank[16]), (compile::MISS, target));
                assert_eq!(bank[12], 0x4800u32.wrapping_add_signed(delta));
            } else {
                assert_eq!((core.x[3], bank[12]), (compile::RETRY, 0x4800));
                assert_eq!(&memory.ram[BACKING..BACKING + 65536], &ram);
            }
        }
    }
}

#[test]
fn b1_control_flags_and_unavailable_interrupt_window() {
    let regs = [0x200, 0, 0, 0, 0x4800, 0, 0, 0];
    differential(
        &[0xfd, 0x9c, 0xfa, 0xfc, 0x9d, 0x9c, 0x58],
        regs,
        0x103ad7,
        16,
    );
    differential(&[0x66, 0x9c, 0x66, 0x58], regs, 0x246, 16);
    differential(&[0xfa, 0x9c, 0x58], regs, 0x202, 16);
    for (bytes, mask, ticks) in [
        (&[0x40, 0xfa, 0x41][..], 0x257dd5, 3),
        (&[0x40, 0xfb][..], 0x257fd5, 2),
        (&[0x40, 0xfb][..], 0, 3),
        (&[0x40, 0x9d, 0x41][..], 0x257fd5, 3),
    ] {
        let block = compile::block(bytes, 0x1000, 0, u32::MAX, 3).unwrap();
        let mut ram = vec![0; 65536];
        ram[0x4801] = 1; // TF cannot be installed by a native POPFD.
        let (mut core, mut memory) = native_fixture(&block, regs, 0x202, &ram, [0; 6], ticks);
        word(&mut core, &mut memory, i(0x7b, 7, 19, 1, 0), mask, 0);
        core.pc = 0x1000;
        assert_eq!(core.run(&mut memory, 100).unwrap().cause, Cause::Breakpoint);
        let bank = core.register_banks()[1];
        assert_eq!(
            (bank[8], bank[9], bank[12], bank[18]),
            (0x201, 0, 0x4800, 0x202)
        );
        word(&mut core, &mut memory, r(0x7b, 6, 1, 3, 0, 0), 0, 0);
        assert_eq!(core.x[3], compile::RETRY);
        word(&mut core, &mut memory, r(0x7b, 6, 1, 3, 1, 0), 0, 0);
        let site = block.site(core.x[3] - 4 - 0x2000);
        assert_eq!((site.eip, site.index), (0x1001, 1));
    }
}

#[test]
fn b1_mul_and_div_preserve_aliases_and_refund_unsafe_dividends() {
    for eax in [0, 1, 0x80000000, 0x7fffffff, 0xffffffff] {
        for edx in [0, 1, u32::MAX] {
            let regs = [eax, 3, edx, 0x4080, 0, 0, 0, 0];
            for op in [0xe0, 0xe2, 0xe8, 0xea, 0x23, 0x2b] {
                differential_memory(
                    &[0xf7, op],
                    regs,
                    0xad7,
                    16,
                    &[(0x4080, 0x80000001)],
                    [0; 6],
                );
            }
            for (op, divisor, signed) in [
                (0xf0, eax, false),
                (0xf1, 3, false),
                (0xfa, edx, true),
                (0xf9, 3, true),
            ] {
                let code = [0xf7, op];
                let narrow = if signed {
                    edx == ((eax as i32) >> 31) as u32
                        && !(eax == 0x80000000 && divisor == u32::MAX)
                } else {
                    edx == 0
                };
                if narrow && divisor != 0 {
                    differential(&code, regs, 0xad7, 16);
                } else {
                    let block = compile::block(&code, 0x1000, 0, u32::MAX, 1).unwrap();
                    let (mut c, mut m) =
                        native_fixture(&block, regs, 0xad7, &[0; 65536], [0; 6], 1);
                    assert_eq!(c.run(&mut m, 100).unwrap().cause, Cause::Breakpoint);
                    assert_eq!(&c.register_banks()[1][8..16], &regs);
                    word(&mut c, &mut m, r(0x7b, 6, 1, 3, 0, 0), 0, 0);
                    assert_eq!(c.x[3], compile::RETRY);
                }
            }
        }
    }
}

#[test]
fn b1_split_branch_fetches_live_displacement_even_when_untaken() {
    for (origin, bytes, displacement, next) in [
        (0x1fff, &[0x75][..], 0xf0u32, 0x2001u32),
        (0x1ffe, &[0x0f, 0x85][..], 0xfffffff0, 0x2004),
    ] {
        let b = compile::block(bytes, origin, 0, u32::MAX, 1).unwrap();
        assert_eq!(b.source_bytes, bytes.len());
        for zf in [0, 64] {
            for allowed in [false, true] {
                let (mut c, mut m) = native_fixture(&b, [0; 8], 0x202 | zf, &[0; 65536], [0; 6], 1);
                word(&mut c, &mut m, r(0x2b, 6, 4, 1, 1, 2), 0, u32::MAX);
                if allowed {
                    word(&mut c, &mut m, r(0x2b, 1, 1, 0, 1, 2), 0x2000, 0x12004);
                }
                words(&mut m, 0x12000, &[displacement]);
                words(&mut m, 0x9000, &[i(0x7b, 5, 0, 0, compile::SERVICE)]);
                word(&mut c, &mut m, r(0x2b, 7, 0, 0, 1, 0), 0x9000, 0);
                c.pc = 0x1000;
                assert_eq!(c.run(&mut m, 100).unwrap().cause, Cause::Breakpoint);
                word(&mut c, &mut m, r(0x7b, 6, 1, 3, 0, 0), 0, 0);
                if allowed {
                    assert_eq!(c.x[3], compile::MISS);
                    assert_eq!(
                        c.register_banks()[1][16],
                        if zf == 0 { next - 16 } else { next }
                    );
                } else {
                    assert_eq!(c.x[3], compile::SERVICE);
                    word(&mut c, &mut m, r(0x2b, 7, 1, 3, 0, 0), 0, 0);
                    assert_eq!(b.site(c.x[3] - 0x2000).eip, origin);
                }
            }
        }
    }
}

#[test]
fn b1_pop_rm_uses_the_incremented_stack_only_for_the_destination() {
    let regs = [0, 8, 0, 0, 0x5000, 0x6200, 0, 0];
    let data = [(0x5000, 0x1234_abcd), (0x5004, 0xfeed_cafe)];
    for bytes in [
        &[0x8f, 0x04, 0x24][..],         // [esp]
        &[0x66, 0x8f, 0x44, 0x4c, 0xfc], // word [esp+ecx*2-4]
        &[0x64, 0x8f, 0x05, 0, 0, 0, 0], // fs:[0]
        &[0x67, 0x8f, 0x46, 0],          // [bp]
        &[0x8f, 0xc4],                   // esp
        &[0x66, 0x8f, 0xc4],             // sp
    ] {
        differential_memory(bytes, regs, 0x8d7, 1, &data, [0, 0, 0, 0, 0x6000, 0]);
    }
    for invalid in [&[0x8f, 0x08][..], &[0xf0, 0x8f, 0x04, 0x24], &[0x8f, 4]] {
        assert!(compile::block(invalid, 0x1000, 0, u32::MAX, 1).is_none());
    }
}

#[test]
fn b1_bit_strings_use_signed_indices_before_segment_translation() {
    let data = [(0x5004, 0x8000_0001), (0x5008, 0x817e_7e81), (0, 1)];
    for op in [0xa3, 0xab, 0xb3, 0xbb] {
        for bit in [-33i32, -17, -1, 0, 16, 32] {
            let mut regs = [0, bit as u32, 0, 0x4008, 0x4800, 0, 0, 0];
            let bases = [0, 0, 0, 0, 0x1000, 0];
            differential_memory(&[0x64, 0x0f, op, 0x0b], regs, 0x8d7, 1, &data, bases);
            regs[1] ^= 0xa5a5_0000;
            differential_memory(&[0x64, 0x66, 0x0f, op, 0x0b], regs, 0x202, 1, &data, bases);
        }
        let regs = [0, 32, 0, 0xfffc, 0x4800, 0, 0, 0];
        differential_memory(&[0x67, 0x0f, op, 0x0f], regs, 0x8d7, 1, &data, [0; 6]);
    }
}

#[test]
fn b1_exchange_aliases_and_bit_flags_match_interpreter() {
    let mut seed = 0x18678abc;
    for register in 0..8 {
        let mut regs = core::array::from_fn(|_| random(&mut seed));
        for other in [0, register, register ^ 4] {
            let pair = 0xc0 | (register << 3) | other;
            for op in [0xb0, 0xb1, 0xc0, 0xc1, 0xa3, 0xab, 0xb3, 0xbb] {
                differential(&[0x0f, op, pair], regs, 0x8d7, 1);
                if op & 1 != 0 {
                    differential(&[0x66, 0x0f, op, pair], regs, 0x202, 1);
                }
            }
            differential(&[0x86, pair], regs, 0x8d7, 1);
        }
        regs[6] = 0x3200;
        for initial in [regs[0], !regs[0]] {
            let data = [(0x3200, initial), (0x3204, regs[2])];
            for code in [
                &[0xf0, 0x0f, 0xc1, register << 3 | 6][..],
                &[0xf0, 0x0f, 0xb0, register << 3 | 6],
                &[0x66, 0x0f, 0xb1, register << 3 | 6],
                &[0x0f, 0xb1, register << 3 | 6],
                &[0x0f, 0xc7, 0x0e],
                &[0xf0, 0x0f, 0xba, 0x2e, 63],
                &[0x66, 0x0f, 0xba, 0x36, 32],
            ] {
                differential_memory(code, regs, 0x8d7, 1, &data, [0; 6]);
            }
        }
    }
}

#[test]
fn b1_wrapped_offsets_and_cross_page_compare_exchange() {
    let regs = [1, 2, 3, 0xdeadfff0, 0, 0x1122fff0, 0x67890030, 0x4ffc];
    let data = [(0x3020, 7), (0x4020, 11), (0x4ffc, 1), (0x5000, 3)];
    for code in [
        &[0x67, 0x8b, 0x00][..],         // [BX+SI] via DS
        &[0x67, 0x66, 0x83, 0x02, 0xff], // [BP+SI] via SS
        &[0x67, 0x8d, 0x50, 0xcf],
        &[0xf0, 0x0f, 0xc7, 0x0f], // DS:[EDI] on two pages
    ] {
        differential_memory(code, regs, 0x897, 1, &data, [0, 0, 0x4000, 0x3000, 0, 0]);
    }
    differential_memory(&[0xf0, 0x0f, 0xc7, 0x0f], regs, 0x897, 1, &data, [0; 6]);
    for code in [&[0x67, 0xa4][..], &[0xf0, 0x0f, 0xb1, 0xc8]] {
        assert!(compile::block(code, 0x1000, 0, u32::MAX, 1).is_none());
    }
}

#[test]
fn b1_guarded_continuation_precedes_effects() {
    // MOV EAX, imm32 with three remaining bytes, including a one-byte
    // change in the last guard. A mismatch must refund the entire MOV.
    let b = compile::split_block(&[0xb8, 0x12], &[0x34, 0x56, 0x78], 0x1ffe, 0, u32::MAX).unwrap();
    assert_eq!(b.source_bytes, 2);
    for (tail, expected, leave) in [
        (0x785634, 0x78563412, compile::MISS),
        (0x795634, 7, compile::RETRY),
    ] {
        let (mut c, mut m) = native_fixture(&b, [7; 8], 0x202, &[0; 65536], [0; 6], 1);
        word(&mut c, &mut m, r(0x2b, 6, 4, 1, 1, 2), 0, u32::MAX);
        word(&mut c, &mut m, r(0x2b, 1, 1, 0, 1, 2), 0x2000, 0x12004);
        words(&mut m, 0x12000, &[tail]);
        c.pc = 0x1000;
        assert_eq!(c.run(&mut m, 100).unwrap().cause, Cause::Breakpoint);
        assert_eq!(c.register_banks()[1][8], expected);
        word(&mut c, &mut m, r(0x7b, 6, 1, 3, 0, 0), 0, 0);
        assert_eq!(c.x[3], leave);
    }
}

#[test]
fn b1_scaled_operands_keep_guest_aliases_flags_and_fault_boundaries() {
    let regs = [0x7fff_fffe, 3, 0, 0x4000, 0x4800, 0x4000, 0, 0];
    for op in [0x03, 0x0b, 0x13, 0x1b, 0x23, 0x2b, 0x33, 0x3b, 0x8b] {
        for code in [
            vec![op, 0x44, 0x8b, 8],       // EAX,[EBX + ECX*4 + 8]
            vec![0x66, op, 0x4c, 0x8b, 8], // CX also indexes the operand
            vec![op - 1, 0x64, 0x8d, 8],   // AH,[EBP + ECX*4 + 8]
        ] {
            for flags in [0x202, 0xad7] {
                differential_memory(&code, regs, flags, 1, &[(0x4014, 0x00ff_0097)], [0; 6]);
            }
        }
    }
    for op in [0xb6, 0xbe, 0xb7, 0xbf] {
        for reg in 0..8 {
            differential(&[0x0f, op, 0xc0 | reg], regs, 0x8d7, 1);
            differential(&[0x66, 0x0f, op, 0xc0 | reg], regs, 0x8d7, 1);
        }
    }
}

#[test]
fn b1_linked_condition_reserves_only_the_selected_block() {
    // INC EAX / JNZ to a two-instruction block. The other path is a miss.
    let mut block = compile::block(&[0x40, 0x75, 0x10], 0x1000, 0, u32::MAX, 32).unwrap();
    let target = compile::block(&[0x41, 0x42], 0x1013, 0, u32::MAX, 32).unwrap();
    let link = block.links.iter().find(|link| link.eip == 0x1013).unwrap();
    let at = (link.start / 4) as usize;
    let cc = (block.words[at] >> 15) & 31;
    let tick = 0x2400 + compile::ENTRY_OFFSET;
    block.words[at] =
        compile::link(i64::from(tick) - i64::from(0x2000 + link.start), 2, cc).unwrap();
    for (eax, budget, ran, expired) in [(0, 4, 1, false), (0, 3, 0, true), (u32::MAX, 3, 0, false)]
    {
        let mut regs = [0; 8];
        regs[0] = eax;
        let (mut c, mut m) = native_fixture(&block, regs, 2, &[], [0; 6], budget);
        words(&mut m, 0x2400, &target.words);
        assert_eq!(c.run(&mut m, 100).unwrap().cause, Cause::Breakpoint);
        let bank = c.register_banks()[1];
        assert_eq!(
            [bank[8], bank[9], bank[10]],
            [eax.wrapping_add(1), ran, ran]
        );
        word(&mut c, &mut m, i(0x6b, 6, 3, 0, 0), 0, 0);
        assert_eq!(c.x[3], budget - 2 - 2 * ran);
        if expired {
            word(&mut c, &mut m, r(0x7b, 6, 1, 3, 1, 0), 0, 0);
            assert_eq!(c.x[3], tick);
        } else {
            assert_eq!(bank[16], if ran == 0 { 0x1003 } else { 0x1015 });
        }
    }
}

#[test]
fn b1_compare_branches_match_interpreter_flags_and_targets() {
    for cc in 2..=5 {
        for value in [0x7fff, 0x8000, 0x8001] {
            let regs = [0x0000_8001, value, value, 0x80, 0x4800, 0, 0, 0];
            for cmp in [
                &[0x66, 0x81, 0xfa, 0x00, 0x80][..], // DX, resident literal
                &[0x39, 0xc1],                       // ECX, EAX
                &[0x38, 0xdc],                       // AH, BL
                &[0x80, 0xf9, 0x7e],                 // CL, scratch literal
                &[0x38, 0xe1],                       // CL, AH needs the full form
            ] {
                let mut bytes = cmp.to_vec();
                bytes.extend([0x70 + cc, 0x10]);
                differential(&bytes, regs, 0xad7, 2);
            }
        }
    }
}

#[test]
fn b1_compare_links_reach_near_and_distant_blocks_with_the_same_budget() {
    let code = [0x66, 0x81, 0xfa, 0, 0x80, 0x72, 0x10];
    let callee = compile::block(&[0x89, 0xd0, 0x89, 0xc1], 0x1017, 0, u32::MAX, 32).unwrap();
    for dest in [0x2400, 0xb000] {
        let mut block = compile::block(&code, 0x1000, 0, u32::MAX, 32).unwrap();
        let link = block.links.iter().find(|l| l.eip == 0x1017).unwrap();
        let at = link.start as usize / 4;
        let tick = dest + compile::ENTRY_OFFSET;
        let offset = i64::from(tick) - i64::from(0x2000 + link.start);
        assert!(compile::patch_link(&mut block.words, at, offset, 2));
        for (dx, budget) in [(0x8000, 4), (0x7fff, 3), (0x7fff, 4)] {
            let mut regs = [0; 8];
            regs[2] = dx;
            let (mut c, mut m) = native_fixture(&block, regs, 2, &[], [0; 6], budget);
            words(&mut m, dest, &callee.words);
            assert_eq!(c.run(&mut m, 100).unwrap().cause, Cause::Breakpoint);
            let bank = c.register_banks()[1];
            let ran = dx < 0x8000 && budget == 4;
            assert_eq!(bank[8..10], [if ran { dx } else { 0 }; 2]);
            word(&mut c, &mut m, i(0x6b, 6, 3, 0, 0), 0, 0);
            assert_eq!(c.x[3], budget - 2 - 2 * u32::from(ran));
            if budget == 3 {
                word(&mut c, &mut m, r(0x7b, 6, 1, 3, 1, 0), 0, 0);
                assert_eq!(c.x[3], tick);
            } else {
                assert_eq!(bank[16], if ran { 0x101b } else { 0x1007 });
            }
        }
    }
}

#[test]
fn b1_compare_back_edge_leaves_at_the_next_tick_with_fresh_flags() {
    // INC DX, CMP DX,8000h, JB back. Two iterations fit, the third cannot start.
    let bytes = [0x66, 0x42, 0x66, 0x81, 0xfa, 0, 0x80, 0x72, 0xf7];
    let block = compile::block(&bytes, 0x1000, 0, u32::MAX, 32).unwrap();
    let mut regs = [0; 8];
    regs[2] = 0x7ffd;
    let (mut c, mut m) = native_fixture(&block, regs, 2, &[], [0; 6], 8);
    assert_eq!(c.run(&mut m, 100).unwrap().cause, Cause::Breakpoint);
    assert_eq!(c.register_banks()[1][10], 0x7fff);
    word(&mut c, &mut m, i(0x6b, 6, 3, 0, 0), 0, 0);
    assert_eq!(c.x[3], 2);
    word(&mut c, &mut m, r(0x7b, 6, 1, 3, 1, 0), 0, 0);
    assert_eq!(c.x[3], 0x2000 + compile::ENTRY_OFFSET);
    word(&mut c, &mut m, i(0x0b, 5, 3, 1, 0), 2, 0);
    assert_eq!(c.x[3], 0x887);
}

#[test]
fn b1_narrow_and_mask_literals_survive_aliases_and_preserve_carry() {
    for code in [
        &[0x66, 0x41][..],                           // inc cx
        &[0x66, 0x81, 0xf9, 0x00, 0x80],             // cmp cx, 8000h
        &[0x81, 0xe1, 0xff, 0x7f, 0x00, 0x00],       // and ecx, 7fffh
        &[0x25, 0xff, 0xff, 0xff, 0x00],             // and eax, 00ffffffh
        &[0x0f, 0xb6, 0xc4, 0x0f, 0xb7, 0xc9],       // movzx eax, ah / movzx ecx, cx
        &[0x66, 0x0f, 0xb6, 0xc4],                   // movzx ax, ah
        &[0x8d, 0x8c, 0x49, 0x44, 0x33, 0x22, 0x11], // lea ecx, [ecx+ecx*2+disp32]
    ] {
        for x in [0, 0xdead_7fff, 0x1234_8000, u32::MAX] {
            differential(code, [x; 8], 0xad7, 16);
        }
    }
}

#[test]
fn b1_register_frames_and_segment_slots_obey_operand_width() {
    let mut regs = [0xabc0_0234, 0x8899_aabb, 3, 0x48d0, 0x4010, 5, 6, 7];
    for bytes in [
        &[0x60][..],
        &[0x61],
        &[0x66, 0x60],
        &[0x66, 0x61],
        &[0x60, 0x31, 0xc0, 0x61],
        &[0x66, 0x60, 0x31, 0xc9, 0x66, 0x61],
        &[0x0f, 0xa0],
        &[0x66, 0x1e],
        &[0x0e],
        &[0x8c, 0xc8],
        &[0x66, 0x8c, 0xe1],
        &[0x8c, 0x2b],
    ] {
        for esp in [0x4010, 0x3ff0, 0x4802] {
            regs[4] = esp;
            let frame = core::array::from_fn::<_, 10, _>(|n| {
                (esp as usize - 4 + n * 4, 0xabcd_0100 + n as u32)
            });
            differential_memory(bytes, regs, 0xad7, 16, &frame, [0; 6]);
        }
    }
}

#[test]
fn b1_late_stack_service_does_not_expose_a_partial_register_frame() {
    for (op, esp, missing) in [(0x60, 0x4018, 0x3000), (0x61, 0x3fe8, 0x4000)] {
        let block = compile::block(&[op], 0x1000, 0, u32::MAX, 1).unwrap();
        let regs = [1, 2, 3, 4, esp, 6, 7, 8];
        let ram = vec![0xa5; 65536];
        let (mut c, mut m) = native_fixture(&block, regs, 0xad7, &ram, [0; 6], 1);
        word(&mut c, &mut m, i(0x2b, 2, 0, 1, 0), missing, 0);
        words(&mut m, 0x9000, &[i(0x7b, 5, 0, 0, compile::SERVICE)]);
        word(&mut c, &mut m, r(0x2b, 7, 0, 0, 1, 0), 0x9000, 0);
        c.pc = 0x1000;
        assert_eq!(c.run(&mut m, 1000).unwrap().cause, Cause::Breakpoint);
        assert_eq!(&c.register_banks()[1][8..16], &regs);
        assert_eq!(&m.ram[BACKING..], &ram);
        word(&mut c, &mut m, r(0x2b, 7, 1, 3, 0, 0), 0, 0);
        assert_eq!(block.site(c.x[3] - 0x2000).eip, 0x1000);
        word(&mut c, &mut m, r(0x2b, 7, 1, 3, 1, 0), 0, 0);
        assert_eq!(c.x[3], if op == 0x60 { 0x3ffc } else { 0x4000 });
    }
}

#[test]
fn b1_memory_shifts_use_masked_cl_with_overlapping_address_inputs() {
    for count in [1, 7, 8, 16, 31, 33, 63] {
        let mut regs = [0; 8];
        regs[1] = count;
        regs[3] = 0x4800 - count;
        for sib in [4, 12] {
            differential_memory(
                &[0xd3, sib, 0x0b],
                regs,
                0xad7,
                1,
                &[(0x4800, 0x807f_8183)],
                [0; 6],
            );
        }
        for op in [0x23, 0x2b, 0x3b] {
            let sib = (op & 0x38) | 4;
            for bytes in [
                &[0xd2, sib, 0x0b][..],
                &[0x66, 0xd3, sib, 0x0b],
                &[0xd3, sib, 0x0b],
            ] {
                differential_memory(bytes, regs, 0xad7, 1, &[(0x4800, 0x807f_8183)], [0; 6]);
            }
        }
    }
}
