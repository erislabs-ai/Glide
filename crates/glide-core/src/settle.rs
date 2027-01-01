//! Adaptive UI settling (0.5.5).
//!
//! After an action Glide waits until the screen has reacted and stopped
//! changing before it looks again. The 0.5.4 settler (`perception::Settler`)
//! compares whole 160x90 thumbnails, so anything that moves on its own (a
//! playing video, an animated ad) keeps it waiting until its 2.5-3 s cap.
//! This one adds, each behind its own switch:
//!
//! * **Motion mask**: cells (8x8 thumbnail pixels) that were already moving
//!   before the action are judged separately: their usual motion is ignored,
//!   but a change far larger than it still counts, and so does the area
//!   going still (the video replaced by a page, or paused). Motion the action itself starts (a video it set playing) is
//!   masked only after it has run continuously for 900 ms.
//! * **OS signals**: a busy or app-starting cursor, or a hung window, blocks
//!   settling (and extends the cap by 2 s); busy ending, or the foreground
//!   window or keyboard focus changing, counts as a change. Signals only ever
//!   lengthen a wait: browsers never look busy, so "no activity" is not
//!   treated as "ready".
//! * **Fast sampling**: every 25 ms during the first 600 ms, when changes
//!   come quickly, then every 40 ms as before.
//!
//! Safe fallbacks: when more than half the screen is moving (fullscreen video,
//! games) the mask is dropped and the 0.5.4 full-frame logic applies, caps
//! included; while the OS reports busy, only the (extended) cap ends a wait;
//! with background motion masked, "nothing happened" needs at least 900 ms
//! (a slow navigation must not be missed because the motion was hidden).
//! With every switch off this behaves exactly like the 0.5.4 settler.

use crate::perception::{is_meaningful, SettleConfig, SettledBy, ThumbDiff, THUMB_H, THUMB_W};
use std::collections::VecDeque;

pub const CELL: usize = 8;
pub const COLS: usize = THUMB_W as usize / CELL; // 20
pub const ROWS: usize = (THUMB_H as usize).div_ceil(CELL); // 12
pub const NCELLS: usize = COLS * ROWS;
const PIXEL_THRESHOLD: u8 = 14;
/// More than this share of the screen moving: too uncertain to mask.
const MAX_MASK_COVERAGE: f32 = 0.5;
/// Motion started by the action is masked only after running this long.
const AMBIENT_AFTER_MS: u64 = 900;
/// "Nothing happened" needs at least this long while motion is masked.
const MASKED_GRACE_MS: u64 = 900;
/// Extra wait allowed while the OS reports busy.
const BUSY_EXTRA_MS: u64 = 2000;
/// Fast sampling window and intervals.
const FAST_WINDOW_MS: u64 = 600;
pub const FAST_INTERVAL_MS: u64 = 25;
pub const BASE_INTERVAL_MS: u64 = 40;

/// Which optimisations are on (all on by default; config can turn each off).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettleOpts {
    pub motion_mask: bool,
    pub os_signals: bool,
    pub fast_sampling: bool,
}

impl SettleOpts {
    pub const ALL: SettleOpts = SettleOpts { motion_mask: true, os_signals: true, fast_sampling: true };
    pub const NONE: SettleOpts = SettleOpts { motion_mask: false, os_signals: false, fast_sampling: false };
}

impl Default for SettleOpts {
    fn default() -> Self {
        SettleOpts::ALL
    }
}

/// Readiness hints from the OS (Windows: cursor shape, foreground window,
/// GUI thread focus, hung-window check). Ids are opaque handles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UiSignals {
    /// Wait or app-starting cursor.
    pub busy: bool,
    /// The foreground window is not responding.
    pub hung: bool,
    pub foreground: u64,
    pub focus: u64,
}

/// Per-cell change between two thumbnails.
struct Cells {
    mean: Vec<f32>,
    changed: Vec<u16>,
}

fn cells(a: &[u8], b: &[u8]) -> Cells {
    let w = THUMB_W as usize;
    let mut sum = vec![0u32; NCELLS];
    let mut n = vec![0u32; NCELLS];
    let mut changed = vec![0u16; NCELLS];
    for (i, (&p, &q)) in a.iter().zip(b).enumerate() {
        let c = (i / w / CELL) * COLS + (i % w) / CELL;
        let d = p.abs_diff(q);
        sum[c] += d as u32;
        n[c] += 1;
        if d > PIXEL_THRESHOLD {
            changed[c] += 1;
        }
    }
    Cells { mean: sum.iter().zip(&n).map(|(s, n)| if *n == 0 { 0.0 } else { *s as f32 / *n as f32 }).collect(), changed }
}

/// Cells that move on their own, with how much they move.
#[derive(Clone, Debug, PartialEq)]
pub struct MotionMask {
    level: Vec<f32>,
}

impl MotionMask {
    pub fn empty() -> Self {
        MotionMask { level: vec![0.0; NCELLS] }
    }
    /// Motion seen across consecutive frames (taken with no action between).
    pub fn from_frames(frames: &[&[u8]]) -> Self {
        let mut m = MotionMask::empty();
        for w in frames.windows(2) {
            if w[0].len() != w[1].len() || w[0].is_empty() {
                continue;
            }
            let c = cells(w[0], w[1]);
            for i in 0..NCELLS {
                if c.changed[i] >= 2 {
                    m.level[i] = m.level[i].max(c.mean[i]);
                }
            }
        }
        m
    }
    pub fn moving(&self, i: usize) -> bool {
        self.level[i] > 0.0
    }
    pub fn count(&self) -> usize {
        self.level.iter().filter(|l| **l > 0.0).count()
    }
    pub fn coverage(&self) -> f32 {
        self.count() as f32 / NCELLS as f32
    }
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }
    pub fn union(&mut self, o: &MotionMask) {
        for (a, b) in self.level.iter_mut().zip(&o.level) {
            *a = a.max(*b);
        }
    }
}

/// How one sample compares with the previous one.
#[derive(Debug)]
pub struct Change {
    /// A meaningful change outside the moving cells.
    pub meaningful: bool,
    /// Moving cells changed far more than their usual motion.
    pub anomalous: bool,
    /// Share of the moving cells that changed at all (None: no mask).
    pub masked_active: Option<f32>,
    /// Cells with any visible change (for spotting continuous motion).
    pub cells: Vec<bool>,
    pub means: Vec<f32>,
}

pub fn classify(a: &[u8], b: &[u8], mask: Option<&MotionMask>) -> Change {
    let c = cells(a, b);
    let total_px = a.len().max(1) as f32;
    let mut changed_px = 0u32;
    let mut abs_sum = 0f32;
    let mut moving = 0usize;
    let mut odd = 0usize;
    let mut active = 0usize;
    for i in 0..NCELLS {
        let area = cell_area(i) as f32;
        match mask {
            Some(m) if m.moving(i) => {
                moving += 1;
                if c.changed[i] >= 2 {
                    active += 1;
                }
                let lvl = m.level[i];
                if c.changed[i] >= 8 && c.mean[i] > (lvl * 3.0).max(lvl + 20.0) {
                    odd += 1;
                }
            }
            _ => {
                changed_px += c.changed[i] as u32;
                abs_sum += c.mean[i] * area;
            }
        }
    }
    let d = ThumbDiff { changed_fraction: changed_px as f32 / total_px, mean_abs: abs_sum / total_px, bbox: None };
    let anomalous = moving > 0 && odd >= 2.max((moving as f32 * 0.25).ceil() as usize);
    let masked_active = (moving > 0).then(|| active as f32 / moving as f32);
    Change { meaningful: is_meaningful(&d), anomalous, masked_active, cells: c.changed.iter().map(|n| *n >= 2).collect(), means: c.mean }
}

fn cell_area(i: usize) -> usize {
    let row = i / COLS;
    let h = (THUMB_H as usize - row * CELL).min(CELL);
    CELL * h
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outcome {
    pub by: SettledBy,
    /// Since the (latest) action.
    pub elapsed_ms: u64,
    pub changed: bool,
    pub samples: u32,
    /// A motion mask was in use.
    pub masked: bool,
    /// Too much of the screen was moving to mask: 0.5.4 logic was used.
    pub uncertain: bool,
    /// The OS reported busy at some point.
    pub busy: bool,
}

pub struct AdaptiveSettler {
    cfg: SettleConfig,
    opts: SettleOpts,
    start_ms: u64,
    prev: Option<Vec<u8>>,
    mask: Option<MotionMask>,
    uncertain: bool,
    ambient: bool,
    last_change_ms: Option<u64>,
    last_busy_ms: Option<u64>,
    busy_seen: bool,
    sig_prev: Option<UiSignals>,
    was_busy: bool,
    /// Consecutive samples in which the moving area did not move.
    still_run: u32,
    ring: VecDeque<(Vec<bool>, Vec<f32>)>,
    tail: VecDeque<Vec<u8>>,
    samples: u32,
}

impl AdaptiveSettler {
    /// `baseline`: the screen just before the action. `mask`: motion seen
    /// before it (ignored unless the motion-mask switch is on). `sig0`: OS
    /// signals just before it.
    pub fn new(cfg: SettleConfig, opts: SettleOpts, start_ms: u64, baseline: Option<Vec<u8>>, mask: Option<MotionMask>, sig0: Option<UiSignals>) -> Self {
        let mut s = AdaptiveSettler {
            cfg,
            opts,
            start_ms,
            prev: baseline,
            mask: None,
            uncertain: false,
            ambient: false,
            last_change_ms: None,
            last_busy_ms: None,
            busy_seen: false,
            sig_prev: if opts.os_signals { sig0 } else { None },
            was_busy: false,
            still_run: 0,
            ring: VecDeque::new(),
            tail: VecDeque::new(),
            samples: 0,
        };
        if opts.motion_mask {
            if let Some(m) = mask.filter(|m| !m.is_empty()) {
                if m.coverage() > MAX_MASK_COVERAGE {
                    s.uncertain = true;
                } else {
                    s.mask = Some(m);
                }
            }
        }
        s
    }

    /// Another action was chained onto this settle at `t_ms` (no wait
    /// between them): time limits now count from it, and it needs a fresh
    /// quiet window.
    pub fn extend(&mut self, t_ms: u64, cfg: SettleConfig) {
        self.start_ms = t_ms;
        self.cfg = SettleConfig { quiet_ms: self.cfg.quiet_ms.max(cfg.quiet_ms), grace_ms: self.cfg.grace_ms.max(cfg.grace_ms), timeout_ms: self.cfg.timeout_ms.max(cfg.timeout_ms) };
        if self.last_change_ms.is_some() {
            self.last_change_ms = Some(t_ms);
        }
    }

    pub fn grace_ms(&self) -> u64 {
        self.cfg.grace_ms
    }

    /// When to take the next sample.
    pub fn interval_ms(&self, now_ms: u64) -> u64 {
        if self.opts.fast_sampling && now_ms.saturating_sub(self.start_ms) < FAST_WINDOW_MS {
            FAST_INTERVAL_MS
        } else {
            BASE_INTERVAL_MS
        }
    }

    fn quiet_grace(&self) -> (u64, u64) {
        // Motion is being masked: less is known, so wait longer before
        // concluding the action had no visible effect.
        let g = if self.mask.is_some() { self.cfg.grace_ms.max(MASKED_GRACE_MS) } else { self.cfg.grace_ms };
        (self.cfg.quiet_ms, g)
    }

    pub fn feed(&mut self, t_ms: u64, thumb: &[u8], sig: Option<UiSignals>) -> Option<Outcome> {
        self.samples += 1;
        let elapsed = t_ms.saturating_sub(self.start_ms);
        if let Some(prev) = &self.prev {
            if prev.len() == thumb.len() {
                let ch = classify(prev, thumb, self.mask.as_ref());
                if ch.meaningful || ch.anomalous {
                    self.last_change_ms = Some(t_ms);
                }
                // The moving area went still for three samples: the video was
                // replaced or paused. Count it, so what replaced it can draw.
                // (A false alarm only adds one quiet window.)
                match ch.masked_active {
                    Some(a) if a < 0.1 => {
                        self.still_run += 1;
                        if self.still_run == 3 {
                            self.last_change_ms = Some(t_ms);
                        }
                    }
                    Some(_) => self.still_run = 0,
                    None => {}
                }
                self.ring.push_back((ch.cells, ch.means));
                if self.ring.len() > 16 {
                    self.ring.pop_front();
                }
            }
        }
        self.prev = Some(thumb.to_vec());
        self.tail.push_back(thumb.to_vec());
        if self.tail.len() > 4 {
            self.tail.pop_front();
        }

        if self.opts.os_signals {
            if let Some(s) = sig {
                if s.busy || s.hung {
                    self.last_busy_ms = Some(t_ms);
                    self.busy_seen = true;
                } else if self.was_busy {
                    // Busy just ended: give what it was doing time to draw.
                    self.last_change_ms = Some(t_ms);
                }
                self.was_busy = s.busy || s.hung;
                if let Some(p) = self.sig_prev {
                    if p.foreground != s.foreground || p.focus != s.focus {
                        // A window came up or focus moved: let it draw.
                        self.last_change_ms = Some(t_ms);
                    }
                }
                self.sig_prev = Some(s);
            }
        }

        let timeout = self.cfg.timeout_ms + if self.busy_seen { BUSY_EXTRA_MS } else { 0 };
        let out = |s: &Self, by| Some(Outcome { by, elapsed_ms: elapsed, changed: s.last_change_ms.is_some(), samples: s.samples, masked: s.mask.is_some(), uncertain: s.uncertain, busy: s.busy_seen });
        if elapsed >= timeout {
            return out(self, SettledBy::Timeout);
        }
        if self.last_busy_ms == Some(t_ms) {
            return None; // the OS says it is still working
        }

        // Motion the action started (a video it set playing): mask it once it
        // has run continuously for a while.
        if self.opts.motion_mask && !self.uncertain && !self.ambient && elapsed >= AMBIENT_AFTER_MS && self.ring.len() >= 12 {
            let n = self.ring.len() as f32;
            let mut m = MotionMask::empty();
            for i in 0..NCELLS {
                let hits = self.ring.iter().filter(|(c, _)| c[i]).count() as f32;
                if hits / n >= 0.6 {
                    m.level[i] = self.ring.iter().map(|(_, means)| means[i]).fold(0.0, f32::max).max(0.5);
                }
            }
            if !m.is_empty() {
                let mut all = self.mask.clone().unwrap_or_else(MotionMask::empty);
                all.union(&m);
                if all.coverage() <= MAX_MASK_COVERAGE {
                    self.mask = Some(all);
                    self.ambient = true;
                    self.last_change_ms = Some(t_ms); // judge quiet afresh, outside it
                } else {
                    self.uncertain = true;
                }
            }
        }

        let (quiet, grace) = self.quiet_grace();
        match self.last_change_ms {
            Some(lc) if t_ms.saturating_sub(lc) >= quiet => out(self, if self.ambient { SettledBy::Ambient } else { SettledBy::Quiet }),
            None if elapsed >= grace => out(self, SettledBy::NoChange),
            _ => None,
        }
    }

    /// The last thumbnail sampled.
    pub fn last_thumb(&self) -> Option<&[u8]> {
        self.tail.back().map(|v| v.as_slice())
    }

    /// Motion still present at the end (a hint for the next action's mask).
    pub fn tail_mask(&self) -> Option<MotionMask> {
        let frames: Vec<&[u8]> = self.tail.iter().map(|v| v.as_slice()).collect();
        let m = MotionMask::from_frames(&frames);
        (!m.is_empty()).then_some(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perception::{SettleConfig, Settler};

    const W: usize = THUMB_W as usize;

    fn screen(v: u8) -> Vec<u8> {
        vec![v; (THUMB_W * THUMB_H) as usize]
    }
    fn paint(t: &mut [u8], x: usize, y: usize, w: usize, h: usize, f: impl Fn(usize, usize) -> u8) {
        for yy in y..(y + h).min(THUMB_H as usize) {
            for xx in x..(x + w).min(W) {
                t[yy * W + xx] = f(xx, yy);
            }
        }
    }
    /// A "video" in a 64x40 box whose texture shifts every frame.
    fn video(t: &mut [u8], frame: u64) {
        paint(t, 8, 8, 64, 40, |x, y| (((x + y + frame as usize * 7) % 23) * 9 + 20) as u8);
    }

    fn run(s: &mut AdaptiveSettler, from: u64, scene: impl Fn(u64) -> Vec<u8>, sig: impl Fn(u64) -> Option<UiSignals>) -> Outcome {
        let mut t = from;
        loop {
            t += s.interval_ms(t);
            if let Some(o) = s.feed(t, &scene(t), sig(t)) {
                return o;
            }
            assert!(t < 20_000);
        }
    }

    #[test]
    fn all_off_matches_the_old_settler() {
        let scene = |t: u64| {
            let mut s = screen(200);
            if t >= 100 {
                paint(&mut s, 40, 30, 40, 20, |_, _| 10);
            }
            s
        };
        let mut old = Settler::new(SettleConfig::FAST, 0, Some(scene(0)));
        let mut new = AdaptiveSettler::new(SettleConfig::FAST, SettleOpts::NONE, 0, Some(scene(0)), None, None);
        let mut t = 0;
        loop {
            t += 40;
            let a = old.feed(t, &scene(t));
            let b = new.feed(t, &scene(t), None);
            assert_eq!(a.map(|o| (o.by, o.elapsed_ms)), b.map(|o| (o.by, o.elapsed_ms)));
            if a.is_some() {
                break;
            }
        }
    }

    #[test]
    fn video_playing_elsewhere_no_longer_holds_the_wait() {
        // A menu opens at 80 ms while a video plays.
        let scene = |t: u64| {
            let mut s = screen(220);
            video(&mut s, t / 33);
            if t >= 80 {
                paint(&mut s, 100, 20, 40, 50, |_, _| 30);
            }
            s
        };
        let mask = MotionMask::from_frames(&[&scene(0)[..], &scene(40)[..]]);
        assert!(mask.count() > 10 && mask.coverage() < 0.5);
        let mut old = AdaptiveSettler::new(SettleConfig::FAST, SettleOpts::NONE, 0, Some(scene(40)), None, None);
        let o = run(&mut old, 40, scene, |_| None);
        assert_eq!(o.by, SettledBy::Timeout);
        let mut new = AdaptiveSettler::new(SettleConfig::FAST, SettleOpts { motion_mask: true, ..SettleOpts::NONE }, 40, Some(scene(40)), Some(mask), None);
        let o = run(&mut new, 40, scene, |_| None);
        assert_eq!(o.by, SettledBy::Quiet);
        assert!(o.elapsed_ms < 300, "{o:?}");
    }

    #[test]
    fn a_big_change_inside_the_moving_area_still_counts() {
        // The video is replaced by a page at 200 ms (navigation).
        let scene = |t: u64| {
            let mut s = screen(220);
            if t < 200 {
                video(&mut s, t / 33);
            } else {
                paint(&mut s, 8, 8, 64, 40, |_, _| 250);
                paint(&mut s, 12, 12, 50, 4, |_, _| 0);
            }
            s
        };
        let mask = MotionMask::from_frames(&[&scene(0)[..], &scene(40)[..]]);
        let mut s = AdaptiveSettler::new(SettleConfig::FAST, SettleOpts { motion_mask: true, ..SettleOpts::NONE }, 40, Some(scene(40)), Some(mask), None);
        let o = run(&mut s, 40, scene, |_| None);
        // Settles only after the page has replaced the video.
        assert!(o.changed && o.elapsed_ms >= 200, "{o:?}");
        assert!(o.elapsed_ms < 500, "{o:?}");
    }

    #[test]
    fn mostly_moving_screen_falls_back_to_the_old_logic() {
        let scene = |t: u64| {
            let mut s = screen(0);
            paint(&mut s, 0, 0, W, THUMB_H as usize, |x, y| (((x * 3 + y + (t / 33) as usize * 5) % 31) * 8) as u8);
            s
        };
        let mask = MotionMask::from_frames(&[&scene(0)[..], &scene(40)[..]]);
        let mut s = AdaptiveSettler::new(SettleConfig::FAST, SettleOpts::ALL, 40, Some(scene(40)), Some(mask), None);
        let o = run(&mut s, 40, scene, |_| None);
        assert!(o.uncertain);
        assert_eq!(o.by, SettledBy::Timeout);
    }

    #[test]
    fn motion_the_action_started_is_masked_after_it_runs_a_while() {
        // Clicking play starts a video at 60 ms; nothing else changes.
        let scene = |t: u64| {
            let mut s = screen(220);
            if t >= 60 {
                video(&mut s, t / 33);
            }
            s
        };
        let mut s = AdaptiveSettler::new(SettleConfig::FAST, SettleOpts { motion_mask: true, ..SettleOpts::NONE }, 0, Some(scene(0)), None, None);
        let o = run(&mut s, 0, scene, |_| None);
        assert_eq!(o.by, SettledBy::Ambient);
        assert!(o.elapsed_ms < 1300, "{o:?}");
        // ...and the next action knows about it.
        assert!(s.tail_mask().map(|m| m.count() > 10).unwrap_or(false));
    }

    #[test]
    fn busy_cursor_holds_the_wait_and_extends_the_cap() {
        // An app is starting: app-starting cursor until its window appears
        // at 3.6 s (well past the 3 s cap).
        let scene = |t: u64| {
            let mut s = screen(200);
            if t >= 3600 {
                paint(&mut s, 20, 10, 120, 70, |_, _| 240);
            }
            s
        };
        let sig = |t: u64| Some(UiSignals { busy: t < 3600, foreground: if t >= 3600 { 2 } else { 1 }, ..Default::default() });
        let mut s = AdaptiveSettler::new(SettleConfig::SLOW, SettleOpts::ALL, 0, Some(scene(0)), None, sig(0));
        let o = run(&mut s, 0, scene, sig);
        assert!(o.busy && o.changed && o.elapsed_ms >= 3600, "{o:?}");
        // Without signals the old cap returns before the window appears.
        let mut s = AdaptiveSettler::new(SettleConfig::SLOW, SettleOpts::NONE, 0, Some(scene(0)), None, None);
        assert!(run(&mut s, 0, scene, sig).elapsed_ms < 3600);
    }

    #[test]
    fn fast_sampling_then_back_off() {
        let s = AdaptiveSettler::new(SettleConfig::FAST, SettleOpts::ALL, 1000, None, None, None);
        assert_eq!(s.interval_ms(1100), 25);
        assert_eq!(s.interval_ms(1700), 40);
        let s = AdaptiveSettler::new(SettleConfig::FAST, SettleOpts::NONE, 1000, None, None, None);
        assert_eq!(s.interval_ms(1100), 40);
    }
}
