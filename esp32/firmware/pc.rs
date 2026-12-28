//! An r86 PC run by the RV32 JIT or the interpreter with SeaBIOS and a
//! frozen disk image. `crate::host` supplies files, guest RAM and the
//! cost counter through QEMU semihosting or the board's loader.
//! `run.txt` holds `<jit|interp> <steps> [MiB]` and `keys.txt` an optional
//! keyboard script (`cortex-m/firmware/w95a.keys`). NestStation also accepts
//! `live` in place of a step count for physical input.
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

// Return directly into the caller. Configuring the PC here keeps a second
// Machine on the stack while constructing its CPU.
#[inline(never)]
fn machine(mib: usize) -> Machine {
    set_arena_bytes(2 << 20);
    // SAFETY: nothing else uses this range.
    let ram = unsafe { core::slice::from_raw_parts_mut(host::GUEST as *mut u8, mib << 20) };
    ram.fill(0);
    Machine::new_firmware_in(ram, FirmwareDisplay::Vga).unwrap()
}

pub fn run(mut poll: impl FnMut(&mut Machine, bool)) -> ! {
    let run = host::text(b"run.txt\0").expect("run.txt");
    let mut fields = run.split_whitespace();
    let engine = fields.next().unwrap();
    assert!(matches!(engine, "jit" | "interp"), "unknown engine");
    let count = fields.next().unwrap();
    let live = cfg!(feature = "neststation") && count == "live";
    let steps = if live {
        u64::MAX
    } else {
        count.parse().unwrap()
    };
    let mib: usize = fields.next().map_or(16, |mib| mib.parse().unwrap());
    assert!((1..=host::guest_max_mib()).contains(&mib));
    let mut machine = machine(mib);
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
    #[cfg(feature = "neststation")]
    if live {
        // 16 device ticks per PIT period give about 4.77 M steps/s
        // at four ticks per step. Keep one rate for the whole session.
        machine
            .set_deterministic_clock_rate(core::num::NonZeroU32::new(4).unwrap(), 0)
            .unwrap();
    }
    let units = if live { "" } else { " steps" };
    let _ = writeln!(Console, "r86 on RV32, {engine}, {count}{units}, {mib} MiB");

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
        if live && matches!(report.stop, Some(r86::machine::GuestStepStatus::PoweredOff)) {
            let _ = writeln!(Console, "guest powered off");
            finish(true);
        }
        assert!(report.stop.is_none(), "guest stop: {report:?}");
        poll(&mut machine, live);
        if live {
            continue;
        }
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
    let _ = writeln!(Console, "heap: peak {} bytes", crate::heap::high_water());
    machine.set_jit_enabled(false).unwrap();
    let info = machine.vga().mode_info();
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    // SAFETY: the JIT was dropped above. The arena holds a text frame,
    // but a full RGBA graphics frame can exceed it even at 1024x768.
    let buffer = unsafe { code_memory() };
    host::save(b"frame.bin\0", |write| {
        write(&width.to_le_bytes());
        write(&height.to_le_bytes());
        let pitch = width as usize * 4;
        let bytes = height as usize * pitch;
        if let Some(frame) = buffer.get_mut(..bytes) {
            machine.vga().render_rgba(frame).expect("VGA render");
            write(frame);
        } else {
            let rows = machine.vga().graphics_rows().expect("large graphics frame");
            let capacity = buffer.len() / pitch;
            for first in (0..height as usize).step_by(capacity) {
                let count = capacity.min(height as usize - first);
                let band = &mut buffer[..count * pitch];
                let (pixels, _) = band.as_chunks_mut::<4>();
                for (i, row) in pixels.chunks_exact_mut(width as usize).enumerate() {
                    rows.rgba((first + i) as u16, row);
                }
                write(band);
            }
        }
    });
    host::save(b"ram.bin\0", |write| write(machine.ram()));
    finish(true)
}
