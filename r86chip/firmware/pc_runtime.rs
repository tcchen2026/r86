//! PC firmware. Disk traffic uses native word I/O. Only the uninterrupted
//! ISS run takes ECALL traps for the independent host observations.
use super::{finish, get, histogram, put64, *};
extern crate alloc;
use crate::pc;
use r86::disk::{Disk, SECTOR_SIZE};

fn call(operation: u32, sector: u32, bytes: *mut u8, len: usize) {
    // The harness checks all request ranges and stops on any error.
    unsafe {
        asm!("ecall", in("a7") pc::CALL, in("a0") operation, in("a1") sector,
            in("a2") bytes, in("a3") len, lateout("t6") _, options(nostack));
    }
}

#[unsafe(no_mangle)]
extern "C" fn r86_disk_io(
    drive: u32,
    operation: u32,
    sector: u32,
    bytes: *mut u8,
    len: usize,
) -> i32 {
    assert!(drive == 0 && operation <= 2);
    // SAFETY: Disk::platform checks the whole synchronous buffer. A guest
    // transfer can be unaligned, whereas the native I/O port is word-only.
    unsafe {
        if operation == 2 {
            (pc::FLUSH as *mut u32).write_volatile(0);
            return 0;
        }
        let command = if operation == 0 { pc::READ } else { pc::WRITE };
        for n in 0..len / SECTOR_SIZE {
            (command as *mut u32).write_volatile(sector + n as u32);
            for i in (0..SECTOR_SIZE).step_by(4) {
                let dst = bytes.add(n * SECTOR_SIZE + i).cast::<u32>();
                let data = pc::DATA as *mut u32;
                if operation == 0 {
                    dst.write_unaligned(data.read_volatile());
                } else {
                    data.write_volatile(dst.read_unaligned());
                }
            }
        }
    }
    0
}

fn slice(machine: &mut Machine, mut limit: u64, inputs: &mut &[u8]) {
    while !inputs.is_empty() {
        let at = u64::from_le_bytes(inputs[..8].try_into().unwrap());
        if at > machine.step_count() {
            limit = limit.min(at);
            break;
        }
        assert_eq!(at, machine.step_count());
        let count = u32::from_le_bytes(inputs[8..12].try_into().unwrap()) as usize;
        if count == 0 {
            let x = i16::from_le_bytes(inputs[12..14].try_into().unwrap());
            let y = i16::from_le_bytes(inputs[14..16].try_into().unwrap());
            let flags = inputs[16];
            machine.inject_mouse(
                x,
                y,
                r86::devices::Ps2ButtonState {
                    left: flags & 1 != 0,
                    right: flags & 2 != 0,
                    middle: flags & 4 != 0,
                },
            );
            *inputs = &inputs[17..];
        } else {
            machine.inject_scancode_set2(&inputs[12..12 + count]);
            *inputs = &inputs[12 + count..];
        }
    }
    pc::slice(machine, limit);
}

pub fn run(pages: &'static mut [u8], limit: u64) -> ! {
    let mut machine = Machine::new_chip_pc(pages).unwrap();
    let disk = Disk::platform(0, u64::from(get(CONFIG + 8)), true).unwrap();
    pc::boot(&mut machine, disk);
    machine.set_chip_jit_enabled(true).unwrap();
    let len = get(INPUT) as usize;
    assert!(len <= OUTPUT - INPUT - 4);
    // SAFETY: the loader owns this immutable range, disjoint from firmware
    // state and the guest RAM. The cursor survives a cold replay in bank 0.
    let mut inputs = unsafe { core::slice::from_raw_parts((INPUT + 4) as *const u8, len) };
    if get(REPLAY_STEPS) != 0 {
        // A reset window starts at the ELF entry point.
        replay(&mut machine, limit, inputs)
    }
    while machine.step_count() < limit {
        slice(&mut machine, limit, &mut inputs);
        let step = machine.step_count();
        let mut state = boundary(step, machine.cpu());
        if step % pc::WINDOW == 0 || step == limit {
            let stats = machine.chip_jit_stats().unwrap();
            put64(JIT_NATIVE, stats.native_steps);
            put64(JIT_USER, stats.native_user_steps);
            put64(JIT_INVOKES, stats.invocations);
            put64(JIT_BLOCKS, stats.compiled_blocks);
            put64(JIT_INVALIDATIONS, stats.invalidations);
            put64(JIT_CLEARS, stats.cache_clears);
            put(HEAP_PEAK, reusable_heap::high_water() as u32);
            put64(X86_COMPLETED, machine.cpu().chip_counts.completed);
            histogram(&machine);
        }
        call(
            pc::COMPARE,
            0,
            state.as_mut_ptr().cast(),
            size_of_val(&state),
        );
        if get(REPLAY) != 0 {
            machine.chip_cold_resume();
            replay(&mut machine, limit, inputs)
        }
    }
    let mode = machine.vga().mode_info();
    let len = mode.width as usize * mode.height as usize * 4;
    // The final reference frame reuses the translation arena after execution.
    machine.set_chip_jit_enabled(false).unwrap();
    let mut bytes = alloc::vec![0; len];
    machine.vga().render_rgba(&mut bytes).unwrap();
    put(HEAP_PEAK, reusable_heap::high_water() as u32);
    call(pc::FRAME, u32::from(mode.width), bytes.as_mut_ptr(), len);
    finish(3)
}

fn replay(machine: &mut Machine, limit: u64, mut inputs: &[u8]) -> ! {
    // Serial output can shorten a slice. Use the same natural observation
    // at or after the requested step as the uninterrupted reference.
    let target = machine.step_count() + u64::from(get(REPLAY_STEPS));
    while machine.step_count() < target {
        slice(machine, limit, &mut inputs);
    }
    let end = machine.step_count();
    put64(STEPS_LO, end);
    put64(X86_COMPLETED, machine.cpu().chip_counts.completed);
    put64(JIT_NATIVE, machine.chip_jit_stats().unwrap().native_steps);
    for (i, value) in boundary(end, machine.cpu()).into_iter().enumerate() {
        put(REPLAY_END + i * 4, value);
    }
    finish(4)
}
