//! i386 -> ARMv6K translation for the ARM11 MPCore (Nintendo 3DS).
//!
//! The backend shares x86 decoding, flag liveness and code-page validity with
//! the AArch64 JIT; instruction selection, register assignment and the frame
//! ABI are its own. It translates single-entry blocks of 32-bit protected-mode
//! integer code, including SoftMMU loads and stores through the CPU's software
//! TLB. The shared interpreter handles faults and unsupported operations at
//! the faulting EIP. See [`compile`] for the lowering contract and [`runtime`] for
//! dispatch and validity. ARM code assumes ARMv6 unaligned LDR/STR/LDRH/STRH
//! support (SCTLR.U), as on Linux and Horizon.
//!
//! The 3DS frontend enables `jit-arm32-pm16` and also admits protected
//! 16-bit CS with a limit up to 64 KiB and SS.B=0. Blocks qualify CS limits,
//! check data segment rights and bounds, and share the same 4 MiB arena.
//! On resident writable VGA mappings a Win16 byte XCHG reads then writes.
//! A flat PM32 MOV [r32],r8 to the legacy aperture uses its existing latches.
//! Both can continue in the native block. Cold Win16 code runs in short interpreter batches.
//! On an unresolved memory miss the interpreter executes one instruction.
//! The engine can resume at its compiled successor after checking the guest
//! PC, code, mappings and deadline.
//!
//! Validation: differential tests in `tests.rs` run the same x86 bytes through
//! the interpreter and native blocks under `qemu-arm -cpu arm11mpcore`.

pub mod asm;
#[cfg(feature = "machine")]
pub mod code;
pub mod compile;
#[cfg(feature = "machine")]
pub mod runtime;
#[cfg(test)]
mod tests;
