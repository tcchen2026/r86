//! Host observations only. Score both predictors on charged backedges,
//! including exits. Every dispatch resolves from the actual cursor first.
//! Use the last three successful native slot addresses across entries and
//! refills. No guest address, instruction bytes or timing model involved.

pub struct Stats {
    slots: u64,
    refills: u64,
    exits: u64,
    extra_writes: u64,
    backedges: u64,
    last_hits: u64,
    path_hits: u64,
    last: u32,
    history: [usize; 3],
    targets: [u32; 512],
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            slots: 0,
            refills: 0,
            exits: 0,
            extra_writes: 0,
            backedges: 0,
            last_hits: 0,
            path_hits: 0,
            // Zero is a legal vector target. Untrained rows must miss.
            last: u32::MAX,
            history: [0; 3],
            targets: [u32::MAX; 512],
        }
    }
}

impl Stats {
    pub(super) fn observe(&mut self, backedge: bool, base: u32, target: u32) {
        let [a, b, c] = self.history;
        if backedge {
            let index = (a ^ ((b << 4) | (b >> 4)) ^ (c << 2)) & 511;
            self.backedges += 1;
            self.last_hits += u64::from(self.last == target);
            self.path_hits += u64::from(self.targets[index] == target);
            self.last = target;
            self.targets[index] = target;
        }
        match target - base {
            4096 => self.exits += 1,
            4100 => self.refills += 1,
            offset => {
                self.slots += 1;
                self.extra_writes += 1 + u64::from(backedge);
                self.history = [(offset >> 4) as usize, a, b];
            }
        }
    }
}

impl std::fmt::Display for Stats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "XNEXT slots={} refills={} exits={} extra_gpr_writes={} backedges={} last_hits={} path_hits={}",
            self.slots,
            self.refills,
            self.exits,
            self.extra_writes,
            self.backedges,
            self.last_hits,
            self.path_hits
        )
    }
}

#[test]
fn xnext_predictors_train_only_on_charged_edges_including_target_zero() {
    let mut stats = Stats::default();
    stats.observe(false, 0, 0);
    stats.observe(true, 0, 0);
    assert_eq!((stats.last_hits, stats.path_hits), (0, 0));
    stats.observe(true, 0, 0);
    assert_eq!(
        (stats.backedges, stats.last_hits, stats.path_hits),
        (2, 1, 1)
    );
    assert_eq!((stats.slots, stats.extra_writes), (3, 5));
}
