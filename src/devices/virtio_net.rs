//! Legacy VirtIO-net PCI (1af4:1000). One split queue per direction, INTx,
//! no offloads. Only the frontend's frame pump touches guest memory.
use super::ne2000::{MAC, MAX_FRAME};
use super::pci_dma_range;
use alloc::vec::Vec;

const FEATURES: u32 = (1 << 5) | (1 << 16); // MAC, STATUS
const DRIVER_OK: u8 = 4;
const NEEDS_RESET: u8 = 64;
const FAILED: u8 = 128;
const HEADER: usize = 10; // No mergeable buffers.
const SIZE: u16 = 256;
const AVAIL: usize = SIZE as usize * 16;
const USED: usize = (AVAIL + 6 + SIZE as usize * 2).next_multiple_of(4096);
const RING_BYTES: usize = USED + 6 + SIZE as usize * 8;

#[derive(Default, Debug)]
struct Queue {
    pfn: u32,
    next: u16,
}

struct Completion {
    more: bool,
    interrupt: bool,
}

#[derive(Debug)]
pub(crate) struct VirtioNet {
    config: [u8; 8],
    features: u32,
    status: u8,
    isr: u8,
    selected: u16,
    queues: [Queue; 2],
    tx_kicked: bool,
}

pub(crate) enum Frame<'a> {
    Receive(&'a [u8]),
    Transmit(&'a mut Vec<u8>),
}

impl Default for VirtioNet {
    fn default() -> Self {
        let mut config = [0; 8];
        config[..6].copy_from_slice(&MAC);
        config[6] = 1; // VIRTIO_NET_S_LINK_UP
        Self {
            config,
            features: 0,
            status: 0,
            isr: 0,
            selected: 0,
            queues: Default::default(),
            tx_kicked: false,
        }
    }
}

impl VirtioNet {
    pub fn irq(&self) -> bool {
        self.isr != 0
    }

    fn ready(&self) -> bool {
        self.status & (DRIVER_OK | NEEDS_RESET | FAILED) == DRIVER_OK
    }

    pub fn transmit_pending(&self) -> bool {
        self.tx_kicked && self.ready() && self.queues[1].pfn != 0
    }

    pub fn read(&mut self, offset: u8, width: u8) -> Option<u32> {
        let queue = self.queues.get(usize::from(self.selected));
        Some(match (offset, width) {
            (0, 4) => FEATURES,
            (4, 4) => self.features,
            (8, 4) => queue.map_or(0, |q| q.pfn),
            (12, 2) => queue.map_or(0, |_| u32::from(SIZE)),
            (14, 2) => u32::from(self.selected),
            (18, 1) => u32::from(self.status),
            (19, 1) => u32::from(core::mem::take(&mut self.isr)),
            (20..=27, 1 | 2 | 4) if offset + width <= 28 => {
                let start = usize::from(offset - 20);
                let len = usize::from(width);
                let mut bytes = [0; 4];
                bytes[..len].copy_from_slice(&self.config[start..start + len]);
                u32::from_le_bytes(bytes)
            }
            _ => return None,
        })
    }

    pub fn write(&mut self, offset: u8, width: u8, value: u32) -> bool {
        match (offset, width) {
            (4, 4) => self.features = value & FEATURES,
            (8, 4) => {
                if let Some(q) = self.queues.get_mut(usize::from(self.selected)) {
                    *q = Queue {
                        pfn: value,
                        next: 0,
                    };
                    if self.selected == 1 {
                        self.tx_kicked = false;
                    }
                }
            }
            (14, 2) => self.selected = value as u16,
            (16, 2) => self.tx_kicked |= value == 1,
            (18, 1) if value == 0 => *self = Self::default(),
            (18, 1) => self.status = value as u8 | (self.status & NEEDS_RESET),
            // Legacy guests including NetKVM program the MAC through config
            // space without a control queue. Link status is read-only.
            (20..=25, 1 | 2 | 4) if offset + width <= 26 => {
                let start = usize::from(offset - 20);
                let len = usize::from(width);
                self.config[start..start + len].copy_from_slice(&value.to_le_bytes()[..len]);
            }
            _ => return false,
        }
        true
    }

    /// Leave a blocked RX frame on the frontend queue. A broken descriptor
    /// chain stops DMA until reset, including a cycle in a zero-length chain.
    pub fn transfer(
        &mut self,
        frame: Frame<'_>,
        ram: &mut [u8],
        mut notify: impl FnMut(u32, usize),
    ) -> bool {
        let tx = matches!(frame, Frame::Transmit(_));
        if !self.ready() {
            return false;
        }
        let q = &mut self.queues[tx as usize];
        if q.pfn == 0 {
            return false;
        }
        let Ok(completed) = q.transfer(frame, ram, &mut notify) else {
            self.status |= NEEDS_RESET;
            self.isr |= 2;
            return false;
        };
        if tx {
            self.tx_kicked = completed.as_ref().is_some_and(|c| c.more);
        }
        if completed.as_ref().is_some_and(|c| c.interrupt) {
            self.isr |= 1;
        }
        completed.is_some()
    }
}

impl Queue {
    fn transfer(
        &mut self,
        mut frame: Frame<'_>,
        ram: &mut [u8],
        notify: &mut impl FnMut(u32, usize),
    ) -> Result<Option<Completion>, ()> {
        let base = self.pfn.checked_mul(4096).ok_or(())?;
        let start = pci_dma_range(ram, base, RING_BYTES)?.start;
        let avail = start + AVAIL;
        let pending = read16(ram, avail + 2).wrapping_sub(self.next);
        if pending == 0 {
            return Ok(None);
        }
        if pending > SIZE {
            return Err(());
        }
        let slot = usize::from(self.next % SIZE);
        let head = read16(ram, avail + 4 + slot * 2);
        let mut index = head;
        let mut total: usize = 0;
        let mut remaining = SIZE;
        let incoming = matches!(frame, Frame::Receive(_));
        let direction = if incoming { 2 } else { 0 }; // VIRTQ_DESC_F_WRITE
        loop {
            if remaining == 0 || index >= SIZE {
                return Err(());
            }
            remaining -= 1;
            let desc = start + usize::from(index) * 16;
            let addr = u64::from_le_bytes(ram[desc..desc + 8].try_into().unwrap());
            let size = u32::from_le_bytes(ram[desc + 8..desc + 12].try_into().unwrap()) as usize;
            let flags = read16(ram, desc + 12);
            index = read16(ram, desc + 14);
            // Only direct descriptors, all writable for RX and read-only for TX.
            if flags & !1 != direction {
                return Err(());
            }
            let addr = u32::try_from(addr).map_err(|_| ())?;
            let range = pci_dma_range(ram, addr, size)?;
            let header = HEADER.saturating_sub(total).min(size);
            match &mut frame {
                Frame::Receive(data) => {
                    let pos = total.saturating_sub(HEADER);
                    let bytes = (data.len() - pos).min(size - header);
                    if header + bytes != 0 {
                        notify(addr, header + bytes);
                        let buf = &mut ram[range];
                        buf[..header].fill(0);
                        buf[header..header + bytes].copy_from_slice(&data[pos..pos + bytes]);
                        total += header + bytes;
                    }
                    if total == HEADER + data.len() {
                        break;
                    }
                }
                Frame::Transmit(data) => {
                    if size > MAX_FRAME + HEADER - total {
                        return Err(());
                    }
                    data.extend_from_slice(&ram[range][header..]);
                    total += size;
                }
            }
            if flags & 1 == 0 {
                if incoming || total < HEADER + 14 {
                    return Err(());
                }
                break;
            }
        }
        // Publish the used entry only after the entire packet. Guest execution
        // and the frontend pump are serialized on the same core thread.
        let used = start + USED;
        let entry = used + 4 + slot * 8;
        let len = if incoming { total as u32 } else { 0 };
        notify(entry as u32, 8);
        ram[entry..entry + 4].copy_from_slice(&u32::from(head).to_le_bytes());
        ram[entry + 4..entry + 8].copy_from_slice(&len.to_le_bytes());
        self.next = self.next.wrapping_add(1);
        notify((used + 2) as u32, 2);
        ram[used + 2..used + 4].copy_from_slice(&self.next.to_le_bytes());
        Ok(Some(Completion {
            more: pending > 1,
            interrupt: read16(ram, avail) & 1 == 0,
        }))
    }
}

fn read16(ram: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([ram[offset], ram[offset + 1]])
}
