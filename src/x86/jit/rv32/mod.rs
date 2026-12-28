//! i386 -> RV32 translation for microcontroller cores with IMC, Zba, Zbb and
//! Zcb (Espressif ESP32-S31 and ESP32-P4 from revision 3.1). Selected by the
//! `jit-rv32` feature.
//!
//! Scope: protected-mode integer code, 32-bit, or 16-bit with a 16-bit stack.
//! Everything else, including real and virtual-8086 mode, runs in the
//! shared interpreter, entered at a precise instruction boundary. The runtime,
//! block index, arena and tests began as copies of the Thumb-2 backend's and
//! are independent of it.
//!
//! Validation: `asm` is compared with the GNU assembler. The differential tests
//! and a whole PC run on QEMU's RV32 `virt` machine; see
//! `rv32_guide.md`. Windows 95 RAM hashes on ESP32-S31 and ESP32-P4
//! v3.2 matched QEMU at the corresponding guest memory sizes.

#[cfg(all(feature = "machine", rv32_jit))]
pub mod arena;
#[cfg(feature = "jit-rv32")]
pub mod asm;
#[cfg(feature = "jit-rv32")]
pub mod lower;
#[cfg(all(feature = "machine", rv32_jit))]
pub mod runtime;
#[cfg(any(test, rv32_jit, feature = "r86chip"))]
pub mod store;
#[cfg(all(feature = "jit-rv32-check", target_arch = "riscv32"))]
pub mod tests;
