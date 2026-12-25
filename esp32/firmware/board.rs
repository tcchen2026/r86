//! The PC of `pc.rs` on an ESP32-S31, or on an ESP32-P4 with the `esp32p4`
//! feature. The RAM-only loader in `esp32/loader` copies this program to its
//! linker script's address and calls `_start` with its services; see
//! `esp32/build.sh` and `esp32/board.py`.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

/// Makes Cargo link again when a linker script changes.
#[cfg(target_os = "none")]
const _: [&str; 3] = [
    include_str!("esp32s31.ld"),
    include_str!("esp32p4.ld"),
    include_str!("sections.ld"),
];

#[cfg(target_os = "none")]
#[path = "loader.rs"]
mod abi;
#[cfg(target_os = "none")]
use abi as host;
#[cfg(target_os = "none")]
#[path = "../../r86chip/firmware/machine_heap.rs"]
mod heap;
#[cfg(target_os = "none")]
mod pc;

#[cfg(not(target_os = "none"))]
fn main() {
    eprintln!("r86-esp32 is bare-metal firmware; see esp32/board.py");
    std::process::exit(1);
}
