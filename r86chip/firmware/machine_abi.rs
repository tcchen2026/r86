//! Fixed little-endian simulation RAM layout, not Rust object serialization.
//! All constants here are NATIVE physical addresses. r86's interpreter, JIT and
//! device state belong to firmware; the PC it simulates has a separate guest
//! address space. Eligible guest RAM is backed at GUEST + guest physical offset,
//! after the guest bus resolves range/type/A20/overlay rules. Guest PTEs never
//! contain native pointers. See design/ADDRESS_SPACE.md for ownership and limits.
//! The native-primitives build configures that window for this guest backing.
#![allow(dead_code)]
// The PC packs all native storage below the end of guest RAM. The direct
// kernel fixture keeps its larger, sparse image and full trace area.
const PC: bool = cfg!(all(feature = "mcu", feature = "r86chip"));
pub const NANO: bool = cfg!(feature = "tang-nano20k");
pub const CONFIG: usize = if PC { 0x0018_0000 } else { 0x0080_0000 };
pub const OUTPUT: usize = if PC { CONFIG + 0x8000 } else { 0x0090_0000 };
pub const OUTPUT_BYTES: usize = if PC { 0x4000 } else { 1024 * 1024 };
pub const HEAP: usize = if PC { CONFIG + 0x10000 } else { 0x0200_0000 };
pub const STACK_TOP: usize = if NANO {
    0x0030_0000
} else if PC {
    0x0070_0000
} else {
    0x0800_0000
};
// The PC heap also holds the page watches for up to 128 MiB of guest RAM.
pub const STACK_FLOOR: usize = STACK_TOP
    - if NANO {
        384 * 1024
    } else if PC {
        768 * 1024
    } else {
        1024 * 1024
    };
pub const HEAP_BYTES: usize = if PC {
    STACK_FLOOR - HEAP
} else {
    64 * 1024 * 1024
};
pub const VIDEO: usize = STACK_TOP;
pub const GUEST: usize = if PC { VIDEO + 0x0010_0000 } else { 0x1000_0000 };
pub const BOUNDARIES: usize = if PC {
    OUTPUT + OUTPUT_BYTES
} else {
    0x1800_0000
};
pub const BOUNDARY_BYTES: usize = if PC {
    HEAP - BOUNDARIES
} else {
    64 * 1024 * 1024
};
pub const HEAP_PEAK: usize = CONFIG + 0x110;
pub const JIT_CLEARS: usize = CONFIG + 0x118;
pub const MAX_GUEST_BYTES: usize = if NANO { 4 << 20 } else { 128 << 20 };

// The direct kernel fixtures have a fixed guest size. PC loaders pass
// the actual number of guest bytes at CONFIG + 16.
pub const GUEST_BYTES: usize = MAX_GUEST_BYTES;
pub const NATIVE_BYTES: usize = 512 * 1024 * 1024;
/// Optional cold replay at the return from a PC observation ECALL.
/// Slot zero is the resume PC, followed by x1..x30. t6 is call-clobbered.
pub const REPLAY: usize = CONFIG + 0x200;
pub const REPLAY_STEPS: usize = REPLAY + 128;
pub const REPLAY_END: usize = REPLAY_STEPS + 4;
/// Byte count, then records of step u64, length u32 and set-2 bytes.
/// A zero length introduces dx i16, dy i16 and L/R/M button bits in one byte.
pub const INPUT: usize = CONFIG + 0x1000;
pub const MAGIC: u32 = 0x5238_364d;
pub const WORKLOAD_FLAGS: usize = CONFIG + 28;
pub const WORKLOAD_LUA: u32 = 1;
pub const WORKLOAD_JIT: u32 = 2;
pub const WORKLOAD_PC: u32 = 16;
/// Run to the final EBREAK without an ISS observation harness.
pub const WORKLOAD_BOARD: u32 = 32;
pub const WORKLOAD_NO_CDROM: u32 = 64;
pub const WORKLOAD_DVI: u32 = 128;
/// Zero selects the Windows capacity capture schedule. PC firmware only.
pub const PC_TICKS_PER_STEP: usize = CONFIG + 12;
/// Board result after cache drain. RGBA address, width and height in words.
pub const BOARD_FRAME: usize = CONFIG + 0x120;
pub const WORKLOAD_BOUNDARIES: u32 = 4;
pub const STATUS: usize = CONFIG + 0x40;
pub const STEPS_LO: usize = CONFIG + 0x44;
pub const STEPS_HI: usize = CONFIG + 0x48;
pub const EIP: usize = CONFIG + 0x4c;
pub const OUTPUT_LEN: usize = CONFIG + 0x50;
pub const JIT_NATIVE: usize = CONFIG + 0x58;
pub const JIT_INVOKES: usize = CONFIG + 0x60;
pub const JIT_BLOCKS: usize = CONFIG + 0x68;
pub const JIT_USER: usize = CONFIG + 0x70;
pub const CPU_REGS: usize = CONFIG + 0x80;
pub const CPU_FLAGS: usize = CONFIG + 0xa0;
pub const JIT_INVALIDATIONS: usize = CONFIG + 0xa8;
pub const CPU_TSC: usize = CONFIG + 0xb0;
pub const BOUNDARY_LEN: usize = CONFIG + 0xb8;
pub const BOUNDARY_WORDS: usize = 16;
/// Interpreter primitives. 0 software, 1 native arithmetic and memory, 2 arithmetic only.
pub const CHIP_EXTENSIONS: usize = CONFIG + 0xc0;
pub const X86_COMPLETED: usize = CONFIG + 0xf0;
pub const X86_FAULT_ATTEMPTS: usize = CONFIG + 0xf8;
pub const X86_REPEAT_CHUNKS: usize = CONFIG + 0x100;
pub const X86_HALTED_POLLS: usize = CONFIG + 0x108;
pub const MARKER: &[u8] = b"R86_CHIP_TINYCORE_OK";
pub const LUA_MARKER: &[u8] = b"R86_CHIP_LUA_OK";

/// Diagnostic record: steps, TSC, EIP, flags, GPRs, CR0 and CR3 as LE words.
/// This is an observation format, not a resumable CPU or Rust-layout snapshot.
pub fn boundary(step: u64, cpu: &r86::x86::Cpu) -> [u32; BOUNDARY_WORDS] {
    let mut words = [0; BOUNDARY_WORDS];
    words[..6].copy_from_slice(&[
        step as u32,
        (step >> 32) as u32,
        cpu.tsc() as u32,
        (cpu.tsc() >> 32) as u32,
        cpu.eip,
        cpu.effective_eflags(),
    ]);
    words[6..14].copy_from_slice(&cpu.regs);
    words[14] = cpu.cr0;
    words[15] = cpu.cr3;
    words
}

/// Diagnostic payload in the existing BOUNDARIES observation buffer. Requires
/// WORKLOAD_BOUNDARIES too; mutually exclusive with boundary records. No ISS/ISA
/// changes: the host runner already exports this buffer verbatim after EBREAK.
pub const WORKLOAD_JIT_HISTOGRAM: u32 = 8;
pub const JIT_HIST_MAGIC: u32 = 0x4a49_5432;
pub const JIT_HIST_BYTES: usize = 4352; // 16-byte header + 535 u64 counters, padded to 64.

const _: () = assert!(JIT_HIST_BYTES <= BOUNDARY_BYTES);
