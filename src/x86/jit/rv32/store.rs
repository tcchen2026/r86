//! Fixed block index for the RV32 runtime: sets of [`WAYS`] records, no
//! heap growth and no rehashing. A key is (EIP, flat-segment facts, backing
//! byte of the execute translation). Inserting into a full set replaces one
//! record; its native code stays in the arena, reachable only through
//! dispatch-table entries that the runtime retires by its own rules.

use alloc::boxed::Box;

pub const WAYS: usize = 4;

#[derive(Clone, Copy)]
pub struct Record {
    pub facts: u32,
    pub backing: u64,
    pub version: u64,
    /// CodePages version cell of the block's page; null marks an empty record.
    pub version_ptr: *const u64,
    /// Native entry, or 0 when the first instruction
    /// needs the interpreter.
    pub address: u32,
    pub instructions: u32,
    /// The MCU backend revalidates source bytes. The chip retires
    /// the whole page version, including unchanged callers.
    #[cfg(rv32_jit)]
    pub source: *const u8,
    #[cfg(rv32_jit)]
    pub source_len: u32,
}

impl Record {
    pub const EMPTY: Self = Self {
        facts: 0,
        backing: 0,
        version: 0,
        version_ptr: core::ptr::null(),
        address: 0,
        instructions: 0,
        #[cfg(rv32_jit)]
        source: core::ptr::null(),
        #[cfg(rv32_jit)]
        source_len: 0,
    };

    fn is(&self, facts: u32, backing: u64) -> bool {
        !self.version_ptr.is_null() && self.facts == facts && self.backing == backing
    }
}

pub struct Store {
    // Keep the four EIPs of each set together. Most cold probes never
    // need to fetch any of the larger records. A zero EIP is valid.
    eips: Box<[[u32; WAYS]]>,
    records: Box<[Record]>,
    /// Next way to replace in a full set.
    rotor: usize,
    live: usize,
}

impl Store {
    /// `blocks` records in `blocks / WAYS` sets; a power of two.
    pub fn new(blocks: usize) -> Self {
        assert!(blocks.is_power_of_two() && blocks >= WAYS);
        Self {
            records: alloc::vec![Record::EMPTY; blocks].into_boxed_slice(),
            eips: alloc::vec![[0; WAYS]; blocks / WAYS].into_boxed_slice(),
            rotor: 0,
            live: 0,
        }
    }

    fn set(&self, eip: u32, backing: u64) -> usize {
        (eip ^ (eip >> 12) ^ (backing as u32 >> 7)) as usize & (self.eips.len() - 1)
    }

    /// Slot of the record with this key.
    #[inline(always)]
    pub fn find(&self, eip: u32, facts: u32, backing: u64) -> Option<usize> {
        let set = self.set(eip, backing);
        self.eips[set].iter().enumerate().find_map(|(way, &tag)| {
            let slot = set * WAYS + way;
            (tag == eip && self.records[slot].is(facts, backing)).then_some(slot)
        })
    }

    pub fn get(&self, slot: usize) -> Record {
        self.records[slot]
    }

    /// Record a new version of an unchanged block.
    #[cfg(any(rv32_jit, test))]
    pub fn revalidate(&mut self, slot: usize, version: u64, version_ptr: *const u64) {
        self.records[slot].version = version;
        self.records[slot].version_ptr = version_ptr;
    }

    pub fn remove(&mut self, slot: usize) {
        if !self.records[slot].version_ptr.is_null() {
            self.records[slot] = Record::EMPTY;
            self.live -= 1;
        }
    }

    /// Insert `record`, which must have a version cell. An equal key is
    /// replaced, then an empty way is used, then a live record is replaced in
    /// rotation. Return the installed slot and whether another key was lost.
    pub fn insert(&mut self, eip: u32, record: Record) -> (usize, bool) {
        assert!(!record.version_ptr.is_null());
        if let Some(slot) = self.find(eip, record.facts, record.backing) {
            self.records[slot] = record;
            return (slot, false);
        }
        let set = self.set(eip, record.backing);
        let base = set * WAYS;
        let ways = &mut self.records[base..base + WAYS];
        let (way, evicted) = if let Some(free) = ways.iter().position(|r| r.version_ptr.is_null()) {
            self.live += 1;
            (free, false)
        } else {
            self.rotor = (self.rotor + 1) % WAYS;
            (self.rotor, true)
        };
        self.eips[set][way] = eip;
        ways[way] = record;
        (base + way, evicted)
    }

    pub fn clear(&mut self) {
        // A null version cell makes even an equal EIP miss.
        self.records.fill(Record::EMPTY);
        self.live = 0;
    }

    /// Number of live records.
    pub fn live(&self) -> usize {
        self.live
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static CELL: u64 = 7;

    fn record(facts: u32, backing: u64) -> Record {
        Record {
            facts,
            backing,
            version: 7,
            version_ptr: &CELL,
            address: 1,
            ..Record::EMPTY
        }
    }

    #[test]
    fn keys_are_exact_and_removal_is_per_record() {
        let mut store = Store::new(64);
        assert_eq!(store.live(), 0);
        let (first, evicted) = store.insert(0x1000, record(1, 0x4000));
        assert!(!evicted);
        assert!(!store.insert(0x1000, record(2, 0x4000)).1);
        assert!(!store.insert(0x1000, record(1, 0x8000)).1);
        assert_eq!(store.live(), 3);
        assert!(store.find(0x1000, 3, 0x4000).is_none());
        assert!(store.find(0x1004, 1, 0x4000).is_none());
        let slot = store.find(0x1000, 2, 0x4000).unwrap();
        assert_eq!(store.get(slot).facts, 2);
        store.revalidate(slot, 9, &CELL);
        assert_eq!(store.get(slot).version, 9);
        store.remove(slot);
        store.remove(slot);
        assert_eq!(store.live(), 2);
        assert!(store.find(0x1000, 2, 0x4000).is_none());
        assert_eq!(store.find(0x1000, 1, 0x4000), Some(first));
        // Reinserting a key replaces it in place.
        let mut again = record(1, 0x4000);
        again.instructions = 5;
        assert_eq!(store.insert(0x1000, again), (first, false));
        assert_eq!(store.live(), 2);
        let slot = store.find(0x1000, 1, 0x4000).unwrap();
        assert_eq!(store.get(slot).instructions, 5);
        store.clear();
        assert_eq!(store.live(), 0);
        assert!(store.find(0x1000, 1, 0x4000).is_none());
    }

    #[test]
    fn zero_eip_requires_a_live_record() {
        let mut store = Store::new(WAYS);
        assert_eq!(store.find(0, 0, 0), None);
        let (slot, evicted) = store.insert(0, record(0, 0));
        assert!(!evicted);
        assert_eq!(store.find(0, 0, 0), Some(slot));
        store.remove(slot);
        assert_eq!(store.find(0, 0, 0), None);
        assert_eq!(store.insert(7, record(0, 0)), (slot, false));
        assert_eq!(store.find(0, 0, 0), None);
        assert_eq!(store.find(7, 0, 0), Some(slot));
        store.clear();
        assert_eq!(store.find(7, 0, 0), None);
    }

    #[test]
    fn a_full_set_replaces_one_record_and_keeps_the_others() {
        let mut store = Store::new(64);
        // Facts are not hashed, so these keys share one set.
        for facts in 0..WAYS as u32 {
            assert!(!store.insert(0x2000, record(facts, 0x4000)).1);
        }
        assert!(store.insert(0x2000, record(100, 0x4000)).1);
        assert_eq!(store.live(), WAYS);
        assert!(store.find(0x2000, 100, 0x4000).is_some());
        let kept = (0..WAYS as u32)
            .filter(|&facts| store.find(0x2000, facts, 0x4000).is_some())
            .count();
        assert_eq!(kept, WAYS - 1);
        // Successive replacements rotate through the set.
        assert!(store.insert(0x2000, record(101, 0x4000)).1);
        assert!(store.find(0x2000, 100, 0x4000).is_some());
        assert!(store.find(0x2000, 101, 0x4000).is_some());
    }
}
