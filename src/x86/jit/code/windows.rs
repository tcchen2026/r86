//! Page-file backed code and entry tables. The section allows both access
//! modes, but each mapped view is either writable or executable.

use super::{CodeError, EntryWords};
use core::ptr::NonNull;
use std::io;
use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP, FILE_MAP_EXECUTE, FILE_MAP_READ, FILE_MAP_WRITE,
    MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_EXECUTE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::core::Owned;

pub(super) struct Mapping {
    pub(super) base: View,
    pub(super) writable: View,
}

impl Mapping {
    pub(super) fn new(capacity: usize, entry_bytes: usize) -> Result<(Self, usize), CodeError> {
        // Dense entries use signed offsets into the same view.
        let entries_start = capacity
            .checked_next_multiple_of(align_of::<EntryWords>())
            .ok_or(CodeError::Capacity)?;
        let bytes = entries_start
            .checked_add(entry_bytes)
            .filter(|&size| capacity != 0 && size <= i32::MAX as usize)
            .ok_or(CodeError::Capacity)?;
        // SAFETY: a new unnamed section with a checked size and no inherited
        // handle. Each successful view retains the section after handle close.
        let section = unsafe {
            Owned::new(
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_EXECUTE_READWRITE,
                    0,
                    bytes as u32,
                    None,
                )
                .map_err(|e| CodeError::Os(e.into()))?,
            )
        };
        let writable = View::map(*section, FILE_MAP_WRITE)?;
        let base = View::map(*section, FILE_MAP_READ | FILE_MAP_EXECUTE)?;
        Ok((Self { base, writable }, entries_start))
    }
}

pub(super) struct View(NonNull<u8>);

impl View {
    fn map(section: HANDLE, access: FILE_MAP) -> Result<Self, CodeError> {
        // SAFETY: zero offset and length map the entire live section.
        let view = unsafe { MapViewOfFile(section, access, 0, 0, 0) };
        NonNull::new(view.Value.cast())
            .map(Self)
            .ok_or_else(|| CodeError::Os(io::Error::last_os_error()))
    }

    pub(super) fn as_ptr(&self) -> *mut u8 {
        self.0.as_ptr()
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: each view has one owner and outlives every invocation.
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.as_ptr().cast(),
            });
        }
    }
}

pub(super) unsafe fn synchronize_instructions(
    writer: *mut u8,
    executable: *const u8,
    regions: &[(usize, usize)],
) {
    // SAFETY: both aliases span the same newly written ranges. Synchronize
    // the write and fetch addresses before exposing any entry or patched edge.
    unsafe {
        let process = GetCurrentProcess();
        for &(offset, len) in regions {
            if len != 0 {
                for base in [writer.cast_const(), executable] {
                    FlushInstructionCache(process, Some(base.add(offset).cast()), len)
                        .expect("flush Windows ARM64 JIT instructions");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::x86::jit::code::CodeArena;
    use windows::Win32::System::Memory::{
        MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS, PAGE_READWRITE,
        VirtualQuery,
    };

    fn protection(view: &View) -> PAGE_PROTECTION_FLAGS {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let size = size_of::<MEMORY_BASIC_INFORMATION>();
        // SAFETY: the view is live and the output buffer has the stated size.
        let written = unsafe { VirtualQuery(Some(view.as_ptr().cast()), &mut info, size) };
        assert_eq!(written, size);
        info.Protect
    }

    #[test]
    fn windows_views_publish_and_retarget_a_live_branch() {
        let mut arena = CodeArena::with_limits(4096, 1).unwrap();
        assert_eq!(protection(&arena.mapping.writable), PAGE_READWRITE);
        assert_eq!(protection(&arena.mapping.base), PAGE_EXECUTE_READ);
        // b +4 / mov w0,#1 / ret / mov w0,#2 / ret
        let code = arena
            .publish(&[0x14000001, 0x52800020, 0xd65f03c0, 0x52800040, 0xd65f03c0])
            .unwrap();
        let address = arena.address(code, 0).unwrap();
        // SAFETY: both paths are complete leaf functions with the stated ABI.
        let call: unsafe extern "C" fn() -> u32 = unsafe { core::mem::transmute(address) };
        assert_eq!(unsafe { call() }, 1);
        assert!(arena.patch_branch(address, arena.address(code, 12).unwrap()));
        assert_eq!(unsafe { call() }, 2);
    }
}
