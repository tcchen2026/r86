//! Frozen PC benchmark for r86-run. The host interpreter independently boots
//! the same inputs and compares observations. It never supplies CPU state to
//! the ISS. The only host I/O visible to the RV32 firmware is disk sectors.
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
use std::{fs, path::Path};

fn frozen(path: &str) -> Result<Disk, String> {
    Disk::open(path, false)
        .map(Disk::frozen)
        .map_err(|e| e.to_string())
}

/// The same native word stream drives the live frozen disk and the RTL
/// check. Only the live machine owns the disk. A window collects transfers
/// until the uninterrupted run reaches the chosen observation.
fn disk_port(mut disk: Disk) -> WordPort {
    let mut bytes = [0u8; SECTOR_SIZE];
    let mut at = SECTOR_SIZE;
    let mut writing = None;
    WordPort {
        trace: None,
        transfer: Box::new(move |addr, store| {
            if at == SECTOR_SIZE {
                match (addr, store) {
                    (pc::READ, Some(lba)) => {
                        disk.read(u64::from(lba), &mut bytes)
                            .map_err(|e| e.to_string())?;
                        writing = None;
                    }
                    (pc::WRITE, Some(lba)) => writing = Some(u64::from(lba)),
                    (pc::FLUSH, Some(0)) => {
                        return disk.flush().map(|()| 0).map_err(|e| e.to_string());
                    }
                    _ => return Err(format!("invalid disk command {addr:#x} {store:?}")),
                }
                at = 0;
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

fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

/// A reset window starts at step zero. A later window starts just after
/// a comparison ECALL with no generated code on the native call stack.
struct Sample {
    start: u64,
    target: u64,
    image: Memory,
}

impl Sample {
    fn begin(
        memory: &mut Memory,
        core: &rv32::Core,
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
        file.set_len(NATIVE_BYTES as u64)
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
        let mut replay = rv32::Core::new(0x1000);
        let trap = replay.run(&mut image, 2_000_000_000)?;
        if trap.cause != rv32::Cause::Breakpoint || image.read(STATUS as u32, 32) != 4 {
            return Err(format!("unexpected replay stop after {start}: {trap:?}"));
        }
        let actual = image.device.take().unwrap().trace.unwrap();
        let end = reference.step_count();
        let state = core::array::from_fn(|i| image.read((REPLAY_END + 4 * i) as u32, 32));
        let guest = &image.ram[GUEST..GUEST + GUEST_BYTES];
        if actual.len() != io_words
            || read(&image.ram, STEPS_LO) != end
            || state != boundary(end, reference.cpu())
            || guest != reference.ram()
            || guest != &live.ram[GUEST..GUEST + GUEST_BYTES]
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
        let ram = hash(&image.ram);
        let guest = hash(guest);
        // Publish the reference last, only after the uninterrupted firmware
        // and the independent PC have both checked this endpoint.
        let report = format!(
            r#"{{"start":{start},"x86_steps":{end},"x86_completed":{completed},"jit_native_steps":{native},"retired_native":{retired},"pc":{pc},"io_words":{io_words},"ram_fnv64":"{ram:016x}","guest_ram_fnv64":"{guest:016x}"}}"#
        );
        fs::write(dir.join("iss-run.json"), report).map_err(|e| e.to_string())?;
        println!(
            "matched replay {start}..{end} completed={completed} native={native} retired={retired} io_words={io_words}"
        );
        Ok(())
    }
}

/// Compile the raw set-2 subset of r86-run replay into the loader area.
/// The host oracle still applies the original events through ReplaySchedule.
fn keys(schedule: &super::ReplaySchedule, limit: u64) -> Result<Vec<u8>, String> {
    let mut input = Vec::new();
    for event in &schedule.events {
        if event.step >= limit
            || super::json_string(&event.line, "cmd")?.as_deref() != Some("send-scancodes")
        {
            return Err("chip replay expects set-2 key events before the final step".into());
        }
        let hex = super::json_string(&event.line, "hex")?.ok_or("missing set-2 data")?;
        let bytes = super::parse_hex_bytes(&hex)?;
        if bytes.is_empty() || input.len() + 12 + bytes.len() > OUTPUT - KEY_INPUT - 4 {
            return Err("invalid chip key input size".into());
        }
        input.extend_from_slice(&event.step.to_le_bytes());
        input.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        input.extend_from_slice(&bytes);
    }
    Ok(input)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let [elf, flag, hdd, disk, steps, count, out, options @ ..] = args else {
        return Err("r86chip FIRMWARE.elf --hdd-frozen --hdd DISK --steps N NEW_OUTPUT_DIR [--rtl-at START,...] [--replay KEYS]".into());
    };
    let (mut starts, mut replay) = (None, None);
    for pair in options.chunks(2) {
        match pair {
            [option, value] if option == "--rtl-at" && starts.is_none() => starts = Some(value),
            [option, value] if option == "--replay" && replay.is_none() => {
                replay = Some(value.as_str())
            }
            _ => return Err(format!("bad PC option {pair:?}")),
        }
    }
    if flag != "--hdd-frozen" || hdd != "--hdd" || steps != "--steps" {
        return Err("chip PC requires --hdd-frozen --hdd DISK --steps N".into());
    }
    let limit = count
        .parse::<u64>()
        .ok()
        .filter(|&n| n > 0)
        .ok_or("invalid step limit")?;
    let mut replay = super::ReplaySchedule::load(replay)?;
    let input = keys(&replay, limit)?;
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
    let mut pending: Option<Sample> = None;
    let out = Path::new(out);
    fs::create_dir(out).map_err(|e| format!("create output directory: {e}"))?;
    let drive = frozen(disk)?;
    let sectors = u32::try_from(drive.sectors()).map_err(|_| "disk exceeds native LBA range")?;
    let mut reference = Machine::new_firmware(GUEST_BYTES, FirmwareDisplay::Vga)?;
    pc::boot(&mut reference, frozen(disk)?);
    let mut memory = Memory::new(NATIVE_BYTES);
    let mut core = rv32::Core::new(rv32::load_elf(
        &fs::read(elf).map_err(|e| e.to_string())?,
        &mut memory,
    )?);
    let flags = WORKLOAD_PC | WORKLOAD_JIT | WORKLOAD_JIT_HISTOGRAM | WORKLOAD_BOUNDARIES;
    for (i, n) in [
        MAGIC,
        1,
        sectors,
        0,
        GUEST_BYTES as u32,
        limit as u32,
        (limit >> 32) as u32,
        flags,
    ]
    .into_iter()
    .enumerate()
    {
        memory.write((CONFIG + 4 * i) as u32, &n.to_le_bytes())?;
    }
    memory.write(KEY_INPUT as u32, &(input.len() as u32).to_le_bytes())?;
    memory.write((KEY_INPUT + 4) as u32, &input)?;
    memory.device = Some(disk_port(drive));
    if windows.remove(&0) {
        pending = Some(Sample::begin(&mut memory, &core, 0, limit)?);
    }
    let mut frame = false;
    let mut previous = [0; 8];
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
                let ram = &memory.ram[GUEST..GUEST + GUEST_BYTES];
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
                    pending = Some(Sample::begin(&mut memory, &core, step, limit)?);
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
                ] = core::array::from_fn(|n| now[n] - previous[n]);
                previous = now;
                println!(
                    "matched step={step} eip={:08x} tsc={} words={words} completed={completed} native={native} user={user} blocks={blocks} calls={calls} invalidations={writes} fences={fences} words/x86={:.2}",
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
    println!("PASS {limit} steps, {observations} CPU observations, RAM and final frame match");
    Ok(())
}
