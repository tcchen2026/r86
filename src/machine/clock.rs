//! Device time is independent of CPU throughput. The host clock is sampled at
//! slice/deadline boundaries and time-observing ports, never by the ordinary
//! instruction or RAM path. Early PIC polls reuse the last sample.
//! The instruction clock remains available for reproducible tests and replay.
//! Both use the same oscillator units so devices have only one implementation.
//! Slow ISA accesses add wait ticks to this clock, including deterministic mode.

pub(super) use crate::devices::{HARDWARE_POLL_TICKS, TICKS_PER_SECOND};

#[derive(Debug, Default)]
pub(super) struct Clock {
    io_ticks: u64,
    #[cfg(feature = "clock-rate")]
    rate: Option<(core::num::NonZeroU32, u64)>,
    #[cfg(any(
        feature = "host",
        all(feature = "web-frontend", target_arch = "wasm32")
    ))]
    realtime: Option<Realtime>,
}

#[cfg(any(
    feature = "host",
    all(feature = "web-frontend", target_arch = "wasm32")
))]
#[derive(Debug)]
struct Realtime {
    #[cfg(feature = "host")]
    origin: std::time::Instant,
    #[cfg(not(feature = "host"))]
    origin: f64,
    ticks: u64,
    tsc_offset: u64,
    last_poll: Option<(u64, u64)>,
    steps_per_poll: u64,
}

#[cfg(any(
    feature = "host",
    all(feature = "web-frontend", target_arch = "wasm32")
))]
impl Realtime {
    fn elapsed_ticks(&self) -> u128 {
        #[cfg(feature = "host")]
        {
            let elapsed = self.origin.elapsed();
            // A subsecond nanosecond count fits in 30 bits. Keep the division
            // in 64 bits on ARM11 and retain full precision for whole seconds.
            let fraction = u64::from(elapsed.subsec_nanos()) * TICKS_PER_SECOND / 1_000_000_000;
            u128::from(elapsed.as_secs()) * u128::from(TICKS_PER_SECOND) + u128::from(fraction)
        }
        #[cfg(not(feature = "host"))]
        {
            self.elapsed_ns() * u128::from(TICKS_PER_SECOND) / 1_000_000_000
        }
    }

    fn elapsed_ns(&self) -> u128 {
        #[cfg(feature = "host")]
        {
            self.origin.elapsed().as_nanos()
        }
        #[cfg(not(feature = "host"))]
        {
            ((crate::browser::now_ms() - self.origin) * 1_000_000.0) as u128
        }
    }
}

impl Clock {
    #[cfg(feature = "clock-rate")]
    pub fn set_rate(&mut self, ticks_per_step: core::num::NonZeroU32, from_step: u64) {
        self.rate = (ticks_per_step.get() != 1).then_some((ticks_per_step, from_step));
    }

    #[cfg(any(
        feature = "host",
        all(feature = "web-frontend", target_arch = "wasm32")
    ))]
    pub fn realtime() -> Self {
        Self {
            io_ticks: 0,
            #[cfg(feature = "clock-rate")]
            rate: None,
            realtime: Some(Realtime {
                #[cfg(feature = "host")]
                origin: std::time::Instant::now(),
                #[cfg(not(feature = "host"))]
                origin: crate::browser::now_ms(),
                ticks: 0,
                tsc_offset: 0,
                last_poll: None,
                steps_per_poll: 32_768,
            }),
        }
    }

    pub fn is_realtime(&self) -> bool {
        #[cfg(any(
            feature = "host",
            all(feature = "web-frontend", target_arch = "wasm32")
        ))]
        {
            self.realtime.is_some()
        }
        #[cfg(not(any(
            feature = "host",
            all(feature = "web-frontend", target_arch = "wasm32")
        )))]
        {
            false
        }
    }

    pub fn sample(&mut self) {
        #[cfg(any(
            feature = "host",
            all(feature = "web-frontend", target_arch = "wasm32")
        ))]
        if let Some(clock) = &mut self.realtime {
            clock.ticks = clock.ticks.max(clock.elapsed_ticks() as u64);
        }
    }

    /// Account for a slow port transaction without sleeping or changing the
    /// retired instruction count. Every device observes the same elapsed time.
    pub fn io_wait(&mut self, ticks: u64) {
        #[cfg(any(
            feature = "host",
            all(feature = "web-frontend", target_arch = "wasm32")
        ))]
        if let Some(clock) = &mut self.realtime {
            clock.ticks = clock.ticks.saturating_add(ticks);
            return;
        }
        self.io_ticks = self.io_ticks.saturating_add(ticks);
    }

    pub fn ticks(&self, instruction_step: u64) -> u64 {
        #[cfg(any(
            feature = "host",
            all(feature = "web-frontend", target_arch = "wasm32")
        ))]
        if let Some(clock) = &self.realtime {
            return clock.ticks;
        }
        #[cfg(feature = "clock-rate")]
        if let Some((rate, from)) = self.rate
            && instruction_step > from
        {
            let elapsed = (instruction_step - from).saturating_mul(u64::from(rate.get()));
            return from.saturating_add(elapsed).saturating_add(self.io_ticks);
        }
        instruction_step.saturating_add(self.io_ticks)
    }

    /// Estimate the next running CPU budget from work observed over a poll period.
    /// Discard a period containing a halt or host pause.
    pub fn observe_poll(&mut self, step: u64, halted: bool) {
        #[cfg(any(
            feature = "host",
            all(feature = "web-frontend", target_arch = "wasm32")
        ))]
        if let Some(c) = &mut self.realtime {
            if halted {
                c.last_poll = None;
            } else {
                let (previous_step, previous_tick) = *c.last_poll.get_or_insert((step, c.ticks));
                let elapsed = c.ticks.saturating_sub(previous_tick);
                if elapsed >= HARDWARE_POLL_TICKS / 2 {
                    if elapsed <= HARDWARE_POLL_TICKS * 4 {
                        c.steps_per_poll = (step
                            .saturating_sub(previous_step)
                            .saturating_mul(HARDWARE_POLL_TICKS)
                            / elapsed)
                            .clamp(1, 1 << 22);
                    }
                    c.last_poll = Some((step, c.ticks));
                }
            }
        }
        let _ = (step, halted);
    }

    pub fn poll_step(&self, instruction_step: u64, device_deadline: u64) -> u64 {
        #[cfg(any(
            feature = "host",
            all(feature = "web-frontend", target_arch = "wasm32")
        ))]
        if let Some(c) = &self.realtime {
            let remaining = device_deadline
                .saturating_sub(c.ticks)
                .min(HARDWARE_POLL_TICKS);
            let steps = (remaining * c.steps_per_poll).div_ceil(HARDWARE_POLL_TICKS);
            return instruction_step.saturating_add(steps.max(1));
        }
        if device_deadline == u64::MAX {
            return u64::MAX;
        }
        let due = device_deadline.saturating_sub(self.io_ticks);
        #[cfg(feature = "clock-rate")]
        if let Some((rate, from)) = self.rate
            && due > from
        {
            // The first instruction boundary at or after the device tick.
            return from
                .saturating_add((due - from).div_ceil(u64::from(rate.get())))
                .max(instruction_step);
        }
        due.max(instruction_step)
    }

    /// Fixed 1 GHz TSC in realtime mode. This is a clock frequency, not an
    /// instruction quota. The CPU's retired-instruction accounting stays intact.
    pub fn read_tsc(&self, instruction_tsc: u64) -> u64 {
        #[cfg(any(
            feature = "host",
            all(feature = "web-frontend", target_arch = "wasm32")
        ))]
        if let Some(clock) = &self.realtime {
            return (clock.elapsed_ns() as u64).wrapping_add(clock.tsc_offset);
        }
        instruction_tsc
    }

    pub fn write_tsc(&mut self, value: u64) {
        #[cfg(any(
            feature = "host",
            all(feature = "web-frontend", target_arch = "wasm32")
        ))]
        if let Some(clock) = &mut self.realtime {
            clock.tsc_offset = value.wrapping_sub(clock.elapsed_ns() as u64);
        }
        let _ = value;
    }

    #[cfg(any(
        feature = "host",
        all(feature = "web-frontend", target_arch = "wasm32")
    ))]
    pub fn wait_duration(&self, deadline: u64) -> core::time::Duration {
        use core::time::Duration;
        let Some(clock) = &self.realtime else {
            return Duration::from_millis(1);
        };
        let now = clock.elapsed_ticks();
        let remaining = u128::from(deadline).saturating_sub(now);
        Duration::from_nanos(
            (remaining * 1_000_000_000 / u128::from(TICKS_PER_SECOND)).min(u128::from(u64::MAX))
                as u64,
        )
    }
}
