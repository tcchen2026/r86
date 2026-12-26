//! The MCU and chip share the backing-qualified RV32 block index. Chip links
//! additionally need two saved words per record. A direct link never leaves the
//! source page, so changing that page retires both ends. Requalifying only the
//! caller restores its slow exits before it can reach an unchecked successor.
use super::{
    compile::{self, Block, ENTRY_OFFSET},
    store::{Record, Store},
};
use alloc::{boxed::Box, vec, vec::Vec};

// Keep kernel and user working sets across a task switch. The index,
// undo log and translation arenas are in ordinary external RAM.
// The PC shares one RAM with firmware, VGA and Windows. Keep all four
// allocations bounded. Native pointers and saved patch offsets must not move.
const SMALL: bool = cfg!(feature = "mcu");
const RECORDS: usize = if SMALL { 8192 } else { 32768 };
const CODE_WORDS: usize = if SMALL {
    1536 * 1024 / 4
} else {
    8 * 1024 * 1024 / 4
};
const SOURCE_BYTES: usize = if SMALL { 384 * 1024 } else { 4 * 1024 * 1024 };
const SITES: usize = if SMALL { 65536 } else { CODE_WORDS / 2 };
pub(super) const BLOCK_INSTRUCTIONS: usize = 32;

#[derive(Clone, Copy, Default)]
struct Patch {
    word: u32,
    original: u32,
}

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
    undo: Box<[[Patch; 2]]>,
    pub epoch: u32,
    code: Vec<u32>,
    sources: Vec<u8>,
    sites: Vec<Site>,
    pub dirty: bool,
}

impl Cache {
    pub fn new() -> Self {
        Self {
            index: Store::new(RECORDS),
            undo: vec![[Patch::default(); 2]; RECORDS].into_boxed_slice(),
            epoch: 0,
            code: Vec::with_capacity(CODE_WORDS),
            sources: Vec::with_capacity(SOURCE_BYTES),
            sites: Vec::with_capacity(SITES),
            dirty: false,
        }
    }

    pub fn clear(&mut self) {
        self.index.clear();
        // Only compared across a single lookup, which can reset at most once.
        self.epoch = self.epoch.wrapping_add(1);
        self.code.clear();
        self.sources.clear();
        self.sites.clear();
        self.dirty = false;
    }

    pub fn fits(&self, block: &Block) -> bool {
        self.code.len() + block.words.len() <= CODE_WORDS
            && self.sources.len() + block.source_bytes <= SOURCE_BYTES
            && self.sites.len() + block.sites.len() <= SITES
    }

    /// The record already names the qualified page and its current version.
    /// Its address and byte copy live until clear(), even after key eviction.
    pub fn install(&mut self, mut record: Record, block: &Block, bytes: &[u8]) -> u32 {
        assert!(self.fits(block) && block.instructions <= BLOCK_INSTRUCTIONS as u32);
        let base = self.code.len();
        self.code.extend_from_slice(&block.words);
        let pc = self.code.as_ptr() as u32 + base as u32 * 4 + ENTRY_OFFSET;
        let start = self.sources.len();
        self.sources.extend_from_slice(&bytes[..block.source_bytes]);
        record.source = self.sources[start..].as_ptr();
        record.source_len = block.source_bytes as u32;
        record.instructions = block.instructions;
        record.address = pc;
        self.index.insert(record);
        let slot = self
            .index
            .find(record.eip, record.facts, record.backing)
            .unwrap();
        let undo = &mut self.undo[slot];
        *undo = [Patch::default(); 2];
        assert!(block.links.len() <= undo.len());
        for (patch, link) in undo.iter_mut().zip(&block.links) {
            let word = base + link.start as usize / 4;
            *patch = Patch {
                word: word as u32,
                original: self.code[word],
            };
        }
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

    /// A write anywhere on the page expired its prior version. Hardware
    /// transfers have already been revoked. A negative entry has no byte copy.
    pub fn revalidate(
        &mut self,
        slot: usize,
        bytes: &[u8],
        version: u64,
        cell: *const u64,
    ) -> bool {
        let record = self.index.get(slot);
        // SAFETY: install copies each source into the fixed-capacity arena.
        // clear drops every index entry before reusing those bytes.
        if record.address == 0
            || bytes
                != unsafe { core::slice::from_raw_parts(record.source, record.source_len as usize) }
        {
            self.index.remove(slot);
            return false;
        }
        for patch in self.undo[slot] {
            if patch.word != 0 && self.code[patch.word as usize] != patch.original {
                self.code[patch.word as usize] = patch.original;
                self.dirty = true;
            }
        }
        self.index.revalidate(slot, version, cell);
        true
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
        let old = self.code[at];
        let cc = if old & 0x707f == 0x307b || old & 3 == 2 {
            (old >> 15) & 31
        } else {
            16
        };
        if let Some(word) = compile::link(i64::from(target) - i64::from(source), count, cc) {
            self.code[at] = word;
            self.dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    static VERSION: u64 = 7;

    fn key(eip: u32) -> Record {
        Record {
            eip,
            facts: 0,
            backing: u64::from(eip),
            version: VERSION,
            version_ptr: &VERSION,
            address: 0,
            instructions: 0,
            source: core::ptr::null(),
            source_len: 0,
        }
    }

    #[test]
    fn revalidated_caller_cannot_jump_to_a_changed_callee() {
        let mut c = Cache::new();
        let bytes = [0x40, 0x01, 0x0b, 0x75, 0x10];
        let block = compile::block(&bytes, 0x2000, 0, u32::MAX, 32).unwrap();
        let pc = c.install(key(0x2000), &block, &bytes);
        for link in &block.links {
            c.link(pc - ENTRY_OFFSET + link.start, pc, block.instructions);
        }
        assert_ne!(c.code, block.words);
        c.dirty = false;
        let slot = c.index.find(0x2000, 0, 0x2000).unwrap();
        assert!(c.revalidate(slot, &bytes, 9, &VERSION));
        assert!(c.dirty);
        assert_eq!(c.code, block.words);
        assert_eq!(c.index.get(slot).version, 9);
        let mut changed = bytes;
        changed[2] ^= 1;
        assert!(!c.revalidate(slot, &changed, 11, &VERSION));
        assert!(c.index.find(0x2000, 0, 0x2000).is_none());
    }

    #[test]
    fn key_eviction_keeps_code_and_refunds_until_arena_reset() {
        let mut c = Cache::new();
        let bytes = [0x40, 0x01, 0x0b, 0x42];
        let block = compile::block(&bytes, 0x2000, 0, u32::MAX, 32).unwrap();
        let pc = c.install(key(0x2000), &block, &bytes);
        for facts in 1..=8 {
            c.index.insert(Record {
                facts,
                ..key(0x2000)
            });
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
        assert_eq!(c.install(key(0x2000), &block, &bytes), pc);
    }
}
