//! The PC of `pc.rs` on QEMU's RV32 `virt` machine; see `esp32/machine.sh`.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

#[cfg(target_os = "none")]
#[path = "platform.rs"]
mod abi;
#[cfg(target_os = "none")]
#[path = "../../r86chip/firmware/machine_heap.rs"]
mod heap;
#[cfg(target_os = "none")]
#[path = "semihost.rs"]
mod host;
#[cfg(target_os = "none")]
mod pc;

#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
extern "C" fn firmware_main() -> ! {
    pc::run(|_, _| {})
}

#[cfg(not(target_os = "none"))]
fn main() {
    eprintln!("r86-rv32-machine is bare-metal firmware; see esp32/machine.sh");
    std::process::exit(1);
}
