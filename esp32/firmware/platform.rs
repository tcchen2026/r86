//! QEMU `virt` (RV32): memory map, UART, exit, traps and the JIT's code hooks.
use core::{
    arch::{asm, global_asm},
    fmt::Write,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

global_asm!(include_str!("entry.S"));

// `qemu.ld` keeps the program and stack in the first 32 MiB of RAM.
pub const HEAP: usize = 0x8200_0000;
pub const HEAP_BYTES: usize = 64 << 20;
const CODE: usize = 0x8600_0000;
const CODE_BYTES: usize = 4 << 20;
/// Bytes per code arena. Arenas are never returned: the region is handed out
/// in turn, and a test holds only a few at once.
static ARENA: AtomicUsize = AtomicUsize::new(1 << 16);

pub struct Console;
impl Write for Console {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        for byte in text.bytes() {
            // SAFETY: the 16550 transmit register.
            unsafe { (0x1000_0000 as *mut u8).write_volatile(byte) };
        }
        Ok(())
    }
}

pub fn finish(pass: bool) -> ! {
    // SAFETY: the test device; 0x3333 exits QEMU with status 1.
    unsafe { (0x10_0000 as *mut u32).write_volatile(if pass { 0x5555 } else { 0x1_3333 }) };
    loop {}
}

#[allow(dead_code)]
pub fn set_arena_bytes(bytes: usize) {
    assert!(bytes <= CODE_BYTES);
    ARENA.store(bytes, Relaxed);
}

/// The JIT's code memory, for reuse once no engine exists.
///
/// # Safety
/// The engine that took the region must have been dropped.
#[allow(dead_code)]
pub unsafe fn code_memory() -> &'static mut [u8] {
    // SAFETY: the region is reserved and, per the contract, unused.
    unsafe { core::slice::from_raw_parts_mut(CODE as *mut u8, CODE_BYTES) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn r86_rv32_code_region(bytes: *mut usize) -> *mut u8 {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let arena = ARENA.load(Relaxed);
    let next = NEXT.load(Relaxed);
    NEXT.store((next + arena) % CODE_BYTES, Relaxed);
    // SAFETY: the caller passes a valid pointer; the region is reserved.
    unsafe { *bytes = arena };
    (CODE + next) as *mut u8
}

#[unsafe(no_mangle)]
unsafe extern "C" fn r86_rv32_code_publish(_start: *const u8, _bytes: usize) {
    // SAFETY: orders fetches after the code writes on this hart.
    unsafe { asm!("fence.i") };
}

#[unsafe(no_mangle)]
extern "C" fn firmware_trap(cause: usize, pc: usize, value: usize) -> ! {
    let _ = writeln!(
        Console,
        "\ntrap: cause {cause:#x} pc {pc:#x} value {value:#x}"
    );
    finish(false)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let _ = writeln!(Console, "\n{info}");
    finish(false)
}
