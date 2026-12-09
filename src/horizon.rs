//! Horizon gives the application heap and the linear heap separate address ranges.
//! Guest RAM is one linear allocation. The CPU and the JIT use its ordinary byte slice.
use std::cell::Cell;
use std::io;
use std::ops::{Deref, DerefMut};
use std::path::{Component, Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Mutex;
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn linearMemAlign(size: usize, alignment: usize) -> *mut u8;
    fn linearFree(ptr: *mut u8);
    fn linearSpaceFree() -> u32;
    #[cfg(feature = "3ds-frontend")]
    fn r86_3ds_jit_cache_mib() -> usize;
}

#[cfg(feature = "3ds-frontend")]
pub(crate) fn launch_jit_mib() -> usize {
    unsafe { r86_3ds_jit_cache_mib() }
}

/// Leave linear space for the two LCDs and audio buffers across mode changes.
pub fn guest_limit_mib() -> u32 {
    ((unsafe { linearSpaceFree() } >> 20).saturating_sub(2)) & !3
}

/// File-backed guest disk traffic on the calling emulator thread.
#[derive(Clone, Copy, Default)]
pub struct DiskActivity {
    pub read: u64,
    pub written: u64,
    pub busy: Duration,
}

thread_local! {
    static DISK_ACTIVITY: Cell<DiskActivity> = Cell::new(DiskActivity::default());
}

pub fn take_disk_activity() -> DiskActivity {
    DISK_ACTIVITY.take()
}

pub(crate) struct DiskOperation {
    started: Instant,
    read: usize,
    written: usize,
}

impl DiskOperation {
    pub(crate) fn start(read: usize, written: usize) -> Self {
        Self {
            started: Instant::now(),
            read,
            written,
        }
    }
}

impl Drop for DiskOperation {
    fn drop(&mut self) {
        let mut io = DISK_ACTIVITY.get();
        io.read += self.read as u64;
        io.written += self.written as u64;
        io.busy += self.started.elapsed();
        DISK_ACTIVITY.set(io);
    }
}

pub(crate) struct GuestRam {
    ptr: NonNull<u8>,
    len: usize,
}

// Machine moves RAM out of the old bus while resetting the other devices.
impl Default for GuestRam {
    fn default() -> Self {
        Self {
            ptr: NonNull::dangling(),
            len: 0,
        }
    }
}

impl GuestRam {
    pub(crate) fn new(len: usize) -> Result<Self, String> {
        let limit = guest_limit_mib();
        if len == 0 || len > (limit as usize) << 20 {
            return Err(format!("Guest memory exceeds the available {limit} MiB."));
        }
        // The CPU keeps host pointers into this allocation until the Machine is dropped.
        let ptr = NonNull::new(unsafe { linearMemAlign(len, 4096) })
            .ok_or_else(|| format!("No contiguous block for {} MiB of guest memory.", len >> 20))?;
        unsafe { ptr.as_ptr().write_bytes(0, len) };
        Ok(Self { ptr, len })
    }
}

impl Deref for GuestRam {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl DerefMut for GuestRam {
    fn deref_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for GuestRam {
    fn drop(&mut self) {
        if self.len != 0 {
            unsafe { linearFree(self.ptr.as_ptr()) }
        }
    }
}

// Homebrew Launcher runs a single application. Its library, import workers and
// disks still need shared/exclusive locking within that process. FAT has no symlinks.
static LOCKS: Mutex<Vec<(PathBuf, bool)>> = Mutex::new(Vec::new());

#[derive(Debug)]
pub struct PathLock(PathBuf);

impl PathLock {
    pub fn acquire(path: &Path, exclusive: bool) -> io::Result<Self> {
        let full = if let Ok(rest) = path.strip_prefix("sdmc:") {
            Path::new("/").join(rest)
        } else {
            std::path::absolute(path)?
        };
        let mut key = PathBuf::new();
        for component in full.components() {
            match component {
                Component::ParentDir => {
                    key.pop();
                }
                Component::Normal(s) => key.push(s.to_string_lossy().to_lowercase()),
                Component::RootDir => key.push("/"),
                _ => {}
            }
        }
        let mut locks = LOCKS.lock().unwrap();
        if locks
            .iter()
            .any(|(k, writer)| *k == key && (exclusive || *writer))
        {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "Already in use"));
        }
        locks.push((key.clone(), exclusive));
        Ok(Self(key))
    }
}

impl Drop for PathLock {
    fn drop(&mut self) {
        let mut locks = LOCKS.lock().unwrap();
        let i = locks.iter().position(|(k, _)| *k == self.0).unwrap();
        locks.swap_remove(i);
    }
}
