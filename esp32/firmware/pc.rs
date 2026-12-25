//! An r86 PC run for a fixed number of steps by the RV32 JIT or the
//! interpreter, with SeaBIOS and one read-only disk image. `crate::host`
//! supplies files, guest RAM and the cost counter: QEMU semihosting or the
//! board's loader. `run.txt` holds `<jit|interp> <steps> [MiB]` and `keys.txt`
//! an optional keyboard script (`cortex-m/firmware/w95a.keys`). Both engines
//! must report the same `result` line.
extern crate alloc;
use crate::{
    abi::{Console, code_memory, finish, set_arena_bytes},
    host,
};
use alloc::vec::Vec;
use core::fmt::Write;
use r86::{
    FirmwareDisplay,
    disk::Disk,
    machine::Machine,
    x86::{
        SegmentReg,
        cpu::{CR0_PE, SEGMENT_FLAG_DEFAULT_BIG},
    },
};

const WINDOW: u64 = 50_000_000;

fn hash(ram: &[u8]) -> u64 {
    ram.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// (step, set-2 bytes) of each key event; screenshot markers are skipped.
fn keys() -> Vec<(u64, Vec<u8>)> {
    let script = host::text(b"keys.txt\0").unwrap_or_default();
    let lines = script.lines().map(|line| line.split('#').next().unwrap());
    lines
        .filter(|line| !line.trim().is_empty() && !line.contains('!'))
        .map(|line| {
            let (step, bytes) = line.trim().split_once(' ').unwrap();
            let bytes = bytes.split_whitespace();
            (
                step.parse().unwrap(),
                bytes.map(|b| u8::from_str_radix(b, 16).unwrap()).collect(),
            )
        })
        .collect()
}

fn machine(engine: &str, mib: usize) -> Machine {
    set_arena_bytes(2 << 20);
    // SAFETY: nothing else uses this range.
    let ram = unsafe { core::slice::from_raw_parts_mut(host::GUEST as *mut u8, mib << 20) };
    ram.fill(0);
    let mut machine = Machine::new_firmware_in(ram, FirmwareDisplay::Vga).unwrap();
    let bios = include_bytes!("../../firmware/seabios/bios.bin");
    machine.load_bios_rom(bios).unwrap();
    let vga = include_bytes!("../../firmware/seabios/vgabios-stdvga.bin");
    machine.load_option_rom(0xc0000, vga).unwrap();
    machine.attach_disk(
        Disk::platform(0, host::disk_sectors(), false)
            .unwrap()
            .frozen(),
    );
    machine.set_jit_enabled(engine == "jit").unwrap();
    machine
}

pub fn run() -> ! {
    let run = host::text(b"run.txt\0").expect("run.txt");
    let mut fields = run.split_whitespace();
    let engine = fields.next().unwrap();
    let steps: u64 = fields.next().unwrap().parse().unwrap();
    let mib: usize = fields.next().map_or(16, |mib| mib.parse().unwrap());
    assert!((1..=host::guest_max_mib()).contains(&mib));
    let mut machine = machine(engine, mib);
    let _ = writeln!(Console, "r86 on RV32, {engine}, {steps} steps, {mib} MiB");

    let keys = keys();
    let mut keys = keys.iter().peekable();
    let mut modes = [0u32; 3];
    let mut begin = host::counter();
    while machine.step_count() < steps {
        let now = machine.step_count();
        if let Some((_, bytes)) = keys.next_if(|(step, _)| *step == now) {
            machine.inject_scancode_set2(bytes);
        }
        let next_key = keys.peek().map_or(steps, |(step, _)| *step);
        let slice = (4096 - now % 4096)
            .min(steps - now)
            .min(WINDOW - now % WINDOW)
            .min(next_key - now);
        let report = machine.run_until_serial_output(slice).unwrap();
        assert!(report.stop.is_none(), "guest stop: {report:?}");
        let cpu = machine.cpu();
        let protected = cpu.cr0 & CR0_PE != 0 && cpu.eflags & (1 << 17) == 0;
        let wide = cpu.seg(SegmentReg::Cs).flags & SEGMENT_FLAG_DEFAULT_BIG != 0;
        modes[usize::from(protected) + usize::from(protected && wide)] += 1;
        let done = machine.step_count();
        if done % WINDOW == 0 || done == steps {
            let spent = host::counter() - begin;
            let executed = (done - 1) % WINDOW + 1;
            let _ = writeln!(
                Console,
                "cost: to_step={done} per_step_x100={} real/16/32={modes:?} ram_fnv64={:016x}",
                spent * 100 / executed,
                hash(machine.ram())
            );
            modes = [0; 3];
            begin = host::counter();
        }
    }

    let cpu = machine.cpu();
    let _ = writeln!(
        Console,
        "result: steps={} eip={:#x} eflags={:#x} tsc={} regs={:x?} ram_fnv64={:016x}",
        machine.step_count(),
        cpu.eip,
        cpu.effective_eflags(),
        cpu.tsc(),
        cpu.regs,
        hash(machine.ram())
    );
    let _ = writeln!(Console, "{}", machine.jit_report());
    machine.set_jit_enabled(false).unwrap();
    let info = machine.vga().mode_info();
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    // SAFETY: the engine was dropped above. The board's heap has no room.
    let pixels = &mut unsafe { code_memory() }[..(width * height * 4) as usize];
    machine.vga().render_rgba(pixels).expect("VGA render");
    // Width and height, then RGBA rows.
    let size = [width.to_le_bytes(), height.to_le_bytes()].concat();
    host::save(b"frame.bin\0", &[&size, pixels]);
    host::save(b"ram.bin\0", &[machine.ram()]);
    finish(true)
}
