//! Executable memory for ARMv6K blocks: one RWX region with bump allocation.
//! Reclamation between invocations retires every block in the reused address range.
//!
//! Linux maps anonymous RWX memory and publishes with the ARM cacheflush
//! syscall. Horizon (3DS) changes a page-aligned heap allocation to RWX with
//! svcControlProcessMemory, cleans it with svcFlushProcessDataCache and
//! invalidates the whole instruction cache with Luma3DS. The
//! Horizon path requires Luma3DS and is not exercised by the QEMU tests.

pub struct Arena {
    base: *mut u32,
    words: usize,
    first: usize,
    bank: usize,
    used: [usize; 2],
    #[cfg(target_os = "horizon")]
    process: u32,
}

impl Arena {
    pub fn new(bytes: usize) -> Result<Self, alloc::string::String> {
        let bytes = bytes.next_multiple_of(4096);
        #[cfg_attr(not(target_os = "horizon"), allow(unused_variables))]
        let (base, process) = platform::map(bytes)?;
        Ok(Self {
            base,
            words: bytes / 4,
            first: bytes / 4,
            bank: 0,
            used: [0; 2],
            #[cfg(target_os = "horizon")]
            process,
        })
    }

    /// Discard everything after the first `keep` words.
    pub fn reset(&mut self, keep: usize) {
        self.bank = 0;
        self.used = [keep, 0];
        self.first = if self.words >= 2048 && keep < self.words / 2 {
            self.words / 2
        } else {
            self.words
        };
    }

    /// Return the previously occupied range before publishing into the other bank.
    pub fn next_bank(&mut self, keep: usize, needed: usize) -> Option<core::ops::Range<usize>> {
        if self.first == self.words || needed > self.first - keep {
            return None;
        }
        self.bank ^= 1;
        let base = self.base as usize + if self.bank == 0 { 0 } else { self.first * 4 };
        let end = base + self.used[self.bank] * 4;
        self.used[self.bank] = if self.bank == 0 { keep } else { 0 };
        let start = base + self.used[self.bank] * 4;
        Some(start..end)
    }

    /// An exceptionally large block can use a freshly cleared whole arena.
    pub fn fit_after_clear(&mut self, needed: usize) {
        if needed > self.first - self.used[0] {
            self.first = self.words;
        }
    }

    pub fn used_bytes(&self) -> usize {
        (self.used[0] + self.used[1]) * 4
    }

    /// Copy and publish code; returns its address or None when full.
    pub fn publish(&mut self, words: &[u32]) -> Result<Option<usize>, alloc::string::String> {
        let offset = if self.bank == 0 { 0 } else { self.first };
        let capacity = if self.bank == 0 {
            self.first
        } else {
            self.words - self.first
        };
        if words.len() > capacity - self.used[self.bank] {
            return Ok(None);
        }
        // SAFETY: the range is inside this exclusively owned mapping, and no
        // generated code runs while the owner publishes.
        let start = unsafe { self.base.add(offset + self.used[self.bank]) };
        unsafe { core::ptr::copy_nonoverlapping(words.as_ptr(), start, words.len()) };
        #[cfg(target_os = "horizon")]
        platform::publish(self.process, start as usize, words.len() * 4)?;
        #[cfg(not(target_os = "horizon"))]
        platform::publish(start as usize, words.len() * 4)?;
        self.used[self.bank] += words.len();
        Ok(Some(start as usize))
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        let bytes = self.words * 4;
        #[cfg(target_os = "horizon")]
        platform::unmap(self.base, bytes, self.process);
        #[cfg(target_os = "linux")]
        unsafe {
            libc::munmap(self.base.cast(), bytes);
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    pub fn map(bytes: usize) -> Result<(*mut u32, u32), alloc::string::String> {
        // SAFETY: a new private anonymous mapping replaces no existing memory.
        let base = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                bytes,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(alloc::format!(
                "JIT code mapping: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok((base.cast(), 0))
    }

    pub fn publish(start: usize, bytes: usize) -> Result<(), alloc::string::String> {
        // ARM-private cacheflush(start, end, 0): clean D, invalidate I.
        const CACHEFLUSH: libc::c_long = 0x0f_0002;
        // SAFETY: the range lies inside our own mapping.
        let result = unsafe { libc::syscall(CACHEFLUSH, start, start + bytes, 0) };
        if result != 0 {
            return Err(alloc::format!(
                "ARM cacheflush: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}

#[cfg(target_os = "horizon")]
mod platform {
    use core::arch::asm;

    const CURRENT_PROCESS: u32 = 0xffff_8001;
    const MEMOP_PROT: u32 = 6;
    const MEMPERM_RWX: u32 = 7;

    unsafe extern "C" {
        fn svcFlushProcessDataCache(process: u32, addr: u32, size: u32) -> i32;
        fn svcDuplicateHandle(out: &mut u32, handle: u32) -> i32;
        fn svcCloseHandle(handle: u32) -> i32;
        fn svcControlProcessMemory(
            process: u32,
            addr: u32,
            mirror: u32,
            bytes: u32,
            op: u32,
            perm: u32,
        ) -> i32;
    }

    pub fn map(bytes: usize) -> Result<(*mut u32, u32), alloc::string::String> {
        let layout = core::alloc::Layout::from_size_align(bytes, 4096)
            .map_err(|_| alloc::string::String::from("JIT code layout"))?;
        let base = unsafe { alloc::alloc::alloc(layout) };
        if base.is_null() {
            return Err("JIT code allocation failed".into());
        }
        let mut process = 0;
        let mut rc = unsafe { svcDuplicateHandle(&mut process, CURRENT_PROCESS) };
        if rc >= 0 {
            rc = unsafe {
                svcControlProcessMemory(
                    process,
                    base as u32,
                    base as u32,
                    bytes as u32,
                    MEMOP_PROT,
                    MEMPERM_RWX,
                )
            };
            if rc >= 0 {
                return Ok((base.cast(), process));
            }
            unsafe { svcCloseHandle(process) };
        }
        unsafe { alloc::alloc::dealloc(base, layout) };
        Err(alloc::format!(
            "Cannot allocate executable JIT memory ({rc:#x})"
        ))
    }

    pub fn unmap(base: *mut u32, bytes: usize, process: u32) {
        // No generated block can execute during drop. Return ordinary RW pages to newlib.
        let rc = unsafe {
            svcControlProcessMemory(
                process,
                base as u32,
                base as u32,
                bytes as u32,
                MEMOP_PROT,
                3,
            )
        };
        unsafe { svcCloseHandle(process) };
        assert!(rc >= 0, "restore JIT heap permissions: {rc:#x}");
        let layout = core::alloc::Layout::from_size_align(bytes, 4096).unwrap();
        unsafe { alloc::alloc::dealloc(base.cast(), layout) };
    }

    pub fn publish(process: u32, start: usize, bytes: usize) -> Result<(), alloc::string::String> {
        // Clean the data written by the compiler before any CPU fetches it.
        let rc = unsafe { svcFlushProcessDataCache(process, start as u32, bytes as u32) };
        if rc < 0 {
            return Err(alloc::format!("JIT data cache flush: {rc:#x}"));
        }
        // Luma's process-independent whole-I-cache operation does not require
        // our virtual address to be mapped on other cores during the broadcast.
        unsafe {
            asm!("svc 0x94", out("r0") _, out("r1") _, out("r2") _, out("r3") _, options(nostack));
        }
        Ok(())
    }
}
