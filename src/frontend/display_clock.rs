use std::time::{Duration, Instant};

pub fn validate_refresh_hz(hz: u8) -> Result<(), &'static str> {
    match hz {
        0 | 10 | 20 | 30 | 60 => Ok(()),
        _ => Err("refresh-hz must be 0, 10, 20, 30, or 60"),
    }
}

pub fn refresh_rate(setting: u8, auto: u8) -> u8 {
    if setting == 0 { auto } else { setting }
}

pub fn frame_period(hz: u8) -> Duration {
    Duration::from_secs_f64(1.0 / f64::from(hz))
}

/// Fixed-period presentation. Late consumers skip elapsed slots.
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

    pub fn until_next(&self, now: Instant) -> Duration {
        self.next.saturating_duration_since(now)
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
    fn late_ticks_preserve_the_original_phase() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let mut clock = DisplayClock::new(start, ms(50));
        assert!(clock.tick(start));
        assert!(clock.tick(start + ms(51)));
        assert!(!clock.tick(start + ms(55)));
        assert!(clock.tick(start + ms(187)));
        assert!(!clock.tick(start + ms(199)));
        assert!(clock.tick(start + ms(200)));
    }
}
