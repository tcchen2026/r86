pub mod audio;
pub(crate) mod dma;
pub(crate) mod firmware;
pub mod ne2000;
pub(crate) mod opl2;
pub(crate) mod pic;
pub(crate) mod pit;
pub(crate) mod sb16;
// Common PC device-clock units; the machine selects wall time or instruction time.
pub(crate) const TICKS_PER_SECOND: u64 = 16 * 1_193_182;
pub(crate) const HARDWARE_POLL_TICKS: u64 = TICKS_PER_SECOND.div_ceil(120);
pub mod ps2;
pub mod usb;
pub mod vga;
pub(crate) mod virtio_net;

pub use ps2::{I8042, Ps2ButtonState, Ps2Key};
pub use vga::{PcVga, RenderMode, TextSnapshot, VgaModeInfo};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeviceEffect {
    IrqLevel { line: u8, level: bool },
    A20(bool),
    ResetRequest,
}

fn pci_dma_range(ram: &[u8], addr: u32, len: usize) -> Result<core::ops::Range<usize>, ()> {
    let start = addr as usize;
    let end = start.checked_add(len).ok_or(())?;
    // VGA aperture and PC ROM are not PCI DMA RAM, even when RAM's backing
    // allocation also contains firmware bytes there. PCI DMA ignores A20.
    if end > ram.len() || (start < 0x100000 && end > 0xa0000) {
        return Err(());
    }
    Ok(start..end)
}
