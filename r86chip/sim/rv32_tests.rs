use super::{
    memory::Memory,
    rv32::{self, Cause, Core},
};

fn put(m: &mut Memory, addr: u32, words: &[u32]) {
    m.write(
        addr,
        &words
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect::<Vec<_>>(),
    )
    .unwrap();
}
fn r(d: u32, a: u32, b: u32, f: u32, k: u32) -> u32 {
    0x33 | d << 7 | f << 12 | a << 15 | b << 20 | k << 25
}
fn i(op: u32, d: u32, a: u32, f: u32, imm: i32) -> u32 {
    op | d << 7 | f << 12 | a << 15 | (imm as u32 & 4095) << 20
}
fn branch(a: u32, b: u32, f: u32, offset: i32) -> u32 {
    let v = offset as u32;
    0x63 | ((v >> 11) & 1) << 7
        | ((v >> 1) & 15) << 8
        | f << 12
        | a << 15
        | b << 20
        | ((v >> 5) & 63) << 25
        | ((v >> 12) & 1) << 31
}
fn store(a: u32, b: u32, f: u32, offset: i32) -> u32 {
    let v = offset as u32;
    0x23 | (v & 31) << 7 | f << 12 | a << 15 | b << 20 | ((v >> 5) & 127) << 25
}
fn one(word: u32, a: u32, b: u32) -> Core {
    let mut m = Memory::new(4096);
    put(&mut m, 0x100, &[word]);
    let mut c = Core::new(0x100);
    c.x[17] = a;
    c.x[31] = b;
    assert_eq!(c.step(&mut m).unwrap(), None, "{word:08x}");
    c
}

#[test]
fn bit_operations_use_old_sources_and_rv32_indices() {
    let a = 0x8000_8180;
    for (imm, f, expected) in [
        (0x600, 1, 0),
        (0x601, 1, 7),
        (0x602, 1, 4),
        (0x604, 1, 0xffff_ff80),
        (0x605, 1, 0xffff_8180),
        (0x287, 5, 0xff00_ffff),
        (0x698, 5, 0x8081_0080),
        (0x61f, 5, 0x0001_0301),
    ] {
        assert_eq!(one(i(0x13, 17, 17, f, imm), a, 0).x[17], expected);
    }
    for imm in [0x600, 0x601] {
        assert_eq!(one(i(0x13, 17, 17, 1, imm), 0, 0).x[17], 32);
    }
    assert_eq!(one(r(17, 17, 0, 4, 4), a, 0).x[17], 0x8180);
    for (k, f, b, expected) in [
        (32, 4, 0xffff, 0x7fff_8180),
        (32, 6, 0xffff, 0xffff_8180),
        (32, 7, 0xffff, 0x8000_0000),
        (5, 4, 1, a),
        (5, 5, 1, 1),
        (5, 6, 1, 1),
        (5, 7, 1, a),
        (0x30, 1, 33, 0x0001_0301),
        (0x30, 5, 33, 0x4000_40c0),
    ] {
        assert_eq!(one(r(31, 17, 31, f, k), a, b).x[31], expected);
    }
    for (k, f, index, expected) in [
        (0x14, 1, 0, a | 1),
        (0x24, 1, 31, 0x8180),
        (0x34, 1, 15, 0x8000_0180),
        (0x24, 5, 7, 1),
    ] {
        assert_eq!(one(r(17, 17, 31, f, k), a, index + 32).x[17], expected);
        assert_eq!(
            one(i(0x13, 17, 17, f, (k * 32 + index) as i32), a, 0).x[17],
            expected
        );
    }
    for bad in [
        r(1, 0, 2, 4, 4),
        i(0x13, 1, 0, 1, 0x603),
        i(0x13, 1, 0, 5, 0x6b8),
    ] {
        let mut m = Memory::new(4096);
        put(&mut m, 0x100, &[bad]);
        let mut cpu = Core::new(0x100);
        assert_eq!(
            cpu.step(&mut m).unwrap().unwrap().cause,
            Cause::IllegalInstruction
        );
    }
}

#[test]
fn bank_memory_uses_active_base_and_parked_words() {
    let mut m = Memory::new(8192);
    let mut c = Core::new(0x100);
    c.x[9] = 0x1000;
    c.x[10] = 0x1234;
    put(&mut m, 0xfff, &[0x9876_5432]);
    put(
        &mut m,
        0x100,
        &[
            i(0x03, 9, 9, 6, -1),
            store(9, 9, 6, 5),
            i(0x03, 10, 9, 6, 5),
            i(0x03, 0, 9, 6, 5),
            store(9, 0, 6, -1),
            i(0x7b, 11, 10, 6, 0),
            0x0010_0073,
        ],
    );
    assert_eq!(c.run(&mut m, 20).unwrap().cause, Cause::Breakpoint);
    assert_eq!(&c.x[9..12], &[0x1000, 0x1234, 0x9876_5432]);
    assert_eq!(&c.register_banks()[1][9..11], &[0x9876_5432; 2]);
    assert_eq!(c.register_banks()[1][0], 0);
    assert_eq!(m.read(0xfff, 32), 0);
    assert_eq!(m.read(0x1005, 32), 0x9876_5432);
}

#[test]
fn bank_memory_faults_before_changing_registers_or_partial_words() {
    for (word, cause) in [
        (i(0x03, 2, 1, 6, 0), Cause::LoadAccess),
        (i(0x03, 0, 1, 6, 0), Cause::LoadAccess),
        (store(1, 2, 6, 0), Cause::StoreAccess),
    ] {
        let mut m = Memory::new(4096);
        m.write(4094, &[0xfe, 0xca]).unwrap();
        put(&mut m, 0x100, &[i(0x7b, 2, 3, 7, 0), word]);
        let mut c = Core::new(0x100);
        c.x[1] = 4094;
        c.x[3] = 0x1234_5678;
        let t = c.run(&mut m, 4).unwrap();
        assert_eq!((t.cause, t.value), (cause, 4094));
        assert_eq!(c.register_banks()[1][2], 0x1234_5678);
        assert_eq!(m.read(4094, 16), 0xcafe);
        let mut single = Core::one_bank(0x104);
        assert_eq!(
            single.run(&mut m, 2).unwrap().cause,
            Cause::IllegalInstruction
        );
        let mut guest = Core::new(0x100);
        guest.x[1] = 0x104;
        put(&mut m, 0x100, &[i(0x7b, 0, 1, 4, 0)]);
        assert_eq!(
            guest.run(&mut m, 3).unwrap().cause,
            Cause::IllegalInstruction
        );
    }
}

#[test]
fn one_bank_rejects_translator_state_before_service_or_alignment_checks() {
    let mut m = Memory::new(4096);
    for word in [
        i(0x7b, 0, 1, 4, 0),
        i(0x7b, 2, 1, 6, 0),
        i(0x7b, 2, 2, 6, 32),
        i(0x7b, 2, 1, 7, 0),
        i(0x77, 1, 1, 7, 2),
        i(0x6b, 0, 1, 0, 0),
        i(0x6b, 0, 1, 0, 1),
        i(0x6b, 0, 1, 1, 2),
        i(0x6b, 0, 0, 3, 0),
        i(0x6b, 2, 0, 6, 0),
    ] {
        put(&mut m, 0x100, &[word]);
        let mut c = Core::one_bank(0x100);
        c.x[1] = 7;
        c.x[2] = 0x224;
        let old = c.register_banks();
        let trap = c.step(&mut m).unwrap().unwrap();
        assert_eq!((trap.cause, trap.value), (Cause::IllegalInstruction, word));
        assert_eq!((c.pc, c.retired_steps, c.register_banks()), (0x100, 0, old));
    }
    put(&mut m, 0x100, &[i(0x7b, 1, 0, 1, 0), 0x00100073]);
    let mut c = Core::one_bank(0x100);
    assert_eq!(c.run(&mut m, 3).unwrap().cause, Cause::Breakpoint);
    assert_eq!(c.x[1], u32::MAX);
}

#[test]
fn b1_contexts_preserve_runtime_and_use_ordinary_rv_semantics() {
    let mut memory = Memory::new(4096);
    let mut core = Core::new(0x100);
    put(
        &mut memory,
        0x100,
        &[
            i(0x13, 1, 0, 0, 0x200),
            i(0x13, 2, 0, 0, 123),
            i(0x7b, 1, 2, 7, 0),  // XWRITE bank1.x1, x2
            i(0x7b, 0, 2, 7, 0),  // bank1.x0 remains zero
            i(0x7b, 0, 1, 4, 0),  // XENTER x1
            i(0x7b, 3, 1, 6, 0),  // XREAD x3, bank1.x1
            i(0x7b, 4, 0, 6, 32), // XINFO reason
            i(0x7b, 5, 1, 6, 32), // XINFO native exit PC
            i(0x7b, 6, 2, 6, 32), // XINFO profile
            i(0x7b, 7, 0, 6, 0),  // XREAD x7, bank1.x0
            0x00100073,
        ],
    );
    put(
        &mut memory,
        0x200,
        &[
            i(0x13, 1, 1, 0, 5),
            i(0x13, 0, 1, 0, 9),
            i(0x7b, 0, 0, 5, 17),
        ],
    );
    assert_eq!(core.run(&mut memory, 100).unwrap().cause, Cause::Breakpoint);
    assert_eq!(
        &core.x[..8],
        &[0, 0x200, 123, 128, 17, 0x20c, 0x42320007, 0]
    );
    assert_eq!(core.bank_enters, 1);
}

#[test]
fn fetch_window_bounds_rebinding_and_illegal_updates() {
    let mut m = Memory::new(4096);
    let mut c = Core::new(0x100);
    c.x[1] = 0xffff_fffc;
    c.x[2] = 0x1004;
    c.x[3] = 4;
    c.x[4] = u32::MAX;
    c.x[5] = 0xffff_fffb;
    c.x[6] = 4097;
    let base = i(0x53, 0, 1, 3, 2);
    let len = i(0x53, 0, 3, 4, 0);
    let clear = i(0x53, 0, 0, 4, 0);
    let invalid = i(0x53, 0, 6, 4, 0);
    put(
        &mut m,
        0x100,
        &[
            i(0x53, 7, 1, 0, 0),
            base,
            len,
            i(0x53, 8, 1, 2, 0),
            i(0x53, 9, 4, 0, 0),
            i(0x53, 10, 4, 1, 0),
            i(0x53, 11, 5, 0, 0),
            i(0x53, 12, 0, 0, 0),
            invalid,
            i(0x53, 13, 1, 1, 0),
            clear,
            i(0x53, 14, 1, 0, 0),
            len,
            base,
            i(0x53, 15, 1, 0, 0),
            0x00100073,
        ],
    );
    let trap = c.run(&mut m, 80).unwrap();
    assert_eq!(trap.value, invalid);
    assert_eq!(trap.cause, Cause::IllegalInstruction);
    c.pc += 4;
    assert_eq!(c.run(&mut m, 80).unwrap().cause, Cause::Breakpoint);
    assert_eq!(&c.x[7..16], &[0, 0x1000, 0x1003, 0, 0, 0, 0x1000, 0, 0]);
}

#[test]
fn fetch_window_recall_checks_span_replacement_and_revocation() {
    let mut m = Memory::new(8192);
    let mut c = Core::new(0x100);
    c.x[1] = 0x2000;
    c.x[2] = 0xffff_f000;
    c.x[3] = 3;
    c.x[4] = 0x2003;
    c.x[5] = 0x3000;
    c.x[6] = 0x12000;
    c.x[7] = 0x2002;
    c.x[8] = 4097;
    let base = |r| i(0x53, 0, r, 3, 2);
    let save = i(0x53, 0, 3, 4, 32 + 3);
    let bad = i(0x53, 0, 8, 4, 32);
    let recall = |d, r| i(0x53, d, r, 0, 32);
    put(&mut m, 0x1000, &[0x90909090]);
    put(
        &mut m,
        0x100,
        &[
            recall(9, 1),
            base(1),
            save,
            base(5),
            i(0x53, 0, 3, 4, 0),
            recall(10, 4),
            i(0x53, 11, 5, 0, 0),
            bad,
            recall(7, 7),
            i(0x53, 12, 1, 7, 32),
            base(6),
            save,
            recall(13, 1),
            recall(14, 6),
            i(0x53, 0, 0, 4, 0),
            recall(15, 6),
            0x00100073,
        ],
    );
    assert_eq!(c.run(&mut m, 80).unwrap().value, bad);
    c.pc += 4;
    assert_eq!(c.run(&mut m, 80).unwrap().cause, Cause::Breakpoint);
    assert_eq!(c.x[7], 0x1002);
    assert_eq!(&c.x[9..16], &[0, 0, 0x2000, 0x10390, 0, 0x11000, 0]);
}

#[test]
fn fetch_window_reads_fresh_bytes_and_folds_only_bounded_size_prefixes() {
    let mut m = Memory::new(4096);
    let mut c = Core::one_bank(0x100);
    c.x[1] = 0xffff_fffe;
    c.x[2] = 0x202;
    c.x[3] = 6;
    c.x[4] = 0;
    c.x[5] = 1;
    c.x[6] = 2;
    c.x[7] = 4;
    c.x[8] = 0xffff_fffd;
    let byte = i(0x53, 11, 1, 7, 0);
    let op = |d, a| i(0x53, d, a, 7, 32);
    m.write(0x200, &[0x66, 0x67, 0x90, 0x66, 0x67, 0x66, 0x90, 0x90])
        .unwrap();
    put(
        &mut m,
        0x100,
        &[
            op(10, 1),
            i(0x53, 0, 1, 3, 2),
            i(0x53, 0, 3, 4, 0),
            byte,
            op(12, 1),
            op(13, 4),
            op(14, 5),
            op(15, 6),
            op(16, 7),
            op(17, 8),
            op(18, 1),
            op(19, 1),
            i(0x53, 0, 0, 4, 0),
            byte,
            0x00100073,
        ],
    );
    for _ in 0..10 {
        assert_eq!(c.step(&mut m).unwrap(), None);
    }
    assert_eq!(
        &c.x[10..18],
        &[
            u32::MAX,
            0x66,
            0x30390,
            0x10090,
            0x30366,
            0x20266,
            u32::MAX,
            u32::MAX
        ]
    );
    m.write(0x200, &[0x66, 0x66, 0x67]).unwrap();
    assert_eq!(c.step(&mut m).unwrap(), None);
    m.write(0x200, &[0xf3, 0x66]).unwrap();
    assert_eq!(c.run(&mut m, 12).unwrap().cause, Cause::Breakpoint);
    assert_eq!(&c.x[18..20], &[0x30167, 0x100f3]);
    assert_eq!(c.x[11], u32::MAX);
}

#[test]
fn xnext_is_reserved_outside_the_experimental_one_bank_iss() {
    let mut m = Memory::new(4096);
    let word = 0xa33a_7d53;
    put(&mut m, 0x100, &[word]);
    let mut c = Core::new(0x100);
    assert_eq!(
        c.step(&mut m).unwrap().unwrap().cause,
        Cause::IllegalInstruction
    );
    // Other register combinations stay reserved even in the experiment.
    for bad in [word ^ 1 << 7, word ^ 1 << 15, word ^ 1 << 20]
        .into_iter()
        .chain((!cfg!(feature = "r86chip-iss-xnext")).then_some(word))
    {
        put(&mut m, 0x100, &[bad]);
        let mut c = Core::one_bank(0x100);
        c.x[19] = 2;
        let t = c.step(&mut m).unwrap().unwrap();
        assert_eq!(
            (t.pc, t.cause, t.value),
            (0x100, Cause::IllegalInstruction, bad)
        );
        assert_eq!((c.x[19], c.retired_steps), (2, 0));
    }
}

#[cfg(feature = "r86chip-iss-xnext")]
#[test]
fn xnext_keeps_the_start_and_decodes_current_bytes_at_bounded_slots() {
    let mut m = Memory::new(4096);
    let mut c = Core::one_bank(0x100);
    c.x[1] = 0x200;
    c.x[2] = 33;
    c.x[3] = 1;
    c.x[19] = 2;
    c.x[13] = 0x1234;
    c.x[27] = 0x5678;
    put(
        &mut m,
        0x100,
        &[
            i(0x53, 0, 0, 3, 1),
            i(0x53, 0, 2, 4, 3),
            i(0x53, 26, 20, 7, 0xa33),
            i(0x53, 26, 20, 7, 0xe33),
        ],
    );
    for _ in 0..2 {
        assert_eq!(c.step(&mut m).unwrap(), None);
    }
    for (eip, bytes, packed, slot) in [
        (0, [0x8b, 0, 0], 0x1038b, 0x1108b0),
        (0, [0x66, 0x90, 0], 0x20290, 0x110900),
        (0, [0x66, 0x67, 0xff], 0x300ff, 0x110ff0),
        (0, [0x67, 0x67, 0x66], 0x30166, 0x110660),
        (31, [0x66, 0x90, 0], 0x10366, 0x110660),
        (32, [0x67, 0x90, 0], 0x10367, 0x110670),
    ] {
        m.write(0x200 + eip, &bytes).unwrap();
        c.pc = 0x108;
        c.x[20] = eip;
        let mut expected = c.x;
        expected[9] = packed;
        expected[26] = eip + (packed >> 16);
        let retired = c.retired_steps;
        assert_eq!(c.step(&mut m).unwrap(), None);
        assert_eq!((c.pc, c.x, c.retired_steps), (slot, expected, retired + 1));
        let fault = c.step(&mut m).unwrap().unwrap();
        assert_eq!((fault.pc, fault.cause), (slot, Cause::InstructionAccess));
    }
    // The charging form dispatches an ordinary opcode even when its byte is zero.
    m.write(0x220, &[0]).unwrap();
    c.x[26] = 0xbeef;
    c.pc = 0x10c;
    let mut expected = c.x;
    expected[19] = 1;
    expected[9] = 0x10300;
    expected[26] = 33;
    assert_eq!(c.step(&mut m).unwrap(), None);
    assert_eq!((c.pc, c.x), (0x110000, expected));
}

#[cfg(feature = "r86chip-iss-xnext")]
#[test]
fn xnext_charges_the_backedge_once_across_refill_and_wrap() {
    let mut m = Memory::new(0x2000);
    let mut c = Core::one_bank(0x100);
    c.x[1] = 0x202;
    c.x[2] = 3;
    c.x[19] = 2;
    c.x[20] = 0xffff_fffe;
    c.x[26] = 0xfeed;
    let again = i(0x53, 26, 20, 7, 0xc13);
    put(&mut m, 0x100, &[again]);
    // The sole remaining attempt follows a miss and a non-charging entry.
    put(
        &mut m,
        0x1004,
        &[
            i(0x53, 0, 20, 3, 1),
            i(0x53, 0, 2, 4, 0),
            i(0x53, 26, 20, 7, 0x813),
        ],
    );
    m.write(0x200, &[0x66, 0x67, 0x90]).unwrap();
    put(&mut m, 0x900, &[again]);
    let mut expected = c.x;
    expected[19] = 1;
    assert_eq!(c.step(&mut m).unwrap(), None);
    assert_eq!((c.pc, c.x), (0x1004, expected));
    for _ in 0..3 {
        assert_eq!(c.step(&mut m).unwrap(), None);
    }
    assert_eq!(
        (c.pc, c.x[19], c.x[20], c.x[26]),
        (0x900, 1, 0xffff_fffe, 1)
    );
    let mut expected = c.x;
    expected[19] = 0;
    assert_eq!(c.step(&mut m).unwrap(), None);
    assert_eq!((c.pc, c.x), (0x1000, expected));
}

#[cfg(feature = "r86chip-iss-xnext")]
#[test]
fn xnext_checks_budget_before_fetch_and_traps_without_partial_state() {
    for (address, left, exit) in [
        (0, 3, 0x1004),
        (0x8000_0000, 3, 0x1004),
        (0x1000, 0, 0x1000),
        (0x1000, 1, 0x1000),
        (0x1000, 2, 0),
    ] {
        let mut m = Memory::new(4096);
        let mut c = Core::one_bank(0x100);
        c.x[1] = address;
        c.x[2] = 1;
        c.x[19] = left;
        c.x[9] = 0x5432;
        c.x[26] = 19;
        put(
            &mut m,
            0x100,
            &[
                i(0x53, 0, 0, 3, 1),
                i(0x53, 0, 2, 4, 0),
                i(0x53, 26, 20, 7, 0xc13),
            ],
        );
        let mut expected = c.x;
        let t = c.run(&mut m, 3).unwrap();
        if exit == 0 {
            assert_eq!(
                (t.pc, t.cause, t.value),
                (0x108, Cause::LoadAccess, address)
            );
            assert_eq!(c.retired_steps, 2);
        } else {
            expected[19] = left.saturating_sub(1);
            assert_eq!(
                (t.pc, t.cause, c.retired_steps),
                (exit, Cause::StepLimit, 3)
            );
        }
        assert_eq!(c.x, expected);
    }
}

#[test]
fn fetch_window_folds_across_words_but_never_across_lines() {
    let mut m = Memory::new(0x220);
    let mut c = Core::new(0x100);
    c.x[1] = 0x200;
    c.x[2] = 64;
    c.x[3] = 3;
    c.x[4] = 30;
    c.x[5] = 31;
    c.x[6] = 32;
    m.write(0x203, &[0x67, 0x66, 0x89]).unwrap();
    m.write(0x21e, &[0x66, 0x67]).unwrap();
    put(
        &mut m,
        0x100,
        &[
            i(0x53, 0, 0, 3, 1),
            i(0x53, 0, 2, 4, 0),
            i(0x53, 10, 3, 7, 32),
            i(0x53, 11, 4, 7, 32),
            i(0x53, 12, 5, 7, 32),
            i(0x53, 13, 6, 7, 32),
        ],
    );
    let trap = c.run(&mut m, 10).unwrap();
    assert_eq!(&c.x[10..14], &[0x30389, 0x20167, 0x10067, 0]);
    assert_eq!((trap.cause, trap.value), (Cause::LoadAccess, 0x220));
}

#[test]
fn fetch_window_applies_code_defaults_once_and_keeps_byte_reads_raw() {
    let mut m = Memory::new(4096);
    let mut c = Core::one_bank(0x100);
    c.x[1] = 0x200;
    c.x[2] = 8;
    c.x[3] = 0xffff_ffff;
    c.x[4] = 1;
    c.x[5] = 2;
    c.x[6] = 4;
    c.x[7] = 5;
    let op = |d, a| i(0x53, d, a, 7, 32);
    m.write(0x200, &[0x66, 0x67, 0x90, 0x66, 0x66, 0x66, 0x90, 0x90])
        .unwrap();
    put(
        &mut m,
        0x100,
        &[
            i(0x53, 0, 0, 3, 1),
            i(0x53, 0, 2, 4, 3),
            op(10, 0),
            op(11, 4),
            op(12, 5),
            op(13, 6),
            op(14, 7),
            i(0x53, 15, 0, 7, 0),
            i(0x53, 0, 4, 4, 3),
            op(16, 0),
            i(0x53, 0, 2, 4, 2),
            op(17, 0),
            i(0x53, 0, 0, 4, 3),
            op(18, 0),
            0x00100073,
        ],
    );
    assert_eq!(c.run(&mut m, 32).unwrap().cause, Cause::Breakpoint);
    assert_eq!(
        &c.x[10..19],
        &[
            0x30090,
            0x20190,
            0x10390,
            0x30290,
            0x20290,
            0x66,
            0x10366,
            0x30390,
            u32::MAX
        ]
    );
}

#[test]
fn fetch_window_refuses_devices_and_traps_bad_memory_and_encodings() {
    for (addr, imm, cause) in [
        (0, 0, Cause::Breakpoint),
        (0x8000_000c, 32, Cause::Breakpoint),
        (4099, 32, Cause::LoadAccess),
        (4099, 0, Cause::LoadAccess),
        (4, 1, Cause::IllegalInstruction),
        (4, 64, Cause::IllegalInstruction),
    ] {
        let mut m = Memory::new(4096);
        let mut c = Core::new(0x100);
        c.x[1] = addr;
        c.x[2] = 1;
        c.x[3] = 99;
        put(
            &mut m,
            0x100,
            &[
                i(0x53, 0, 0, 3, 1),
                i(0x53, 0, 2, 4, 0),
                i(0x53, 3, 0, 7, imm),
                0x00100073,
            ],
        );
        let t = c.run(&mut m, 10).unwrap();
        assert_eq!(t.cause, cause);
        if cause == Cause::LoadAccess {
            assert_eq!(t.value, addr);
        }
        assert_eq!(
            c.x[3],
            if cause == Cause::Breakpoint {
                u32::MAX
            } else {
                99
            }
        );
    }
}

#[test]
fn b1_context_faults_preserve_state() {
    for word in [
        i(0x7b, 0, 1, 1, 0),  // reserved XEAINFO rs1
        i(0x7b, 0, 0, 5, 0),  // XLEAVE from runtime
        i(0x7b, 0, 1, 4, 1),  // reserved XENTER operand
        i(0x7b, 1, 3, 6, 32), // invalid XINFO selector
        i(0x7b, 1, 0, 6, 1),  // nonzero rs2
        i(0x7b, 1, 0, 7, 1),  // nonzero rs2
    ] {
        let mut m = Memory::new(4096);
        put(&mut m, 0x100, &[word]);
        let mut c = Core::new(0x100);
        c.x[1] = 0x200;
        let before = c.x;
        assert_eq!(
            c.step(&mut m).unwrap().unwrap().cause,
            Cause::IllegalInstruction
        );
        assert_eq!(c.x, before);
        assert_eq!(c.pc, 0x100);
        assert_eq!(c.bank_enters, 0);
    }
    let mut m = Memory::new(4096);
    put(&mut m, 0x100, &[i(0x7b, 0, 1, 4, 0)]);
    put(&mut m, 0x200, &[i(0x7b, 0, 1, 4, 0)]);
    let mut c = Core::new(0x100);
    c.x[1] = 0x202;
    assert_eq!(
        c.step(&mut m).unwrap().unwrap().cause,
        Cause::InstructionMisaligned
    );
    assert_eq!(c.x[1], 0x202);
    assert_eq!(c.bank_enters, 0);
    c.x[1] = 0x200;
    c.step(&mut m).unwrap();
    let bank = c.x;
    assert_eq!(
        c.step(&mut m).unwrap().unwrap().cause,
        Cause::IllegalInstruction
    );
    assert_eq!(c.x, bank);
    assert_eq!(c.bank_enters, 1);
}

#[test]
fn rv32_integer_registers_immediates_and_zero() {
    // Exercise high register indices, including x31.
    let a = 0x80000005;
    for (f, k, expected) in [
        (0, 0, 0x80000028),
        (0, 32, 0x7fffffe2),
        (1, 0, 0x28),
        (2, 0, 1),
        (3, 0, 0),
        (4, 0, 0x80000026),
        (5, 0, 0x10000000),
        (5, 32, 0xf0000000),
        (6, 0, 0x80000027),
        (7, 0, 1),
    ] {
        assert_eq!(one(r(30, 17, 31, f, k), a, 35).x[30], expected);
    }
    for (f, imm, expected) in [
        (0, -1, 0x80000004),
        (2, -1, 1),
        (3, -1, 1),
        (4, -1, 0x7ffffffa),
        (6, -1, 0xffffffff),
        (7, -1, a),
        (1, 3, 0x28),
        (5, 3, 0x10000000),
        (5, 1027, 0xf0000000),
    ] {
        assert_eq!(one(i(0x13, 30, 17, f, imm), a, 0).x[30], expected);
    }
    assert_eq!(one(0xdeadb000 | 30 << 7 | 0x37, 0, 0).x[30], 0xdeadb000);
    assert_eq!(one(0xdeadb000 | 30 << 7 | 0x17, 0, 0).x[30], 0xdeadb100);
    assert_eq!(one(i(0x13, 0, 17, 0, 77), a, 0).x[0], 0);
    for dest in 1..32 {
        assert_eq!(
            one(i(0x13, dest, 0, 0, -13), 0, 0).x[dest as usize],
            (-13i32) as u32
        );
    }
}

#[test]
fn rv32_m_all_forms_signed_edges_and_zero_divisors() {
    let mut values = vec![
        0, 1, 2, 3, 0x7fffffff, 0x80000000, 0x80000001, 0xfffffffe, 0xffffffff,
    ];
    let mut seed = 9283u32;
    for _ in 0..40 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        values.push(seed);
    }
    // Wide integer reference avoids sharing the simulator's wrapping intrinsics.
    for &a in &values {
        for &b in &values {
            let sa = a as i32 as i128;
            let sb = b as i32 as i128;
            let expected = [
                (a as u128 * b as u128) as u32,
                ((sa * sb) >> 32) as u32,
                ((sa * b as i128) >> 32) as u32,
                ((a as u128 * b as u128) >> 32) as u32,
                if b == 0 { u32::MAX } else { (sa / sb) as u32 },
                if b == 0 {
                    u32::MAX
                } else {
                    (a as u128 / b as u128) as u32
                },
                if b == 0 { a } else { (sa % sb) as u32 },
                if b == 0 {
                    a
                } else {
                    (a as u128 % b as u128) as u32
                },
            ];
            for (f, expected) in expected.into_iter().enumerate() {
                assert_eq!(
                    one(r(30, 17, 31, f as u32, 1), a, b).x[30],
                    expected,
                    "M{f} {a:08x} {b:08x}"
                );
            }
        }
    }
}

#[test]
fn rv32_branches_links_alignment_and_fault_order() {
    for (f, take) in [
        (0, false),
        (1, true),
        (4, true),
        (5, false),
        (6, false),
        (7, true),
    ] {
        assert_eq!(
            one(branch(17, 31, f, -16), u32::MAX, 1).pc,
            if take { 0xf0 } else { 0x104 }
        );
        // Reverse operands to cover the other outcomes of ordered comparisons.
        if f >= 4 {
            assert_eq!(
                one(branch(17, 31, f, 16), 1, u32::MAX).pc,
                if take { 0x104 } else { 0x110 }
            );
        }
    }
    assert_eq!(one(branch(17, 31, 0, 8), 1, 1).pc, 0x108);
    assert_eq!(one(branch(17, 31, 1, 8), 1, 1).pc, 0x104);
    let c = one(0x008000ef, 0, 0); // JAL x1,+8
    assert_eq!((c.pc, c.x[1]), (0x108, 0x104));
    let c = one(i(0x67, 17, 17, 0, -1), 0x202, 0); // overlapping rs1/rd, clear bit zero
    assert_eq!((c.pc, c.x[17]), (0x200, 0x104));
}

#[test]
fn rv32_precise_traps_and_reserved_encodings() {
    let mut m = Memory::new(4096);
    for word in [
        0,
        0xffffffff,
        r(1, 17, 31, 0, 2),
        i(0x13, 1, 17, 1, 32),
        0x30001073,
        0x0000_305b, // guest-memory width 3 is reserved
        0x0010_503b, // carry rotate with register count
        0x0220_603b, // carry rotate by two
        0x0800_703b, // XSHD outside bank 1
    ] {
        put(&mut m, 0, &[word]);
        let mut c = Core::new(0);
        assert_eq!(
            c.step(&mut m).unwrap().unwrap().cause,
            Cause::IllegalInstruction
        );
        assert_eq!(c.pc, 0);
    }
    for word in [0x002000ef, branch(0, 0, 0, 2), i(0x67, 1, 17, 0, 0)] {
        put(&mut m, 0, &[word]);
        let mut c = Core::new(0);
        c.x[17] = 2;
        c.x[1] = 99;
        assert_eq!(
            c.step(&mut m).unwrap().unwrap().cause,
            Cause::InstructionMisaligned
        );
        assert_eq!((c.pc, c.x[1]), (0, 99));
    }
    assert_eq!(one(branch(17, 31, 0, 2), 1, 2).pc, 0x104); // not taken does not fault
    for (word, cause) in [(0x73, Cause::Ecall), (0x100073, Cause::Breakpoint)] {
        put(&mut m, 0, &[word]);
        let mut c = Core::new(0);
        assert_eq!(c.step(&mut m).unwrap().unwrap().cause, cause);
        assert_eq!(c.pc, 0);
    }
    assert_eq!(
        Core::new(2).step(&mut m).unwrap().unwrap().cause,
        Cause::InstructionMisaligned
    );
    assert_eq!(
        Core::new(4096).step(&mut m).unwrap().unwrap().cause,
        Cause::InstructionAccess
    );
    // Access fault at a JALR target belongs to the next fetch; link already commits.
    put(&mut m, 0, &[i(0x67, 1, 17, 0, 0)]);
    let mut c = Core::new(0);
    c.x[17] = 4096;
    assert_eq!(c.step(&mut m).unwrap(), None);
    assert_eq!(c.x[1], 4);
    assert_eq!(c.step(&mut m).unwrap().unwrap().pc, 4096);
}

#[test]
fn rv32_memory_widths_sign_extension_and_precise_failures() {
    let mut m = Memory::new(4096);
    m.write(0x800, &[0x80, 0xff, 0x34, 0x92]).unwrap();
    for (f, expected) in [
        (0, 0xffffff80),
        (1, 0xffffff80),
        (2, 0x9234ff80),
        (4, 0x80),
        (5, 0xff80),
    ] {
        put(&mut m, 0, &[i(3, 30, 17, f, -4)]);
        let mut c = Core::new(0);
        c.x[17] = 0x804;
        assert_eq!(c.step(&mut m).unwrap(), None);
        assert_eq!(c.x[30], expected);
    }
    for (f, bytes) in [(0, 1), (1, 2), (2, 4)] {
        put(&mut m, 0, &[store(17, 31, f, -4)]);
        let mut c = Core::new(0);
        c.x[17] = 0x904;
        c.x[31] = 0x12345678;
        assert_eq!(c.step(&mut m).unwrap(), None);
        assert_eq!(
            &m.ram[0x900..0x900 + bytes],
            &[0x78, 0x56, 0x34, 0x12][..bytes]
        );
    }
    for (word, addr, cause) in [
        (i(3, 0, 17, 2, 0), 4096, Cause::LoadAccess), // loads to zero still fault
        (i(3, 1, 17, 2, 0), 4095, Cause::LoadAccess),
        (i(3, 0, 17, 1, 0), 4095, Cause::LoadAccess),
        (store(17, 31, 2, 0), 4096, Cause::StoreAccess),
        (store(17, 31, 1, 0), 4095, Cause::StoreAccess),
        (store(17, 31, 2, 0), 4093, Cause::StoreAccess),
        (i(3, 1, 17, 2, 0), 0x7fff_fffe, Cause::LoadMisaligned),
        (store(17, 31, 1, 0), 0x7fff_ffff, Cause::StoreMisaligned),
        (i(3, 1, 17, 5, 0), 0x8000_0001, Cause::LoadMisaligned),
        (store(17, 31, 2, 0), u32::MAX, Cause::StoreMisaligned),
    ] {
        put(&mut m, 0, &[word]);
        let before = m.ram.clone();
        let mut c = Core::new(0);
        c.x[17] = addr;
        c.x[1] = 99;
        c.x[31] = u32::MAX;
        let fault = c.step(&mut m).unwrap().unwrap();
        assert_eq!((fault.cause, fault.value), (cause, addr));
        assert_eq!((c.pc, c.x[1]), (0, 99));
        assert_eq!(m.ram, before);
    }
}

#[test]
fn rv32_unaligned_ram_spans_words_lines_and_pages() {
    for addr in 0xffd..=0x1003 {
        for (store_f3, load_f3, expected) in
            [(1, 1, 0xffff_8012), (1, 5, 0x8012), (2, 2, 0xface_8012)]
        {
            let mut m = Memory::new(8192);
            let mut c = Core::new(0);
            c.x[17] = addr + 5;
            c.x[31] = 0xface_8012;
            put(
                &mut m,
                0,
                &[store(17, 31, store_f3, -5), i(3, 1, 17, load_f3, -5)],
            );
            m.ram[0xffc..0x1008].fill(0xa5);
            let mut after = m.ram.clone();
            let begin = addr as usize;
            let n = 1 << store_f3;
            after[begin..begin + n].copy_from_slice(&c.x[31].to_le_bytes()[..n]);
            assert_eq!(c.step(&mut m).unwrap(), None);
            assert_eq!(m.ram, after);
            assert_eq!(c.step(&mut m).unwrap(), None);
            assert_eq!(c.x[1], expected);
        }
    }
}

#[test]
fn rv32_fence_i_publishes_modified_code() {
    let mut m = Memory::new(4096);
    let mut c = Core::new(0);
    put(&mut m, 0, &[i(0x13, 10, 0, 0, 1), 0x0000100f]);
    c.step(&mut m).unwrap();
    assert_eq!(c.x[10], 1);
    put(&mut m, 0, &[i(0x13, 10, 0, 0, 2)]);
    c.pc = 0;
    c.step(&mut m).unwrap();
    assert_eq!(c.x[10], 1);
    c.step(&mut m).unwrap();
    assert_eq!(c.fences, 1);
    c.pc = 0;
    c.step(&mut m).unwrap();
    assert_eq!(c.x[10], 2);
    // FENCE does not modify GPRs even with nonzero reserved operand fields.
    let c = one(i(0x0f, 30, 17, 0, -1), 7, 8);
    assert_eq!(c.x[30], 0);
}

#[test]
fn elf_loader_validates_before_mutating_memory() {
    let mut elf = vec![0u8; 88];
    elf[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    for (n, v) in [(16, 2u16), (18, 243), (40, 52), (42, 32), (44, 1)] {
        elf[n..n + 2].copy_from_slice(&v.to_le_bytes());
    }
    for (n, v) in [
        (20, 1u32),
        (24, 0x100),
        (28, 52),
        (52, 1),
        (56, 84),
        (60, 0x100),
        (64, 0x100),
        (68, 4),
        (72, 8),
        (76, 5),
        (84, 0x73),
    ] {
        elf[n..n + 4].copy_from_slice(&v.to_le_bytes());
    }
    let mut m = Memory::new(4096);
    assert_eq!(rv32::load_elf(&elf, &mut m).unwrap(), 0x100);
    assert_eq!(m.read(0x100, 32), 0x73);
    assert_eq!(m.read(0x104, 32), 0);
    let before = m.ram.clone();
    for (n, v) in [
        (18, 0u8),
        (36, 1),
        (60, 255),
        (68, 255),
        (72, 0),
        (76, 4),
        (44, 255),
    ] {
        let mut bad = elf.clone();
        bad[n] = v;
        assert!(rv32::load_elf(&bad, &mut m).is_err(), "byte {n}");
        assert_eq!(m.ram, before);
    }
    for end in 0..elf.len() {
        assert!(rv32::load_elf(&elf[..end], &mut m).is_err());
    }
}

#[test]
fn native_word_device_has_ordered_effects_only_at_aligned_data_accesses() {
    let mut m = Memory::new(4096);
    let mut sequence = 0;
    m.device = Some(super::memory::WordPort {
        transfer: Box::new(move |_, _| {
            sequence += 1;
            Ok(sequence)
        }),
        trace: Some(Vec::new()),
    });
    let mut c = Core::new(0x100);
    c.x[1] = 0x8000_0000;
    c.x[2] = 97;
    put(
        &mut m,
        0x100,
        &[
            store(1, 2, 2, 0),
            i(3, 0, 1, 2, 12),
            i(3, 3, 1, 2, 12),
            store(1, 2, 2, 1),
            i(3, 4, 1, 0, 12),
        ],
    );
    assert_eq!(c.run(&mut m, 12).unwrap().cause, Cause::StoreMisaligned);
    assert_eq!((c.x[0], c.x[3], c.pc), (0, 3, 0x10c));
    c.pc += 4;
    assert_eq!(c.step(&mut m).unwrap().unwrap().cause, Cause::LoadAccess);
    c.pc = c.x[1];
    assert_eq!(
        c.step(&mut m).unwrap().unwrap().cause,
        Cause::InstructionAccess
    );
    assert_eq!(
        m.device.unwrap().trace.unwrap(),
        [
            (97 << 32) | 0x8000_0001u64,
            (2 << 32) | 0x8000_000c,
            (3 << 32) | 0x8000_000c,
        ]
    );
}
