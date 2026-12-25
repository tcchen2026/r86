//! Memory for native blocks and their records' source bytes: one writable,
//! executable region with bump allocation. The owner resets it only between
//! invocations, after discarding every block.
//!
//! The region and the publish step come from two functions the platform must
//! define; see `platform`.

use alloc::string::String;

pub struct Arena {
    base: *mut u8,
    bytes: usize,
    used: usize,
}

impl Arena {
    /// At most `bytes` of code memory.
    pub fn new(bytes: usize) -> Result<Self, String> {
        let (base, bytes) = platform::map(bytes.next_multiple_of(4096))?;
        assert!(base as usize & 3 == 0);
        Ok(Self {
            base,
            bytes,
            used: 0,
        })
    }

    /// Discard everything after the first `keep` bytes.
    pub fn reset(&mut self, keep: usize) {
        self.used = keep;
    }

    pub fn used_bytes(&self) -> usize {
        self.used
    }

    pub fn remaining_bytes(&self) -> usize {
        self.bytes - self.used
    }

    /// Reserve `bytes`, rounded up to a multiple of four.
    fn take(&mut self, bytes: usize) -> Option<*mut u8> {
        let bytes = bytes.next_multiple_of(4);
        if bytes > self.bytes - self.used {
            return None;
        }
        // SAFETY: the range is inside this exclusively owned region.
        let start = unsafe { self.base.add(self.used) };
        self.used += bytes;
        Some(start)
    }

    /// Copy and publish code; returns its address (bit 0 clear) or None when
    /// full.
    pub fn publish(&mut self, code: &[u16]) -> Option<usize> {
        let bytes = code.len() * 2;
        let start = self.take(bytes)?;
        // SAFETY: `take` reserved the range, and no generated code runs while
        // the owner publishes. RV32 code is a stream of little-endian halfwords.
        unsafe { core::ptr::copy_nonoverlapping(code.as_ptr().cast::<u8>(), start, bytes) };
        platform::publish(start as usize, bytes);
        Some(start as usize)
    }

    /// Copy data that is never executed; None when full.
    pub fn stash(&mut self, data: &[u8]) -> Option<*const u8> {
        let start = self.take(data.len())?;
        // SAFETY: `take` reserved the range.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), start, data.len()) };
        Some(start.cast_const())
    }
}

/// The platform port defines both functions.
mod platform {
    unsafe extern "C" {
        /// A writable and executable region for translated code, aligned to
        /// four bytes and exclusively this engine's. Stores its size in bytes.
        fn r86_rv32_code_region(bytes: *mut usize) -> *mut u8;
        /// Make `bytes` of newly written code at `start` visible to
        /// instruction fetch: write back the data cache, invalidate
        /// the instruction cache for the range, then `fence.i`.
        fn r86_rv32_code_publish(start: *const u8, bytes: usize);
    }

    pub fn map(bytes: usize) -> Result<(*mut u8, usize), alloc::string::String> {
        let mut size = 0;
        // SAFETY: the platform contract above.
        let base = unsafe { r86_rv32_code_region(&mut size) };
        let size = size.min(bytes) & !3;
        if base.is_null() || size < 64 * 1024 {
            return Err("JIT code region unavailable".into());
        }
        Ok((base, size))
    }

    pub fn publish(start: usize, bytes: usize) {
        // SAFETY: the range lies inside the region the platform provided.
        unsafe { r86_rv32_code_publish(start as *const u8, bytes) };
    }
}
