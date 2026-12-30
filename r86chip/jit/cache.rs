//! The chip only links within one qualified source page. A version
//! change retires the caller and every direct successor together.
use super::{
    compile::{self, Block, ENTRY_OFFSET},
    store::{Record, Store},
};
use alloc::vec::Vec;

// The index, generated code and refund sites live in external RAM.
// Allocate the two vectors once so published native addresses stay stable.
const SMALL: bool = cfg!(feature = "mcu");
const CODE_WORDS: usize = (if SMALL { 2 } else { 8 }) * 1024 * 1024 / 4;
const SITES: usize = if SMALL { 80 * 1024 } else { CODE_WORDS / 2 };
pub(super) const BLOCK_INSTRUCTIONS: usize = 32;

#[derive(Clone, Copy)]
pub(super) struct Refund {
    pub eip: u32,
    pub count: u32,
}

/// Memory services and failed guards can refund a suffix. Refills never use
/// this index. Keep a sorted list of the fallible instructions, with the
/// unfinished length in the low six bits (blocks have at most 32 instructions).
struct Site {
    word_count: u32,
    eip: u32,
}

pub(super) struct Cache {
    pub index: Store,
    pub epoch: u32,
    code: Vec<u32>,
    sites: Vec<Site>,
    pub dirty: bool,
}

impl Cache {
    pub fn new(guest_bytes: usize) -> Self {
        // The PC heap also owns the per-page write watches. The extra
        // 16K index records fit the Console's 24 MiB guest allocation.
        let records = if SMALL && guest_bytes > 24 << 20 {
            16384
        } else {
            32768
        };
        Self {
            index: Store::new(records),
            epoch: 0,
            code: Vec::with_capacity(CODE_WORDS),
            sites: Vec::with_capacity(SITES),
            dirty: false,
        }
    }

    pub fn clear(&mut self) {
        self.index.clear();
        // Only compared across a single lookup, which can reset at most once.
        self.epoch = self.epoch.wrapping_add(1);
        self.code.clear();
        self.sites.clear();
        self.dirty = false;
    }

    pub fn fits(&self, block: &Block) -> bool {
        self.code.len() + block.words.len() <= CODE_WORDS
            && self.sites.len() + block.sites.len() <= SITES
    }

    /// The record already names the qualified page and its current version.
    /// Its address stays live until clear(), even after key eviction.
    pub fn install(&mut self, mut record: Record, block: &Block) -> u32 {
        assert!(self.fits(block) && block.instructions <= BLOCK_INSTRUCTIONS as u32);
        let base = self.code.len();
        self.code.extend_from_slice(&block.words);
        let pc = self.code.as_ptr() as u32 + base as u32 * 4 + ENTRY_OFFSET;
        record.instructions = block.instructions;
        record.address = pc;
        // The entry header holds the source EIP even for split blocks.
        self.index.insert(block.words[0], record);
        for site in &block.sites {
            if site.index >= block.instructions {
                continue;
            }
            let word = base as u32 + site.offset / 4;
            self.sites.push(Site {
                word_count: word << 6 | (block.instructions - site.index),
                eip: site.eip,
            });
        }
        self.dirty = true;
        pc
    }

    pub fn site(&self, pc: u32) -> Refund {
        let word = pc.wrapping_sub(self.code.as_ptr() as u32) / 4;
        assert!(
            (word as usize) < self.code.len(),
            "chip service outside live code"
        );
        let at = self.sites.partition_point(|s| s.word_count >> 6 <= word);
        let site = &self.sites[at - 1];
        Refund {
            eip: site.eip,
            count: site.word_count & 63,
        }
    }

    pub fn link(&mut self, source: u32, target: u32, count: u32) {
        let at = (source.wrapping_sub(self.code.as_ptr() as u32) / 4) as usize;
        let to_tick = i64::from(target) - i64::from(source);
        self.dirty |= compile::patch_link(&mut self.code, at, to_tick, count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    static VERSION: u64 = 7;

    fn key(eip: u32) -> Record {
        Record {
            facts: 0,
            backing: u64::from(eip),
            version: VERSION,
            version_ptr: &VERSION,
            ..Record::EMPTY
        }
    }

    #[test]
    fn new_page_version_does_not_inherit_a_callers_links() {
        static NEXT: u64 = VERSION + 2;
        let mut c = Cache::new(24 << 20);
        for bytes in [
            &[0x40, 0x01, 0x0b, 0x75, 0x10][..],
            &[0x66, 0x81, 0xfa, 0x00, 0x80, 0x72, 0x10],
        ] {
            let block = compile::block(bytes, 0x2000, 0, u32::MAX, 32).unwrap();
            let pc = c.install(key(0x2000), &block);
            for link in &block.links {
                c.link(pc - ENTRY_OFFSET + link.start, pc ^ 0x10000, 2);
            }
            let start = c.code.len() - block.words.len();
            assert_ne!(&c.code[start..], block.words.as_slice());
            // Even unchanged caller bytes may now lead to a different callee.
            let slot = c.index.find(0x2000, 0, 0x2000).unwrap();
            c.index.remove(slot);
            let fresh = Record {
                version: NEXT,
                version_ptr: &NEXT,
                ..key(0x2000)
            };
            let next = c.code.len();
            assert_ne!(c.install(fresh, &block), pc);
            assert_eq!(&c.code[next..], block.words.as_slice());
        }
    }

    #[test]
    fn key_eviction_keeps_code_and_refunds_until_arena_reset() {
        let mut c = Cache::new(24 << 20);
        let bytes = [0x40, 0x01, 0x0b, 0x42];
        let block = compile::block(&bytes, 0x2000, 0, u32::MAX, 32).unwrap();
        let pc = c.install(key(0x2000), &block);
        for facts in 1..=8 {
            c.index.insert(
                0x2000,
                Record {
                    facts,
                    ..key(0x2000)
                },
            );
        }
        assert!(c.index.find(0x2000, 0, 0x2000).is_none());
        for (word, &instruction) in block.words.iter().enumerate() {
            if matches!(instruction & 127, 0x07 | 0x27) {
                let site = c.site(pc - ENTRY_OFFSET + word as u32 * 4);
                assert_eq!((site.eip, site.count), (0x2001, 2));
            }
        }
        assert_eq!(c.code, block.words);
        c.code.resize(CODE_WORDS, 0);
        assert!(!c.fits(&block));
        c.clear();
        assert_eq!(c.index.live(), 0);
        assert_eq!(c.install(key(0x2000), &block), pc);
    }
}
