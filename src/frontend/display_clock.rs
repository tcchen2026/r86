use std::time::{Duration, Instant};

/// A frontend presentation clock. Consume each elapsed slot even on a clean
/// display, so the next guest write waits for the next display tick.
pub struct DisplayClock {
    next: Instant,
    period: Duration,
}

impl DisplayClock {
    pub fn new(start: Instant, period: Duration) -> Self {
        assert!(!period.is_zero());
        Self {
            next: start,
            period,
        }
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        self.next += self.period;
        if self.next <= now {
            // Skip expired slots and preserve the phase, including after suspend.
            let ns = (now - self.next).as_nanos() % self.period.as_nanos();
            let remainder = Duration::new((ns / 1_000_000_000) as u64, (ns % 1_000_000_000) as u32);
            self.next = now + (self.period - remainder);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_and_missed_slots_do_not_move_the_next_tick() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let mut clock = DisplayClock::new(start, ms(50));
        assert!(clock.tick(start));
        assert!(clock.tick(start + ms(51))); // clean slot
        assert!(!clock.tick(start + ms(55))); // guest writes
        assert!(clock.tick(start + ms(187)));
        assert!(!clock.tick(start + ms(199)));
        assert!(clock.tick(start + ms(200)));
    }
}
