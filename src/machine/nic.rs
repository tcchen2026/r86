//! One optional PCI network card at 00:03.0. The frontend exchanges Ethernet
//! frames at slice boundaries regardless of which card the guest drives.
use super::{Frame, HostBus, NET_IRQ};
use crate::devices::ne2000::{MAX_FRAME, Ne2000};
use crate::devices::virtio_net::VirtioNet;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NicModel {
    #[default]
    Ne2000,
    Virtio,
}

impl core::str::FromStr for NicModel {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "ne2000" => Ok(Self::Ne2000),
            "virtio" => Ok(Self::Virtio),
            _ => Err("nic expects ne2000 or virtio"),
        }
    }
}

pub(super) enum Nic {
    Ne2000(Ne2000),
    Virtio(VirtioNet),
}

impl Nic {
    pub(super) fn irq(&self) -> bool {
        match self {
            Self::Ne2000(nic) => nic.irq(),
            Self::Virtio(nic) => nic.irq(),
        }
    }

    pub(super) fn read(&mut self, offset: u8, width: u8) -> Option<u32> {
        match self {
            Self::Ne2000(nic) => nic.read(offset, width),
            Self::Virtio(nic) => nic.read(offset, width),
        }
    }

    pub(super) fn write(&mut self, offset: u8, width: u8, value: u32) -> bool {
        match self {
            Self::Ne2000(nic) => nic.write(offset, width, value),
            Self::Virtio(nic) => nic.write(offset, width, value),
        }
    }
}

impl HostBus {
    pub(super) fn attach_nic(&mut self, model: NicModel) {
        self.net = Some(match model {
            NicModel::Ne2000 => Nic::Ne2000(Ne2000::default()),
            NicModel::Virtio => Nic::Virtio(VirtioNet::default()),
        });
        self.pci.nic = Some(model);
        let elcr = self.pic.read(0x4d1);
        self.pic.write(0x4d1, elcr | (1 << (NET_IRQ - 8)));
        self.sync_pci_irq();
    }

    #[cfg(feature = "host")]
    pub(super) fn transmit_pending(&self) -> bool {
        match &self.net {
            Some(Nic::Ne2000(nic)) => nic.transmit_pending(),
            Some(Nic::Virtio(nic)) => self.pci.net_bus_master() && nic.transmit_pending(),
            None => false,
        }
    }

    pub(super) fn transfer_frame(&mut self, frame: Frame<'_>) -> bool {
        let done = match &mut self.net {
            None => return false,
            Some(Nic::Ne2000(nic)) => match frame {
                Frame::Receive(bytes) => nic.receive(bytes),
                Frame::Transmit(out) => {
                    let Some(packet) = nic.take_transmit() else {
                        return false;
                    };
                    *out = packet;
                    true
                }
            },
            Some(Nic::Virtio(nic)) => {
                match &frame {
                    Frame::Receive(bytes) if !(14..=MAX_FRAME).contains(&bytes.len()) => {
                        return true;
                    }
                    Frame::Transmit(_) if !nic.transmit_pending() => return false,
                    _ => {}
                }
                if !self.pci.net_bus_master() {
                    return false;
                }
                nic.transfer(frame, &mut self.ram, |addr, len| {
                    #[cfg(feature = "jit")]
                    if let Some(pages) = self.jit_code_pages.as_mut() {
                        pages.write(addr as usize, len);
                    }
                    #[cfg(test)]
                    self.tracked_writes.dma(&self.frame_roles, addr, len);
                    let _ = (addr, len);
                })
            }
        };
        self.sync_pci_irq();
        done
    }
}

#[cfg(test)]
mod tests {
    use super::NicModel;
    use crate::machine::{Bus, Machine, NET_IRQ};

    const IO: u16 = 0xc100;
    const RX: usize = 0x10000;
    const TX: usize = 0x14000;

    fn adapter() -> Machine {
        let mut m = Machine::new(2 << 20);
        m.attach_nic(NicModel::Virtio);
        let b = &mut m.bus;
        b.io_write_u32(0xcf8, 0x8000_1800).unwrap();
        assert_eq!(b.io_read_u32(0xcfc).unwrap(), 0x1000_1af4);
        b.io_write_u32(0xcf8, 0x8000_182c).unwrap();
        assert_eq!(b.io_read_u32(0xcfc).unwrap(), 0x0001_1af4);
        b.io_write_u32(0xcf8, 0x8000_1804).unwrap();
        b.io_write_u8(IO + 18, 3).unwrap();
        let features = b.io_read_u32(IO).unwrap();
        assert_eq!(features, 0x10020);
        b.io_write_u32(IO + 4, features).unwrap();
        for (queue, base) in [(0, RX), (1, TX)] {
            b.io_write_u16(IO + 14, queue).unwrap();
            assert_eq!(b.io_read_u16(IO + 12).unwrap(), 256);
            b.io_write_u32(IO + 8, (base >> 12) as u32).unwrap();
        }
        b.io_write_u8(IO + 18, 7).unwrap();
        m
    }

    fn descriptor(ram: &mut [u8], at: usize, addr: u64, len: u32, flags: u16, next: u16) {
        ram[at..at + 8].copy_from_slice(&addr.to_le_bytes());
        ram[at + 8..at + 12].copy_from_slice(&len.to_le_bytes());
        ram[at + 12..at + 14].copy_from_slice(&flags.to_le_bytes());
        ram[at + 14..at + 16].copy_from_slice(&next.to_le_bytes());
    }

    #[test]
    fn virtio_network_legacy_mac_writes_leave_link_status_intact() {
        let mut m = adapter();
        let b = &mut m.bus;
        let mac = [2, 0xab, 0xcd, 1, 2, 3];
        for (i, byte) in mac.into_iter().enumerate() {
            b.io_write_u8(IO + 20 + i as u16, byte).unwrap();
        }
        assert_eq!(b.io_read_u32(IO + 20).unwrap(), 0x01cd_ab02);
        assert_eq!(b.io_read_u32(IO + 24).unwrap(), 0x0001_0302);
        b.io_write_u8(IO + 18, 0).unwrap();
        assert_eq!(
            b.io_read_u8(IO + 20).unwrap(),
            crate::devices::ne2000::MAC[0]
        );
    }

    #[test]
    fn virtio_network_scatter_gather_bus_master_irq_and_reset() {
        let mut m = adapter();
        let packet = [0x5a; 1514];
        let ram = &mut m.bus.ram;
        descriptor(ram, TX, 0x20000, 10, 1, 1);
        descriptor(ram, TX + 16, 0x21000, 1514, 0, 0);
        ram[0x21000..0x21000 + 1514].copy_from_slice(&packet);
        ram[TX + 4098] = 1;
        descriptor(ram, RX, 0x22000, 10, 3, 1);
        descriptor(ram, RX + 16, 0x23e00, 2048, 2, 0);
        ram[RX + 4096] = 1; // NO_INTERRUPT
        ram[RX + 4098] = 1;
        m.bus.io_write_u16(IO + 16, 1).unwrap();
        assert!(m.take_network_transmit().is_none());
        assert!(!m.receive_network_frame(&packet));
        m.bus.io_write_u16(0xcfc, 5).unwrap();
        assert_eq!(m.take_network_transmit().unwrap(), packet);
        assert_eq!(m.bus.ram[TX + 8194], 1);
        assert!(m.bus.pic.line(NET_IRQ));
        assert_eq!(m.bus.io_read_u8(IO + 19).unwrap(), 1);
        assert!(!m.bus.pic.line(NET_IRQ));
        #[cfg(feature = "jit")]
        {
            let mut pages = crate::x86::jit::validity::CodePages::new(m.bus.ram.len());
            pages.watch(0x24); // Packet crosses into this page after 512 bytes.
            pages.watch(0x25);
            m.bus.jit_code_pages = Some(pages);
        }
        let writes = m.bus.tracked_writes.device;
        assert!(m.receive_network_frame(&packet));
        #[cfg(feature = "jit")]
        {
            let pages = m.bus.jit_code_pages.as_ref().unwrap();
            assert!(!pages.watched(0x24));
            assert!(pages.watched(0x25));
        }
        assert!(m.bus.tracked_writes.device > writes);
        assert!(!m.bus.pic.line(NET_IRQ));
        assert_eq!(&m.bus.ram[0x23e00..0x23e00 + packet.len()], &packet);
        assert_eq!(&m.bus.ram[RX + 8200..RX + 8204], &1524u32.to_le_bytes());
        assert!(!m.receive_network_frame(&packet)); // no fresh buffer
        m.bus.reset(0);
        assert_eq!(m.bus.io_read_u32(IO).unwrap(), 0x10020);
        assert_eq!(m.bus.io_read_u32(IO + 8).unwrap(), 0);
        assert_eq!(m.bus.io_read_u8(IO + 18).unwrap(), 0);
    }

    #[test]
    fn virtio_network_rejects_bad_dma_and_cycles_until_driver_reset() {
        let mut m = adapter();
        m.bus.io_write_u16(0xcfc, 5).unwrap();
        for (addr, len, flags) in [
            (0x1_0002_0000, 4096, 2),
            (0x9fff0, 4096, 2),
            (0x20000, 0, 3),
        ] {
            m.bus.io_write_u8(IO + 18, 0).unwrap();
            m.bus.io_write_u32(IO + 8, (RX >> 12) as u32).unwrap();
            m.bus.io_write_u8(IO + 18, 7).unwrap();
            descriptor(&mut m.bus.ram, RX, addr, len, flags, 0);
            m.bus.ram[RX + 4098] = 1;
            let writes = m.bus.tracked_writes.device;
            assert!(!m.receive_network_frame(&[0x5a; 60]));
            assert_eq!(m.bus.tracked_writes.device, writes);
            assert_eq!(m.bus.io_read_u8(IO + 18).unwrap() & 64, 64);
            assert_eq!(m.bus.io_read_u8(IO + 19).unwrap(), 2);
        }
    }
}
