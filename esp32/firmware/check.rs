//! Bare-metal runner for the RV32 JIT's differential tests: QEMU's `virt`
//! machine, or an ESP32 port that provides the same two code hooks.
//! `esp32/check.sh` builds and runs it. A failed test panics and stops.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

#[cfg(target_os = "none")]
#[path = "platform.rs"]
mod abi;
#[cfg(target_os = "none")]
#[path = "../../r86chip/firmware/machine_heap.rs"]
mod heap;

#[cfg(target_os = "none")]
mod runner {
    use crate::abi::{Console, finish};
    use core::fmt::Write;

    /// No test attaches a disk.
    #[unsafe(no_mangle)]
    extern "C" fn r86_disk_io(_: u32, _: u32, _: u32, _: *mut u8, _: usize) -> i32 {
        -1
    }

    #[unsafe(no_mangle)]
    extern "C" fn firmware_main() -> ! {
        let tests = r86::x86::jit::rv32::tests::ALL;
        for (name, test) in tests {
            let _ = write!(Console, "{name} ... ");
            test();
            let _ = writeln!(Console, "ok");
        }
        let _ = writeln!(Console, "{} tests passed", tests.len());
        finish(true)
    }
}

#[cfg(not(target_os = "none"))]
fn main() {
    eprintln!("r86-rv32-check is bare-metal firmware; see esp32/check.sh");
    std::process::exit(1);
}
