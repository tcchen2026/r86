//! The core and WHP use the same committed pages. The VP only runs while
//! the owner is inside RunVirtualProcessor, with no Rust slice in use.
use super::*;
use std::ops::{Deref, DerefMut};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};

#[derive(Debug, Default)]
pub(crate) struct Pages {
    base: usize,
    len: usize,
}
impl Pages {
    pub(crate) fn new(len: usize) -> Result<Self, String> {
        if len == 0 {
            return Ok(Self::default());
        }
        // SAFETY: Windows supplies zeroed committed pages with exclusive
        // ownership. No executable host mapping is requested.
        let p = unsafe { VirtualAlloc(None, len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
        if p.is_null() {
            return Err(format!(
                "Cannot allocate {len} bytes of VM memory: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self {
            base: p as usize,
            len,
        })
    }
}
impl Clone for Pages {
    fn clone(&self) -> Self {
        let mut copy = Self::new(self.len).expect("allocate a copy of VM memory");
        copy.copy_from_slice(self);
        copy
    }
}
impl Deref for Pages {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: the allocation lives as long as self, including across reset.
        unsafe { std::slice::from_raw_parts(self.base as *const u8, self.len) }
    }
}
impl DerefMut for Pages {
    fn deref_mut(&mut self) -> &mut [u8] {
        if self.len == 0 {
            return &mut [];
        }
        // SAFETY: the core is the sole accessor while WHP is stopped.
        unsafe { std::slice::from_raw_parts_mut(self.base as *mut u8, self.len) }
    }
}
impl Drop for Pages {
    fn drop(&mut self) {
        if self.base != 0 {
            // SAFETY: the partition drops first, then this original allocation.
            unsafe {
                let _ = VirtualFree(self.base as *mut c_void, 0, MEM_RELEASE);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Range {
    gpa: u64,
    host: usize,
    len: u64,
    write: bool,
}

pub(super) struct Memory {
    rom: Pages,
    mapped: Vec<Range>,
    generation: Option<(u64, u64, bool)>,
}

impl Memory {
    pub fn new(bus: &HostBus) -> Result<Self, String> {
        let mut rom = Pages::new(0x40000)?;
        rom.copy_from_slice(&bus.ram[0xc0000..0x100000]);
        Ok(Self {
            rom,
            mapped: Vec::new(),
            generation: None,
        })
    }

    // Forward unmapped accesses to the bus. PAM=2 reads ROM but writes
    // shadow RAM, so map reads only and let the existing handler do stores.
    fn layout(&self, bus: &mut HostBus, a20: bool) -> Vec<Range> {
        let mut spans = Vec::new();
        let mut add = |mut gpa: u64, mut host: usize, mut len: u64, write: bool| {
            while len > 0 {
                let n = if a20 {
                    len
                } else {
                    len.min(A20_BIT - (gpa & (A20_BIT - 1)))
                };
                if a20 || gpa & A20_BIT == 0 {
                    spans.push(Range {
                        gpa,
                        host,
                        len: n,
                        write,
                    });
                    if !a20 {
                        spans.push(Range {
                            gpa: gpa + A20_BIT,
                            host,
                            len: n,
                            write,
                        });
                    }
                }
                gpa += n;
                host += n as usize;
                len -= n;
            }
        };
        let base = bus.pci.vga_lfb_base();
        let size = crate::devices::vga::DEFAULT_LFB_LEN;
        let enabled = bus.pci.vga_mem_enabled();
        let mut normal = |gpa: u64, host: usize, len: u64, write: bool| {
            // The PCI framebuffer can move over RAM or ROM.
            if !enabled || gpa >= base + size || gpa + len <= base {
                add(gpa, host, len, write);
            } else {
                if gpa < base {
                    add(gpa, host, base - gpa, write);
                }
                if gpa + len > base + size {
                    add(
                        base + size,
                        host + (base + size - gpa) as usize,
                        gpa + len - base - size,
                        write,
                    );
                }
            }
        };
        let ram = bus.ram.base;
        normal(0, ram, 0xa0000, true);
        let fw = &bus.pci.firmware;
        for at in (0xc0000..0x100000u64).step_by(0x4000) {
            let (host, write) = if fw.shadow_reads(at, 4096) {
                (
                    ram + at as usize,
                    fw.direct_page(&mut bus.ram, at, true).is_some(),
                )
            } else {
                (self.rom.base + (at - 0xc0000) as usize, false)
            };
            normal(at, host, 0x4000, write);
        }
        normal(
            0x100000,
            ram + 0x100000,
            bus.ram.len() as u64 - 0x100000,
            true,
        );
        for mb in 0xffdu64..=0xfff {
            normal((mb << 20) + 0xc0000, self.rom.base, 0x40000, false);
        }
        if enabled && let Some(ptr) = bus.vga.direct_page(base) {
            add(base, ptr as usize, size, true);
        }
        spans.sort_unstable_by_key(|r| r.gpa);
        spans
    }
    pub fn sync(&mut self, p: &Partition, bus: &mut HostBus) -> Result<(), String> {
        let a20 = bus.port92 & 2 != 0;
        let key = (
            bus.pci.firmware.mapping_generation(),
            bus.vga.mapping_generation(),
            a20,
        );
        if self.generation == Some(key) {
            return Ok(());
        }
        let next = self.layout(bus, a20);
        let contains = |list: &[Range], r: &Range| {
            list.binary_search_by_key(&r.gpa, |m| m.gpa)
                .is_ok_and(|i| list[i] == *r)
        };
        for r in &self.mapped {
            if !contains(&next, r) {
                // SAFETY: exactly a previous successful mapping, with the VP stopped.
                check(
                    unsafe { (p.api.unmap)(p.handle, r.gpa, r.len) },
                    "unmap guest memory",
                )?;
            }
        }
        for r in &next {
            if !contains(&self.mapped, r) {
                let mut flags = WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagExecute;
                if r.write {
                    flags |= WHvMapGpaRangeFlagWrite;
                }
                // SAFETY: layout supplies aligned ranges contained in stable
                // buffers. Engine and Machine drop the partition before them.
                check(
                    unsafe { (p.api.map)(p.handle, r.host as *const c_void, r.gpa, r.len, flags) },
                    "map guest memory",
                )
                .map_err(|e| format!("{e} at {:#x}, size {:#x}", r.gpa, r.len))?;
            }
        }
        self.mapped = next;
        self.generation = Some(key);
        Ok(())
    }
}

#[cfg(test)]
impl PartialEq for Pages {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn page_aligned_ram_follows_pam_vga_and_a20() {
        let mut bus = HostBus::new_firmware(4 << 20).unwrap();
        bus.load_bios_rom(&[0x90; 65536]).unwrap();
        let memory = Memory::new(&bus).unwrap();
        let resolve = |ranges: &[Range], gpa: u64| {
            ranges
                .iter()
                .find(|r| r.gpa <= gpa && gpa < r.gpa + r.len)
                .map(|r| (r.host + (gpa - r.gpa) as usize, r.write))
        };
        let ranges = memory.layout(&mut bus, true);
        assert!(
            ranges
                .iter()
                .all(|r| r.host % 4096 == 0 && r.len % 4096 == 0)
        );
        assert_eq!(resolve(&ranges, 0xa0000), None);
        assert_eq!(resolve(&ranges, 0xff_ff_fff0), resolve(&ranges, 0xffff0));
        assert_eq!(
            resolve(&ranges, 0xffff0),
            Some((memory.rom.base + 0x3fff0, false))
        );
        assert_eq!(
            resolve(&ranges, 0x100002),
            Some((bus.ram.base + 0x100002, true))
        );
        bus.pci.firmware.write_pam(0x59, 0x20);
        let ranges = memory.layout(&mut bus, true);
        assert_eq!(
            resolve(&ranges, 0xffff0),
            Some((memory.rom.base + 0x3fff0, false))
        );
        bus.pci.firmware.write_pam(0x59, 0x30);
        let ranges = memory.layout(&mut bus, false);
        assert_eq!(
            resolve(&ranges, 0xffff0),
            Some((bus.ram.base + 0xffff0, true))
        );
        assert_eq!(resolve(&ranges, 0x100002), Some((bus.ram.base + 2, true)));
        assert_eq!(resolve(&ranges, 0x1a0000), None);
        assert!(ranges.windows(2).all(|r| r[0].gpa + r[0].len <= r[1].gpa));
    }
}
