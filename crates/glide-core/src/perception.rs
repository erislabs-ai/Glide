//! Local screen perception: cheap 160x90 luma thumbnails, change detection and
//! UI-settlement detection. Nothing here talks to the network.
//!
//! The settlement detector replaces "sleep 2 seconds after every click": after
//! an action we sample thumbnails every ~40 ms and declare the UI settled once a
//! change has happened and the screen has then been quiet for a short window,
//! or once a grace period passes with no change at all.

use crate::geometry::Rect;

pub const THUMB_W: u32 = 160;
pub const THUMB_H: u32 = 90;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ThumbDiff {
    /// Fraction of thumbnail pixels whose luma moved more than the threshold.
    pub changed_fraction: f32,
    pub mean_abs: f32,
    /// Bounding box of changed pixels in thumbnail coordinates.
    pub bbox: Option<Rect>,
}

/// Per-pixel threshold: below this is JPEG-ish noise, video dither, font AA.
const PIXEL_THRESHOLD: u8 = 14;

pub fn diff(a: &[u8], b: &[u8], w: u32) -> ThumbDiff {
    assert_eq!(a.len(), b.len());
    if a.is_empty() {
        return ThumbDiff::default();
    }
    let mut changed = 0u32;
    let mut total = 0u64;
    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, -1, -1);
    for (i, (&p, &q)) in a.iter().zip(b).enumerate() {
        let d = p.abs_diff(q);
        total += d as u64;
        if d > PIXEL_THRESHOLD {
            changed += 1;
            let x = (i as u32 % w) as i32;
            let y = (i as u32 / w) as i32;
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    ThumbDiff {
        changed_fraction: changed as f32 / a.len() as f32,
        mean_abs: total as f32 / a.len() as f32,
        bbox: (x1 >= 0).then(|| Rect::new(x0, y0, x1 - x0 + 1, y1 - y0 + 1)),
    }
}

/// Is this a change worth telling the model about (vs. a blinking caret, a
/// clock tick or a progress spinner)?
pub fn is_meaningful(d: &ThumbDiff) -> bool {
    d.changed_fraction > 0.004 || (d.changed_fraction > 0.0015 && d.mean_abs > 1.0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettleConfig {
    /// Quiet time required after the last meaningful change.
    pub quiet_ms: u64,
    /// If nothing changes at all within this time, assume the action had no
    /// visible effect (or already completed) and stop waiting.
    pub grace_ms: u64,
    /// Hard ceiling.
    pub timeout_ms: u64,
}

impl SettleConfig {
    /// Clicks, typing, scrolling: UI reacts within a frame or two.
    pub const FAST: SettleConfig = SettleConfig { quiet_ms: 160, grace_ms: 280, timeout_ms: 2500 };
    /// Enter, double-click, opening apps/URLs: give slow apps time to react.
    /// Busy pages (loading shimmer, autoplay) never go quiet, so the cap is
    /// kept short: Claude checks the screen it gets anyway.
    pub const SLOW: SettleConfig = SettleConfig { quiet_ms: 240, grace_ms: 900, timeout_ms: 3000 };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettledBy {
    Quiet,
    NoChange,
    Timeout,
    /// Quiet outside motion the action itself started (e.g. a video).
    Ambient,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettleOutcome {
    pub by: SettledBy,
    pub elapsed_ms: u64,
    pub changed: bool,
    pub samples: u32,
}

/// Pure state machine: feed it (time, thumbnail) samples; it tells you when the
/// screen has settled.
pub struct Settler {
    cfg: SettleConfig,
    start_ms: u64,
    prev: Option<Vec<u8>>,
    last_change_ms: Option<u64>,
    samples: u32,
}

impl Settler {
    pub fn new(cfg: SettleConfig, start_ms: u64, baseline: Option<Vec<u8>>) -> Self {
        Settler { cfg, start_ms, prev: baseline, last_change_ms: None, samples: 0 }
    }

    pub fn feed(&mut self, t_ms: u64, thumb: &[u8]) -> Option<SettleOutcome> {
        self.samples += 1;
        let elapsed = t_ms.saturating_sub(self.start_ms);
        if let Some(prev) = &self.prev {
            if is_meaningful(&diff(prev, thumb, THUMB_W)) {
                self.last_change_ms = Some(t_ms);
            }
        }
        self.prev = Some(thumb.to_vec());
        let out = |by| Some(SettleOutcome { by, elapsed_ms: elapsed, changed: self.last_change_ms.is_some(), samples: self.samples });
        if elapsed >= self.cfg.timeout_ms {
            return out(SettledBy::Timeout);
        }
        match self.last_change_ms {
            Some(lc) if t_ms.saturating_sub(lc) >= self.cfg.quiet_ms => out(SettledBy::Quiet),
            None if elapsed >= self.cfg.grace_ms => out(SettledBy::NoChange),
            _ => None,
        }
    }
}

/// Tracks whether the screen changed since the model last saw it, so we can
/// skip redundant screenshots ("nothing changed since your last screenshot").
#[derive(Default)]
pub struct ChangeTracker {
    last_sent: Option<Vec<u8>>,
}

impl ChangeTracker {
    pub fn mark_sent(&mut self, thumb: &[u8]) {
        self.last_sent = Some(thumb.to_vec());
    }
    pub fn changed_since_sent(&self, thumb: &[u8]) -> bool {
        match &self.last_sent {
            None => true,
            Some(p) => is_meaningful(&diff(p, thumb, THUMB_W)),
        }
    }
    pub fn reset(&mut self) {
        self.last_sent = None;
    }
    /// The thumbnail of the screen Claude last saw.
    pub fn last_sent(&self) -> Option<&[u8]> {
        self.last_sent.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thumb(v: u8) -> Vec<u8> {
        vec![v; (THUMB_W * THUMB_H) as usize]
    }
    fn with_box(base: u8, v: u8, x: u32, y: u32, s: u32) -> Vec<u8> {
        let mut t = thumb(base);
        for yy in y..y + s {
            for xx in x..x + s {
                t[(yy * THUMB_W + xx) as usize] = v;
            }
        }
        t
    }

    #[test]
    fn caret_blink_is_not_meaningful() {
        let a = thumb(200);
        let b = with_box(200, 0, 50, 50, 2); // 4 px
        assert!(!is_meaningful(&diff(&a, &b, THUMB_W)));
        let c = with_box(200, 0, 50, 30, 20); // a menu opened
        let d = diff(&a, &c, THUMB_W);
        assert!(is_meaningful(&d));
        assert_eq!(d.bbox, Some(Rect::new(50, 30, 20, 20)));
    }

    #[test]
    fn settles_after_quiet_window() {
        let base = thumb(100);
        let changed = with_box(100, 250, 0, 0, 40);
        let mut s = Settler::new(SettleConfig::FAST, 0, Some(base.clone()));
        assert_eq!(s.feed(40, &base), None);
        assert_eq!(s.feed(80, &changed), None); // change at 80
        assert_eq!(s.feed(120, &changed), None);
        assert_eq!(s.feed(200, &changed), None);
        let o = s.feed(250, &changed).unwrap();
        assert_eq!(o.by, SettledBy::Quiet);
        assert!(o.changed);
        assert_eq!(o.elapsed_ms, 250);
    }

    #[test]
    fn no_change_uses_grace_then_timeout_on_animation() {
        let base = thumb(100);
        let mut s = Settler::new(SettleConfig::FAST, 0, Some(base.clone()));
        let mut t = 0;
        let o = loop {
            t += 40;
            if let Some(o) = s.feed(t, &base) {
                break o;
            }
        };
        assert_eq!(o.by, SettledBy::NoChange);
        assert!(o.elapsed_ms >= 280 && o.elapsed_ms < 330);

        // Continuous full-screen animation (video) -> timeout.
        let mut s = Settler::new(SettleConfig::FAST, 0, Some(base));
        let mut t = 0;
        let o = loop {
            t += 40;
            let frame = thumb(if (t / 40) % 2 == 0 { 10 } else { 240 });
            if let Some(o) = s.feed(t, &frame) {
                break o;
            }
        };
        assert_eq!(o.by, SettledBy::Timeout);
    }

    #[test]
    fn change_tracker_skips_redundant_screens() {
        let mut ct = ChangeTracker::default();
        let a = thumb(10);
        assert!(ct.changed_since_sent(&a));
        ct.mark_sent(&a);
        assert!(!ct.changed_since_sent(&a));
        assert!(ct.changed_since_sent(&with_box(10, 200, 0, 0, 30)));
    }
}
