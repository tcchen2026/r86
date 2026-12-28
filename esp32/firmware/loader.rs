//! Memory map and services of the ESP32 loader (`esp32/loader`).
extern crate alloc;
use alloc::string::String;
use core::{
    arch::global_asm,
    fmt::Write,
    ptr::null,
    sync::atomic::{AtomicPtr, Ordering::Relaxed},
};
use r86::disk::Disk;

#[cfg(feature = "neststation")]
#[path = "neststation.rs"]
mod neststation;

// The linker script starts at 64 KiB. The P4 keeps 896 KiB of resident
// code and data. The SRAM load image occupies the start of the heap
// only until _start copies it, before Rust can allocate.
const PSRAM: usize = if cfg!(feature = "esp32p4") {
    0x4800_0000
} else {
    0x5000_0000
};
pub const HEAP: usize = PSRAM
    + if cfg!(feature = "esp32p4") {
        0x0f_0000
    } else {
        0x1d_0000
    };
pub const GUEST: usize = PSRAM
    + if cfg!(feature = "esp32p4") {
        7 << 20
    } else {
        0x7c_0000
    };
const CODE_BYTES: usize = 2 << 20;
const CODE: usize = GUEST - CODE_BYTES;
pub const HEAP_BYTES: usize = CODE - (640 << 10) - HEAP; // Stack below the arena.

/// `struct host` of `esp32/loader/main/app.c`.
#[repr(C)]
struct Host {
    print: extern "C" fn(*const u8, usize),
    read: extern "C" fn(u32, *mut u8, usize) -> i32,
    save: extern "C" fn(*const u8, *const u8, usize),
    publish: extern "C" fn(*const u8, usize),
    cycles: extern "C" fn() -> u64,
    finish: extern "C" fn(u32) -> !,
    sectors: u32,
    guest_mib: u32,
    /// `run.txt` and `keys.txt`: address and length.
    files: [(*const u8, usize); 2],
    #[cfg(feature = "neststation")]
    micros: extern "C" fn() -> u32,
    #[cfg(feature = "neststation")]
    input: extern "C" fn() -> u32,
    #[cfg(feature = "neststation")]
    ready: extern "C" fn() -> bool,
    #[cfg(feature = "neststation")]
    submit: extern "C" fn(*const (), extern "C" fn(*const (), *mut u16)),
    #[cfg(feature = "neststation")]
    write: Option<extern "C" fn(u32, *const u8, usize) -> i32>,
    #[cfg(feature = "neststation")]
    flush: Option<extern "C" fn() -> i32>,
}

static HOST: AtomicPtr<Host> = AtomicPtr::new(null::<Host>() as *mut Host);

fn host() -> &'static Host {
    // SAFETY: `loader_main` stores the loader's static table before any use.
    unsafe { &*HOST.load(Relaxed) }
}

global_asm!(
    ".section .text.entry, \"ax\", @progbits",
    ".globl _start",
    "_start:",
    "la t0, __bss_start",
    "la t1, __bss_end",
    "1: bgeu t0, t1, 2f",
    "sw zero, 0(t0)",
    "addi t0, t0, 4",
    "j 1b",
    "2: la t0, __fast_load",
    "la t1, __fast_start",
    "la t2, __fast_end",
    "3: lw t3, 0(t0)",
    "sw t3, 0(t1)",
    "addi t0, t0, 4",
    "addi t1, t1, 4",
    "bltu t1, t2, 3b",
    "tail loader_main",
);

// The P4 supports unaligned word loads and stores in both RAM regions.
// Copy one VGA snapshot or small struct without an alignment prologue.
// a0 stays the return value. The two tails touch only the requested bytes.
#[cfg(feature = "neststation")]
global_asm!(
    r#"
    .section .text.memcpy,"ax",@progbits
    .align 2
    .globl memcpy
    .type memcpy,@function
memcpy:
    mv a3,a0
    li t3,16
    bltu a2,t3,2f
1:
    lw t0,0(a1)
    lw t1,4(a1)
    lw t2,8(a1)
    lw a4,12(a1)
    addi a2,a2,-16
    addi a1,a1,16
    sw t0,0(a3)
    sw t1,4(a3)
    sw t2,8(a3)
    sw a4,12(a3)
    addi a3,a3,16
    bgeu a2,t3,1b
2:
    li t3,4
    bltu a2,t3,4f
3:
    lw a4,0(a1)
    addi a2,a2,-4
    addi a1,a1,4
    sw a4,0(a3)
    addi a3,a3,4
    bgeu a2,t3,3b
4:
    beqz a2,6f
5:
    lbu a4,0(a1)
    addi a2,a2,-1
    addi a1,a1,1
    sb a4,0(a3)
    addi a3,a3,1
    bnez a2,5b
6:
    ret
    .size memcpy, .-memcpy
"#
);

#[unsafe(no_mangle)]
extern "C" fn loader_main(host: *const Host) -> ! {
    unsafe extern "C" {
        static __fast_start: u8;
        static __fast_end: u8;
    }
    HOST.store(host as *mut Host, Relaxed);
    // `_start` wrote this code through the data cache.
    let (start, end) = (&raw const __fast_start, &raw const __fast_end);
    (self::host().publish)(start, end as usize - start as usize);
    #[cfg(feature = "neststation")]
    {
        let mut panel = neststation::Panel::default();
        crate::pc::run(|machine, live| panel.poll(machine, live))
    }
    #[cfg(not(feature = "neststation"))]
    crate::pc::run(|_, _| {})
}

pub struct Console;
impl Write for Console {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        (host().print)(text.as_ptr(), text.len());
        Ok(())
    }
}

pub fn finish(pass: bool) -> ! {
    (host().finish)(u32::from(pass))
}

pub fn set_arena_bytes(bytes: usize) {
    assert_eq!(bytes, CODE_BYTES);
}

pub fn text(name: &[u8]) -> Option<String> {
    let (start, len) = host().files[usize::from(name == b"keys.txt\0")];
    // SAFETY: the loader keeps both files for the whole run.
    let bytes = unsafe { core::slice::from_raw_parts(start, len) };
    Some(core::str::from_utf8(bytes).unwrap().into())
}

pub fn disk() -> Disk {
    let sectors = u64::from(host().sectors);
    // Only the standalone loader supplies a writer. Serial live runs stay frozen.
    #[cfg(feature = "neststation")]
    if host().write.is_some() {
        return Disk::platform(0, sectors, true).unwrap();
    }
    Disk::platform(0, sectors, false).unwrap().frozen()
}

/// Sends the frame to the serial port. Guest RAM is too large for it.
pub fn save(name: &[u8], emit: impl FnOnce(&mut dyn FnMut(&[u8]))) {
    if name != b"ram.bin\0" {
        emit(&mut |part| (host().save)(name.as_ptr(), part.as_ptr(), part.len()));
    }
}

/// The most guest RAM that fits, in MiB.
pub fn guest_max_mib() -> usize {
    host().guest_mib as usize
}

/// CPU cycles, without the time spent waiting for the host's disk.
pub fn counter() -> u64 {
    (host().cycles)()
}

#[unsafe(no_mangle)]
extern "C" fn r86_disk_io(drive: u32, operation: u32, sector: u32, at: *mut u8, len: usize) -> i32 {
    match (drive, operation) {
        (0, 0) => (host().read)(sector, at, len),
        #[cfg(feature = "neststation")]
        (0, 1) => host().write.map_or(-1, |write| write(sector, at, len)),
        #[cfg(feature = "neststation")]
        (0, 2) => host().flush.map_or(-1, |flush| flush()),
        _ => -1,
    }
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
    // SAFETY: the caller passes a valid pointer; the region is reserved.
    unsafe { *bytes = CODE_BYTES };
    CODE as *mut u8
}

#[unsafe(no_mangle)]
unsafe extern "C" fn r86_rv32_code_publish(start: *const u8, bytes: usize) {
    (host().publish)(start, bytes);
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let _ = writeln!(Console, "\n{info}");
    finish(false)
}
