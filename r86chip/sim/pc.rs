//! Frozen PC benchmark for r86-run. The host interpreter independently boots
//! the same inputs and compares observations. It never supplies CPU state to
//! the ISS. The native port serves frozen disk sectors and optional Nano video.
#[path = "../firmware/machine_abi.rs"]
mod abi;
#[allow(dead_code)]
#[path = "cache_estimate.rs"]
mod cache_estimate;
#[path = "memory.rs"]
mod memory;
#[path = "../firmware/pc.rs"]
mod pc;
#[allow(dead_code)]
#[path = "rv32.rs"]
mod rv32;

use abi::*;
use memory::{Memory, WordPort};
use r86::{
    FirmwareDisplay,
    disk::{Disk, SECTOR_SIZE},
    machine::Machine,
};
use std::{fs, io::Write, path::Path};

fn pc_core(pc: u32) -> rv32::Core {
    if NANO {
        rv32::Core::one_bank(pc)
    } else {
        rv32::Core::new(pc)
    }
}

fn frozen(path: &str) -> Result<Disk, String> {
    Disk::open(path, false)
        .map(Disk::frozen)
        .map_err(|e| e.to_string())
}

/// The UART client gets the same cold image as the ISS, then services one
/// blocking sector request at a time. The frozen overlay lives in r86-run.
fn board_stdio(ram: &[u8], mut disk: Disk) -> std::io::Result<()> {
    use std::io::{self, Read};

    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    output.write_all(if NANO { b"R86N" } else { b"R86C" })?;
    output.write_all(&(ram.len() as u32).to_le_bytes())?;
    output.write_all(ram)?;
    output.flush()?;
    let mut data = [0; SECTOR_SIZE];
    let mut op = [0];
    while input.read(&mut op)? != 0 {
        let mut address = [0; 4];
        input.read_exact(&mut address)?;
        let lba = u64::from(u32::from_le_bytes(address));
        match op[0] {
            1 => disk.read(lba, &mut data),
            2 => {
                input.read_exact(&mut data)?;
                disk.write(lba, &data)
            }
            3 if lba == 0 => disk.flush(),
            _ => return Err(io::Error::other("bad board disk request")),
        }
        .map_err(|e| io::Error::other(e.to_string()))?;
        output.write_all(if op[0] == 1 { &data[..] } else { &[0] })?;
        output.flush()?;
    }
    Ok(())
}

/// The same native word stream drives the live frozen disk and the RTL
/// check. Only the live machine owns the disk. A window collects transfers
/// until the uninterrupted run reaches the chosen observation.
fn disk_port(mut disk: Disk, mut log: Option<fs::File>) -> WordPort {
    let mut bytes = [0u8; SECTOR_SIZE];
    let mut at = SECTOR_SIZE;
    let mut writing = None;
    WordPort {
        trace: None,
        transfer: Box::new(move |addr, store| {
            if at == SECTOR_SIZE {
                let (op, lba) = match (addr, store) {
                    (pc::READ, Some(lba)) => {
                        disk.read(u64::from(lba), &mut bytes)
                            .map_err(|e| e.to_string())?;
                        writing = None;
                        (1, lba)
                    }
                    (pc::WRITE, Some(lba)) => {
                        writing = Some(u64::from(lba));
                        (2, lba)
                    }
                    (pc::FLUSH, Some(0)) => {
                        disk.flush().map_err(|e| e.to_string())?;
                        (3, 0)
                    }
                    _ => return Err(format!("invalid disk command {addr:#x} {store:?}")),
                };
                // Log guest commands only. The UART may read extra sectors.
                if let Some(log) = &mut log {
                    writeln!(log, "{op} {lba}").map_err(|e| e.to_string())?;
                }
                if addr != pc::FLUSH {
                    at = 0;
                }
                return Ok(0);
            }
            if addr != pc::DATA || store.is_some() != writing.is_some() {
                return Err(format!(
                    "invalid disk transfer at byte {at}: {addr:#x} {store:?}"
                ));
            }
            let word = &mut bytes[at..at + 4];
            at += 4;
            if let Some(data) = store {
                word.copy_from_slice(&data.to_le_bytes());
                if at == SECTOR_SIZE {
                    disk.write(writing.unwrap(), &bytes)
                        .map_err(|e| e.to_string())?;
                }
                Ok(0)
            } else {
                Ok(u32::from_le_bytes(word.try_into().unwrap()))
            }
        }),
    }
}

/// Run the exact board image from reset, without comparison ECALLs.
/// The ordinary paired run separately checks the shared x86 semantics.
fn board_iss(
    mut core: rv32::Core,
    mut memory: Memory,
    drive: Disk,
    out: &Path,
    limit: u64,
) -> Result<(), String> {
    let log = fs::File::create(out.join("disk.log")).map_err(|e| e.to_string())?;
    memory.device = Some(disk_port(drive, Some(log)));
    #[cfg(feature = "tang-nano20k")]
    let display = if memory.read(WORKLOAD_FLAGS as u32, 32) & WORKLOAD_DVI != 0 {
        let video = std::rc::Rc::new(std::cell::RefCell::new((0u32, [0u32; 256])));
        let regs = video.clone();
        let mut disk = memory.device.take().unwrap();
        memory.device = Some(WordPort {
            trace: None,
            transfer: Box::new(move |addr, store| {
                match (addr, store) {
                    (pc::DVI_COLOR, Some(v)) => {
                        regs.borrow_mut().1[(v >> 24) as usize] = v | 0xff00_0000
                    }
                    (pc::DVI_MODE, Some(v)) => regs.borrow_mut().0 = v,
                    _ => return disk.access(addr, store),
                }
                Ok(0)
            }),
        });
        Some(video)
    } else {
        None
    };
    let trap = core.run(&mut memory, u64::MAX)?;
    let word = |at| memory.read(at as u32, 32);
    let end = u64::from(word(STEPS_LO)) | (u64::from(word(STEPS_HI)) << 32);
    if trap.cause != rv32::Cause::Breakpoint || word(STATUS) != 3 || end != limit {
        let len = (word(OUTPUT_LEN) as usize).min(OUTPUT_BYTES);
        return Err(format!(
            "unexpected board stop at step {end}: {trap:?} {}",
            String::from_utf8_lossy(&memory.ram[OUTPUT..OUTPUT + len])
        ));
    }
    let ptr = word(BOARD_FRAME) as usize;
    let width = word(BOARD_FRAME + 4);
    let height = word(BOARD_FRAME + 8);
    let bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .filter(|&n| {
            n != 0
                && if NANO {
                    ptr == GUEST && n <= memory.ram.len() - GUEST
                } else {
                    ptr >= HEAP && n <= STACK_FLOOR.saturating_sub(ptr)
                }
        })
        .ok_or("invalid board frame")?;
    let write = |name, data: &[u8]| fs::write(out.join(name), data).map_err(|e| e.to_string());
    let mut frame = [width.to_le_bytes(), height.to_le_bytes()].concat();
    frame.extend_from_slice(&memory.ram[ptr..ptr + bytes]);
    #[cfg(feature = "tang-nano20k")]
    if let Some(display) = display {
        let (mode, palette) = &*display.borrow();
        if *mode != 0 {
            let base = VIDEO + (mode >> 16) as usize * 32;
            let end = base + bytes / 4;
            if ((mode & 63) * 32, mode >> 6 & 1023) != (width, height)
                || width > 1024
                || height > 768
                || end > GUEST
                || !memory.ram[base..end]
                    .iter()
                    .zip(frame[8..].chunks_exact(4))
                    .all(|(&i, p)| palette[i as usize].to_le_bytes() == p)
            {
                return Err("Nano scanout differs from the rendered frame".into());
            }
            println!("matched DVI scanout at {base:#x}, {width}x{height}");
        } else {
            println!("DVI blank, unsupported video mode");
        }
    }
    write("frame.bin", &frame)?;
    write("config.bin", &memory.ram[CONFIG..CONFIG + 1024])?;
    write("retired", format!("{}\n", core.retired_steps).as_bytes())?;
    #[cfg(feature = "r86chip-iss-xnext")]
    if let Some(stats) = &core.xnext_stats {
        println!("{stats}");
    }
    println!(
        "board ISS steps={end} retired={} frame={width}x{height}",
        core.retired_steps
    );
    Ok(())
}

fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

/// Qualify the optional 2:1 LCD scanout against the host's visible rows.
/// A different pitch, format or panned window needs a different scanout.
fn direct_scanout(ram: &[u8], reference: &Machine) -> bool {
    let mode = reference.vga().mode_info();
    if mode.mode != r86::devices::RenderMode::Vbe
        || (mode.width, mode.height, mode.bpp, mode.stride) != (640, 340, 16, 1280)
    {
        return false;
    }
    let rows = reference.vga().graphics_rows().unwrap();
    let (pixels, _, _) = rows.span(0..mode.height);
    pixels.len() == 340 * 1280 && pixels == &ram[VIDEO..VIDEO + pixels.len()]
}

/// A reset window starts at step zero. A later window starts just after
/// a comparison ECALL with no generated code on the native call stack.
struct Sample {
    start: u64,
    target: u64,
    image: Memory,
    panel: bool,
}

impl Sample {
    fn begin(
        memory: &mut Memory,
        core: &rv32::Core,
        reference: &Machine,
        start: u64,
        limit: u64,
    ) -> Result<Self, String> {
        let steps = (limit - start).min(128 * 4096) as u32;
        let mut image = Memory::new(0);
        image.ram = memory.ram.clone();
        if start != 0 {
            image.write(REPLAY as u32, &(core.pc + 4).to_le_bytes())?;
            for reg in 1..31 {
                image.write((REPLAY + 4 * reg) as u32, &core.x[reg].to_le_bytes())?;
            }
        }
        image.write(REPLAY_STEPS as u32, &steps.to_le_bytes())?;
        memory.device.as_mut().unwrap().trace = Some(Vec::new());
        Ok(Self {
            start,
            target: start + u64::from(steps),
            image,
            panel: direct_scanout(&memory.ram, reference),
        })
    }

    fn verify(self, out: &Path, live: &mut Memory, reference: &Machine) -> Result<(), String> {
        use std::io::{BufWriter, Seek, SeekFrom, Write};

        let mut image = self.image;
        let start = self.start;
        let dir = out.join(format!("rtl-{start}"));
        fs::create_dir(&dir).map_err(|e| e.to_string())?;
        let mut file = fs::File::create(dir.join("window.ram")).map_err(|e| e.to_string())?;
        for chunk in image.ram.chunks(65536) {
            if chunk.iter().any(|&b| b != 0) {
                file.write_all(chunk).map_err(|e| e.to_string())?;
            } else {
                file.seek(SeekFrom::Current(chunk.len() as i64))
                    .map_err(|e| e.to_string())?;
            }
        }
        let native_bytes = image.ram.len();
        file.set_len(native_bytes as u64)
            .map_err(|e| e.to_string())?;
        let read = |ram: &[u8], at| u64::from_le_bytes(ram[at..at + 8].try_into().unwrap());
        let previous = read(&image.ram, X86_COMPLETED);
        let translated = read(&image.ram, JIT_NATIVE);
        let words = live.device.as_mut().unwrap().trace.take().unwrap();
        let io_words = words.len();
        let mut input = words.into_iter();
        image.device = Some(WordPort {
            trace: Some(Vec::new()),
            transfer: Box::new(move |address, store| {
                let pair = input.next().ok_or("unexpected replay I/O")?;
                let data = (pair >> 32) as u32;
                if pair as u32 != (address | u32::from(store.is_some()))
                    || store.is_some_and(|x| x != data)
                {
                    return Err(format!("replay I/O diverged after {start} at {address:#x}"));
                }
                Ok(data)
            }),
        });
        let mut replay = pc_core(0x1000);
        let trap = replay.run(&mut image, 2_000_000_000)?;
        if trap.cause != rv32::Cause::Breakpoint || image.read(STATUS as u32, 32) != 4 {
            return Err(format!("unexpected replay stop after {start}: {trap:?}"));
        }
        let actual = image.device.take().unwrap().trace.unwrap();
        let end = reference.step_count();
        let state = core::array::from_fn(|i| image.read((REPLAY_END + 4 * i) as u32, 32));
        let guest = &image.ram[GUEST..];
        if actual.len() != io_words
            || read(&image.ram, STEPS_LO) != end
            || state != boundary(end, reference.cpu())
            || guest != reference.ram()
            || image.ram[VIDEO..] != live.ram[VIDEO..]
        {
            return Err(format!("replay diverged at step {end} after {start}"));
        }
        let mut events =
            BufWriter::new(fs::File::create(dir.join("window.io")).map_err(|e| e.to_string())?);
        for pair in actual {
            events
                .write_all(&pair.to_le_bytes())
                .map_err(|e| e.to_string())?;
        }
        events.flush().map_err(|e| e.to_string())?;
        let completed = read(&image.ram, X86_COMPLETED) - previous;
        let native = read(&image.ram, JIT_NATIVE) - translated;
        let retired = replay.retired_steps;
        let pc = trap.pc;
        let panel = self.panel && direct_scanout(&image.ram, reference);
        let ram = hash(&image.ram);
        let guest = hash(guest);
        // Publish the reference last, only after the uninterrupted firmware
        // and the independent PC have both checked this endpoint.
        let report = format!(
            r#"{{"panel":{panel},"native_bytes":{native_bytes},"guest_base":{GUEST},"config":{CONFIG},"heap":{HEAP},"video":{VIDEO},"start":{start},"x86_steps":{end},"x86_completed":{completed},"jit_native_steps":{native},"retired_native":{retired},"pc":{pc},"io_words":{io_words},"ram_fnv64":"{ram:016x}","guest_ram_fnv64":"{guest:016x}"}}"#
        );
        fs::write(dir.join("iss-run.json"), report).map_err(|e| e.to_string())?;
        println!(
            "matched replay {start}..{end} completed={completed} native={native} retired={retired} io_words={io_words}"
        );
        Ok(())
    }
}

/// Encode PS/2 events for the loader. The host applies the original
/// schedule independently. Each mouse packet carries all three buttons.
fn inputs(schedule: &super::ReplaySchedule, limit: u64) -> Result<Vec<u8>, String> {
    let mut buttons = r86::devices::Ps2ButtonState::default();
    let mut input = Vec::new();
    for event in &schedule.events {
        if event.step >= limit {
            return Err("input must precede the final step".into());
        }
        input.extend_from_slice(&event.step.to_le_bytes());
        let line = &event.line;
        match super::json_string(line, "cmd")?.as_deref() {
            Some("send-scancodes") => {
                let hex = super::json_string(line, "hex")?.ok_or("missing set-2 data")?;
                let bytes = super::parse_hex_bytes(&hex)?;
                if bytes.is_empty() {
                    return Err("empty set-2 input".into());
                }
                input.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                input.extend_from_slice(&bytes);
            }
            Some(cmd @ ("mouse-move" | "mouse-button")) => {
                let (x, y) = super::replay_mouse(cmd, line, &mut buttons)?;
                input.extend_from_slice(&0u32.to_le_bytes());
                input.extend_from_slice(&x.to_le_bytes());
                input.extend_from_slice(&y.to_le_bytes());
                input.push(
                    buttons.left as u8 | (buttons.right as u8) << 1 | (buttons.middle as u8) << 2,
                );
            }
            _ => return Err("chip replay requires PS/2 scancodes or mouse events".into()),
        }
        if input.len() > OUTPUT - INPUT - 4 {
            return Err("PC input exceeds loader space".into());
        }
    }
    Ok(input)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let [elf, flag, hdd, disk, steps, count, out, options @ ..] = args else {
        return Err("r86chip FIRMWARE.elf --hdd-frozen --hdd DISK --steps N (NEW_OUTPUT_DIR [--board-iss] | --board-stdio) [--ram-mib N] [--rtl-at START,...] [--replay FILE] [--clock-ticks-per-step N] [--no-cdrom] [--dvi]".into());
    };
    let (mut starts, mut replay, mut mib) = (None, None, None);
    let (mut ticks, mut no_cdrom) = (0, false);
    let mut board_reference = false;
    let mut dvi = false;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        if option == "--board-iss" && !board_reference && out != "--board-stdio" {
            board_reference = true;
            continue;
        }
        if option == "--no-cdrom" && !no_cdrom {
            no_cdrom = true;
            continue;
        }
        if option == "--dvi" && !dvi {
            dvi = true;
            continue;
        }
        let value = options
            .next()
            .ok_or_else(|| format!("missing value for {option}"))?;
        match option.as_str() {
            "--ram-mib" if mib.is_none() => {
                mib = Some(value.parse::<usize>().map_err(|_| "invalid --ram-mib")?);
            }
            "--rtl-at" if starts.is_none() => starts = Some(value),
            "--replay" if replay.is_none() => replay = Some(value.as_str()),
            "--clock-ticks-per-step" if cfg!(feature = "clock-rate") && ticks == 0 => {
                ticks = value
                    .parse::<std::num::NonZeroU32>()
                    .map_err(|_| "invalid --clock-ticks-per-step")?
                    .get();
            }
            _ => return Err(format!("bad PC option {option}")),
        }
    }
    if flag != "--hdd-frozen" || hdd != "--hdd" || steps != "--steps" {
        return Err("chip PC requires --hdd-frozen --hdd DISK --steps N".into());
    }
    let native_bytes = mib
        .unwrap_or(if NANO { 8 } else { 32 })
        .checked_mul(1 << 20)
        .filter(|&bytes| bytes > GUEST && bytes <= GUEST + MAX_GUEST_BYTES)
        .ok_or(if NANO {
            "--ram-mib must provide 5..8 MiB total Nano RAM"
        } else {
            "--ram-mib must provide 9..136 MiB total PC RAM"
        })?;
    let guest_bytes = native_bytes - GUEST;
    let limit = count
        .parse::<u64>()
        .ok()
        .filter(|&n| n > 0)
        .ok_or("invalid step limit")?;
    let mut replay = super::ReplaySchedule::load(replay)?;
    let input = inputs(&replay, limit)?;
    let mut windows = std::collections::BTreeSet::new();
    if let Some(starts) = starts {
        for start in starts.split(',') {
            let step = start.parse::<u64>().map_err(|_| "invalid --rtl-at step")?;
            if step % pc::WINDOW != 0 || step.saturating_add(4096) > limit {
                return Err(
                    "--rtl-at requires 10M boundaries with at least one further 4096-step slice"
                        .into(),
                );
            }
            windows.insert(step);
        }
    }
    let board = board_reference || out == "--board-stdio";
    if dvi && !(NANO && board) {
        return Err("--dvi requires Nano --board-iss or --board-stdio".into());
    }
    if board && (!windows.is_empty() || native_bytes > 32 << 20) {
        return Err("Tang board requires at most 32 MiB and no --rtl-at".into());
    }
    let drive = frozen(disk)?;
    let sectors = u32::try_from(drive.sectors()).map_err(|_| "disk exceeds native LBA range")?;
    let mut memory = Memory::new(native_bytes);
    memory.ram[STACK_FLOOR..STACK_TOP].fill(0xa5);
    let mut core = pc_core(rv32::load_elf(
        &fs::read(elf).map_err(|e| e.to_string())?,
        &mut memory,
    )?);
    let flags = WORKLOAD_PC
        | if dvi { WORKLOAD_DVI } else { 0 }
        | if NANO { 0 } else { WORKLOAD_JIT }
        | if no_cdrom { WORKLOAD_NO_CDROM } else { 0 }
        | if board {
            WORKLOAD_BOARD
        } else {
            WORKLOAD_JIT_HISTOGRAM | WORKLOAD_BOUNDARIES
        };
    for (i, n) in [
        MAGIC,
        1,
        sectors,
        ticks,
        guest_bytes as u32,
        limit as u32,
        (limit >> 32) as u32,
        flags,
    ]
    .into_iter()
    .enumerate()
    {
        memory.write((CONFIG + 4 * i) as u32, &n.to_le_bytes())?;
    }
    memory.write(INPUT as u32, &(input.len() as u32).to_le_bytes())?;
    memory.write((INPUT + 4) as u32, &input)?;
    if board {
        if core.pc != 0x1000 {
            return Err("board reset vector must be 0x1000".into());
        }
        if !board_reference {
            return board_stdio(&memory.ram, drive).map_err(|e| e.to_string());
        }
    }
    let mut pending: Option<Sample> = None;
    let out = Path::new(out);
    fs::create_dir(out).map_err(|e| format!("create output directory: {e}"))?;
    if board_reference {
        return board_iss(core, memory, drive, out, limit);
    }
    let mut reference = Machine::new_firmware(guest_bytes, FirmwareDisplay::Vga)?;
    pc::boot(&mut reference, frozen(disk)?, ticks, no_cdrom);
    memory.device = Some(disk_port(drive, None));
    if windows.remove(&0) {
        pending = Some(Sample::begin(&mut memory, &core, &reference, 0, limit)?);
    }
    let mut frame = false;
    let mut previous = [0; 9];
    let mut last = 0;
    let mut observations = 0u64;
    loop {
        let trap = core.run(&mut memory, 100_000_000)?;
        if core.retired_steps - last > 2_000_000_000 {
            return Err(format!(
                "no PC observation after step {} at {:#x}",
                reference.step_count(),
                trap.pc
            ));
        }
        match trap.cause {
            rv32::Cause::StepLimit => continue,
            rv32::Cause::Ecall if core.x[17] == pc::CALL => (),
            rv32::Cause::Breakpoint if frame && memory.read(STATUS as u32, 32) == 3 => break,
            _ => {
                let bytes = (memory.read(OUTPUT_LEN as u32, 32) as usize).min(OUTPUT_BYTES);
                return Err(format!(
                    "unexpected chip trap {trap:?}: {}",
                    String::from_utf8_lossy(&memory.ram[OUTPUT..OUTPUT + bytes])
                ));
            }
        }
        let operation = core.x[10];
        let sector = core.x[11];
        let address = core.x[12] as usize;
        let len = core.x[13] as usize;
        let end = address
            .checked_add(len)
            .filter(|&n| n <= memory.ram.len())
            .ok_or("bad ECALL buffer")?;
        let bytes = &mut memory.ram[address..end];
        match operation {
            pc::COMPARE if !frame && reference.step_count() < limit => {
                replay.apply_due(&mut reference)?;
                pc::slice(&mut reference, replay.next_step().unwrap_or(limit));
                let step = reference.step_count();
                let state = boundary(step, reference.cpu());
                if len != size_of_val(&state)
                    || bytes
                        .chunks_exact(4)
                        .zip(state)
                        .any(|(a, b)| a != b.to_le_bytes())
                {
                    return Err(format!(
                        "PC mismatch at step {step}: expected {state:08x?}, got {:08x?}",
                        bytes
                            .chunks_exact(4)
                            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                            .collect::<Vec<_>>()
                    ));
                }
                observations += 1;
                if pending.as_ref().is_some_and(|sample| step >= sample.target) {
                    pending
                        .take()
                        .unwrap()
                        .verify(out, &mut memory, &reference)?;
                }
                last = core.retired_steps;
                if step % pc::WINDOW != 0 && step != limit {
                    core.pc += 4;
                    continue;
                }
                let ram = &memory.ram[GUEST..];
                if reference.ram() != ram {
                    let at = reference
                        .ram()
                        .iter()
                        .zip(ram)
                        .position(|(a, b)| a != b)
                        .unwrap();
                    return Err(format!(
                        "RAM mismatch at step {step} byte {at:#x}: expected {:02x}, got {:02x}",
                        reference.ram()[at],
                        ram[at]
                    ));
                }
                if windows.remove(&step) {
                    pending = Some(Sample::begin(&mut memory, &core, &reference, step, limit)?);
                }
                let read = |at| u64::from_le_bytes(memory.ram[at..at + 8].try_into().unwrap());
                let now = [
                    core.retired_steps,
                    read(X86_COMPLETED),
                    read(JIT_NATIVE),
                    read(JIT_USER),
                    read(JIT_BLOCKS),
                    read(JIT_INVOKES),
                    read(JIT_INVALIDATIONS),
                    core.fences,
                    read(JIT_CLEARS),
                ];
                let [
                    words,
                    completed,
                    native,
                    user,
                    blocks,
                    calls,
                    writes,
                    fences,
                    clears,
                ] = core::array::from_fn(|n| now[n] - previous[n]);
                previous = now;
                println!(
                    "matched step={step} eip={:08x} tsc={} words={words} completed={completed} native={native} user={user} blocks={blocks} calls={calls} invalidations={writes} fences={fences} clears={clears} words/x86={:.2}",
                    state[4],
                    reference.cpu().tsc(),
                    words as f64 / completed.max(1) as f64
                );
                fs::write(
                    out.join(format!("{step}.hist")),
                    &memory.ram[BOUNDARIES..BOUNDARIES + JIT_HIST_BYTES],
                )
                .map_err(|e| e.to_string())?;
            }
            pc::FRAME if reference.step_count() == limit && !frame => {
                let mode = reference.vga().mode_info();
                let mut pixels = vec![0; mode.width as usize * mode.height as usize * 4];
                reference
                    .vga()
                    .render_rgba(&mut pixels)
                    .ok_or("no host frame")?;
                if sector != u32::from(mode.width) || bytes != pixels {
                    return Err("VGA frame mismatch".into());
                }
                let mut data = [
                    u32::from(mode.width).to_le_bytes(),
                    u32::from(mode.height).to_le_bytes(),
                ]
                .concat();
                data.extend_from_slice(bytes);
                fs::write(out.join("frame.bin"), data).map_err(|e| e.to_string())?;
                frame = true;
            }
            _ => return Err(format!("invalid chip ECALL {operation}")),
        }
        core.pc += 4;
    }
    replay.ensure_finished()?;
    if pending.is_some() || !windows.is_empty() {
        return Err("incomplete cold replay verification".into());
    }
    let untouched = memory.ram[STACK_FLOOR..STACK_TOP]
        .iter()
        .take_while(|&&x| x == 0xa5)
        .count();
    if untouched < 4096 {
        return Err("chip stack reached the heap guard".into());
    }
    let stack_used = STACK_TOP - STACK_FLOOR - untouched;
    let heap_peak = memory.read(HEAP_PEAK as u32, 32);
    println!(
        "native_bytes={native_bytes} guest_bytes={guest_bytes} heap_peak={heap_peak}/{HEAP_BYTES} stack_touched={stack_used}"
    );
    println!("PASS {limit} steps, {observations} CPU observations, RAM and final frame match");
    Ok(())
}
