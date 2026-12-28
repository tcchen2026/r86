//! Files and the cost counter of the QEMU machine, through semihosting.
extern crate alloc;
use alloc::{string::String, vec};
use core::{
    arch::asm,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};
use r86::disk::{Disk, SECTOR_SIZE};

pub const GUEST: usize = 0x8800_0000;

pub fn guest_max_mib() -> usize {
    64
}

const SYS_OPEN: usize = 0x01;
const SYS_WRITE: usize = 0x05;
const SYS_READ: usize = 0x06;
const SYS_SEEK: usize = 0x0a;
const SYS_FLEN: usize = 0x0c;
static DISK: AtomicUsize = AtomicUsize::new(usize::MAX);

fn semihost(operation: usize, block: &[usize]) -> usize {
    let mut result = operation;
    // SAFETY: the host reads `block` and writes only the buffers it names.
    // The three instructions must be uncompressed and on one page.
    unsafe {
        asm!(
            ".balign 16", ".option push", ".option norvc",
            "slli x0, x0, 0x1f", "ebreak", "srai x0, x0, 7", ".option pop",
            inout("a0") result, in("a1") block.as_ptr()
        )
    };
    result
}

/// `name` is NUL-terminated; mode 1 reads and mode 5 writes binary files.
fn open(name: &[u8], mode: usize) -> Option<usize> {
    let handle = semihost(SYS_OPEN, &[name.as_ptr() as usize, mode, name.len() - 1]);
    (handle != usize::MAX).then_some(handle)
}

pub fn text(name: &[u8]) -> Option<String> {
    let handle = open(name, 1)?;
    let mut bytes = vec![0; semihost(SYS_FLEN, &[handle])];
    let left = semihost(
        SYS_READ,
        &[handle, bytes.as_mut_ptr() as usize, bytes.len()],
    );
    assert_eq!(left, 0, "short read");
    Some(String::from_utf8(bytes).unwrap())
}

pub fn disk() -> Disk {
    let disk = open(b"disk.img\0", 1).expect("disk.img");
    DISK.store(disk, Relaxed);
    let sectors = (semihost(SYS_FLEN, &[disk]) / SECTOR_SIZE) as u64;
    Disk::platform(0, sectors, false).unwrap().frozen()
}

pub fn save(name: &[u8], emit: impl FnOnce(&mut dyn FnMut(&[u8]))) {
    let file = open(name, 5).expect("output file");
    emit(&mut |part| {
        let left = semihost(SYS_WRITE, &[file, part.as_ptr() as usize, part.len()]);
        assert_eq!(left, 0, "short write");
    });
}

/// The image is opened read-only; `Disk::frozen` keeps guest writes in RAM.
#[unsafe(no_mangle)]
extern "C" fn r86_disk_io(
    drive: u32,
    operation: u32,
    sector: u32,
    bytes: *mut u8,
    len: usize,
) -> i32 {
    let handle = DISK.load(Relaxed);
    let ok = match (drive, operation) {
        (0, 0) => {
            semihost(SYS_SEEK, &[handle, sector as usize * SECTOR_SIZE]) == 0
                && semihost(SYS_READ, &[handle, bytes as usize, len]) == 0
        }
        (0, 2) => true,
        _ => false,
    };
    if ok { 0 } else { -1 }
}

/// Retired instructions; exact under `-icount shift=0`.
pub fn counter() -> u64 {
    loop {
        let (high, low, again): (u32, u32, u32);
        // SAFETY: reads the counter's two halves.
        unsafe {
            asm!("csrr {0}, minstreth", "csrr {1}, minstret", "csrr {2}, minstreth",
                out(reg) high, out(reg) low, out(reg) again)
        };
        if high == again {
            return u64::from(high) << 32 | u64::from(low);
        }
    }
}
