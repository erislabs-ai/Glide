//! Adaptive scheduling for observation mode (ongoing visual tasks such as
//! keeping score or following people). Pure logic: the platform samples a
//! cheap thumbnail at `next_sample_ms`, reports whether the screen changed,
//! and this decides whether to spend a model call ("tick").
//!
//! * Changes -> tick promptly (bounded by `min_gap_ms` and a per-minute cap).
//! * No changes -> back off exponentially up to `max_interval_ms`; send a
//!   "still watching" tick only after `stale_ms`.
//! * Hard stop after `max_duration_ms`.

#[derive(Clone, Copy, Debug)]
pub struct ObserveConfig {
    pub base_interval_ms: u64,
    pub max_interval_ms: u64,
    pub min_gap_ms: u64,
    pub stale_ms: u64,
    pub max_ticks_per_min: usize,
    pub max_duration_ms: u64,
}

impl ObserveConfig {
    /// `interval_s` is what Claude asked for; clamp to sane bounds.
    pub fn from_request(interval_s: Option<f64>, max_minutes: u64) -> Self {
        let base = (interval_s.unwrap_or(2.0).clamp(0.8, 30.0) * 1000.0) as u64;
        ObserveConfig {
            base_interval_ms: base,
            max_interval_ms: (base * 6).clamp(4_000, 15_000),
            min_gap_ms: 800,
            stale_ms: 30_000,
            max_ticks_per_min: 30,
            max_duration_ms: max_minutes.clamp(1, 120) * 60_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Spend a model call now.
    Tick,
    /// Do nothing; sample again at `next_sample_ms`.
    Wait,
    /// Observation has run for its maximum duration.
    Expired,
}

pub struct Scheduler {
    pub cfg: ObserveConfig,
    pub interval_ms: u64,
    started_ms: u64,
    last_tick_ms: u64,
    next_ms: u64,
    ticks: std::collections::VecDeque<u64>,
    pub total_ticks: u64,
}

impl Scheduler {
    pub fn new(cfg: ObserveConfig, now_ms: u64) -> Self {
        Scheduler { cfg, interval_ms: cfg.base_interval_ms, started_ms: now_ms, last_tick_ms: now_ms, next_ms: now_ms + cfg.base_interval_ms, ticks: Default::default(), total_ticks: 0 }
    }

    pub fn next_sample_ms(&self) -> u64 {
        self.next_ms
    }

    /// Report a sample. `changed`: the screen changed meaningfully since the
    /// last tick. `busy`: a model call is still in flight.
    pub fn on_sample(&mut self, now_ms: u64, changed: bool, busy: bool) -> Decision {
        if now_ms.saturating_sub(self.started_ms) >= self.cfg.max_duration_ms {
            return Decision::Expired;
        }
        while self.ticks.front().map(|t| now_ms.saturating_sub(*t) > 60_000).unwrap_or(false) {
            self.ticks.pop_front();
        }
        let want = changed || now_ms.saturating_sub(self.last_tick_ms) >= self.cfg.stale_ms;
        let allowed = !busy && now_ms.saturating_sub(self.last_tick_ms) >= self.cfg.min_gap_ms && self.ticks.len() < self.cfg.max_ticks_per_min;
        if changed {
            self.interval_ms = self.cfg.base_interval_ms;
        } else {
            self.interval_ms = ((self.interval_ms as f64 * 1.5) as u64).min(self.cfg.max_interval_ms);
        }
        if want && allowed {
            self.last_tick_ms = now_ms;
            self.ticks.push_back(now_ms);
            self.total_ticks += 1;
            self.next_ms = now_ms + self.interval_ms;
            Decision::Tick
        } else {
            // Busy or rate-limited with a pending change: look again soon.
            self.next_ms = now_ms + if want { self.cfg.min_gap_ms.max(300) } else { self.interval_ms };
            Decision::Wait
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backs_off_when_static_and_ticks_on_change() {
        let cfg = ObserveConfig::from_request(Some(1.5), 10);
        let mut s = Scheduler::new(cfg, 0);
        let mut t = s.next_sample_ms();
        let mut intervals = vec![];
        for _ in 0..6 {
            assert_eq!(s.on_sample(t, false, false), Decision::Wait);
            intervals.push(s.interval_ms);
            t = s.next_sample_ms();
        }
        assert!(intervals.windows(2).all(|w| w[1] >= w[0]));
        assert_eq!(*intervals.last().unwrap(), cfg.max_interval_ms);
        assert_eq!(s.on_sample(t, true, false), Decision::Tick);
        assert_eq!(s.interval_ms, 1500);
    }

    #[test]
    fn respects_busy_rate_limit_and_duration() {
        let cfg = ObserveConfig::from_request(Some(1.0), 1);
        let mut s = Scheduler::new(cfg, 0);
        assert_eq!(s.on_sample(1000, true, true), Decision::Wait);
        assert!(s.next_sample_ms() <= 1800);
        assert_eq!(s.on_sample(1100, true, false), Decision::Tick);
        assert_eq!(s.on_sample(1300, true, false), Decision::Wait); // min gap
        let mut t = 2000;
        let mut ticks = 1;
        while t < 59_000 {
            if s.on_sample(t, true, false) == Decision::Tick {
                ticks += 1;
            }
            t += 900;
        }
        assert!(ticks <= 30, "{ticks}");
        assert_eq!(s.on_sample(61_000, true, false), Decision::Expired);
    }

    #[test]
    fn stale_tick_without_changes() {
        let cfg = ObserveConfig::from_request(Some(2.0), 10);
        let mut s = Scheduler::new(cfg, 0);
        let mut t = 0;
        let mut ticked = false;
        while t < 40_000 {
            t = s.next_sample_ms();
            if s.on_sample(t, false, false) == Decision::Tick {
                ticked = true;
                break;
            }
        }
        assert!(ticked && t >= 30_000);
    }
}
