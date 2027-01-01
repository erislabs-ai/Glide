//! Canvas animation: Glide writes its ink with a pen.
//!
//! Text and labels are written on a glyph at a time behind a pen that pops
//! in, rides the writing tip, slides out to rest beside the finished ink and
//! (except for the reply under the mark) shrinks away. Shapes are drawn
//! along their stroke, panels fade and lift in and crossfade when they
//! change, edits rewrite only what changed, moves glide, removals fade.
//!
//! Platform-agnostic: the Windows overlay calls [`Animator::frames`] from its
//! animation timer and presents each output in the element's own layered
//! window; the preview tool composites the same outputs into a video.

use crate::canvas::{render_element_ex, reveal_len, stroke_len, text_block_width, Pen, Rendered, Reveal};
use crate::text::Fonts;
use glide_core::canvas::{Anchor, Background, CanvasOp, Element, Kind};
use glide_core::geometry::Rect;
use tiny_skia::{Pixmap, PixmapPaint, Transform};

/// Timings, seconds. Taken from frame-by-frame study of the reference
/// clips: the pen pops in over ~130-270 ms, text writes on at ~45 chars/s,
/// the dot slides ~10 px out and rests about a second before shrinking.
pub mod timing {
    pub const POP: f64 = 0.16;
    pub const WRITE_DELAY: f64 = 0.10;
    pub const CHARS_PER_S: f64 = 55.0;
    /// Long text speeds up so nothing takes longer than this to write.
    pub const MAX_WRITE: f64 = 0.9;
    pub const HOLD: f64 = 0.05;
    pub const DETACH: f64 = 0.18;
    pub const REST: f64 = 0.75;
    pub const SHRINK: f64 = 0.13;
    pub const DRAW_PX_PER_S: f64 = 1500.0;
    pub const DRAW_MIN: f64 = 0.25;
    pub const DRAW_MAX: f64 = 0.9;
    pub const PANEL_IN: f64 = 0.22;
    pub const XFADE: f64 = 0.18;
    pub const LEAVE: f64 = 0.16;
    pub const MOVE: f64 = 0.18;
    pub const REATTACH: f64 = 0.12;
    /// The shortest time the reply under the mark stays after it is
    /// written; longer replies stay longer (`reply_dwell_secs`), then the pen
    /// un-writes it (slow start, fast finish).
    pub const REPLY_VISIBLE: f64 = 5.0;
    pub const ERASE_MIN: f64 = 0.35;
    pub const ERASE_MAX: f64 = 0.9;
}
use timing::*;

/// Where the HUD is: centre x and the top of the slot under the chip, in
/// desktop px, and its DPI scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HudFrame {
    pub cx: f32,
    pub top: f32,
    pub scale: f32,
}

impl Default for HudFrame {
    fn default() -> Self {
        HudFrame { cx: 960.0, top: 88.0, scale: 1.0 }
    }
}

/// One changed element for the platform to present.
pub struct Output {
    pub id: String,
    /// New pixels, when they changed since the last frame.
    pub pm: Option<Pixmap>,
    pub x: i32,
    pub y: i32,
    pub alpha: f32,
    /// Fully faded out: destroy its window.
    pub gone: bool,
}

#[derive(Clone, Debug)]
enum Anim {
    Write {
        t0: f64,
        from: f32,
        rate: f64,
        total: usize,
        pop: bool,
        reattach: bool,
    },
    Draw {
        t0: f64,
        dur: f64,
    },
    Panel {
        t0: f64,
        prev: Option<(Pixmap, i32, i32)>,
        fresh: bool,
    },
    /// Finished.
    Static {
        pen: Option<Pen>,
    },
    /// The reply un-writes itself.
    Erase {
        t0: f64,
    },
}

struct Item {
    src: Element,
    e: Element,
    anim: Anim,
    /// Pen stays resting beside the ink (no longer used by default).
    persist_pen: bool,
    /// The reply: erases itself a while after it is written.
    auto_erase: bool,
    /// When the write (pen included) finished.
    done_at: Option<f64>,
    backdrop: Option<f32>,
    /// HUD reply: left edge relative to the HUD centre, logical px.
    left_dx: Option<f32>,
    moving: Option<(f64, f32, f32)>,
    leaving: Option<f64>,
    /// Last presented state, to skip unchanged frames.
    last: Option<(i32, i32, u16)>,
    dirty: bool,
    done: bool,
    cache: Option<(Pixmap, i32, i32)>,
}

#[derive(Default)]
pub struct Animator {
    items: Vec<Item>,
    hud: HudFrame,
}

fn ease_out_cubic(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}
fn ease_in_out(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}
/// Overshoot to ~1.12 then settle: the pen's pop.
fn ease_out_back(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    let (c1, c3) = (1.70158 * 0.9, 1.70158 * 0.9 + 1.0);
    1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
}

fn common_prefix_chars(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

/// Element with its position fields shifted, for "only moved" checks.
fn translated(e: &Element, dx: f32, dy: f32) -> Element {
    let mut t = e.clone();
    t.x += dx;
    t.y += dy;
    t.x2 += dx;
    t.y2 += dy;
    for p in &mut t.points {
        p.0 += dx;
        p.1 += dy;
    }
    t
}

fn same_content(a: &Element, b: &Element) -> bool {
    a.kind == b.kind
        && a.text == b.text
        && a.title == b.title
        && a.rows == b.rows
        && a.scores == b.scores
        && a.value == b.value
        && a.style == b.style
        && a.w == b.w
        && a.h == b.h
        && (a.x2 == b.x2 || (a.x2.is_nan() && b.x2.is_nan()))
        && (a.y2 == b.y2 || (a.y2.is_nan() && b.y2.is_nan()))
        && a.points == b.points
        && a.x == b.x
        && a.y == b.y
}

fn is_panel(k: Kind) -> bool {
    matches!(k, Kind::Card | Kind::Counter | Kind::Scoreboard | Kind::Table | Kind::Grid)
}

/// Pen state and reveal for a write at `t` seconds into it.
fn write_state(t: f64, from: f32, rate: f64, total: usize, pop: bool, reattach: bool, persist: bool) -> (f32, Option<Pen>, bool) {
    let wd = if pop {
        WRITE_DELAY
    } else if reattach {
        REATTACH
    } else {
        0.0
    };
    let chars = (from as f64 + rate * (t - wd).max(0.0)).min(total as f64) as f32;
    let write_end = wd + (total as f64 - from as f64).max(0.0) / rate;
    let scale = if pop { ease_out_back(t / POP) as f32 } else { 1.0 };
    if t < write_end + HOLD {
        let rest = if reattach && t < REATTACH { 1.0 - ease_in_out(t / REATTACH) as f32 } else { 0.0 };
        return (chars, Some(Pen { scale, rest }), false);
    }
    let td = t - write_end - HOLD;
    if td < DETACH {
        return (total as f32, Some(Pen { scale, rest: ease_in_out(td / DETACH) as f32 }), false);
    }
    if persist {
        return (total as f32, Some(Pen { scale: 1.0, rest: 1.0 }), true);
    }
    let tr = td - DETACH;
    if tr < REST {
        return (total as f32, Some(Pen { scale: 1.0, rest: 1.0 }), false);
    }
    if tr < REST + SHRINK {
        let s = 1.0 - ease_in_out((tr - REST) / SHRINK) as f32;
        return (total as f32, Some(Pen { scale: s, rest: 1.0 }), false);
    }
    (total as f32, None, true)
}

fn write_rate(remaining: usize) -> f64 {
    CHARS_PER_S.max(remaining as f64 / MAX_WRITE)
}

impl Animator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn ids(&self) -> Vec<String> {
        self.items.iter().map(|i| i.src.id.clone()).collect()
    }

    /// The HUD moved or changed DPI: elements hanging under it follow.
    /// A change of only the slot position (the transcript caption appeared
    /// or cleared) glides; a DPI change re-renders in place.
    pub fn set_hud(&mut self, f: HudFrame) {
        self.set_hud_at(f, f64::NAN)
    }

    /// [`Animator::set_hud`] with the current time, so moves can glide.
    pub fn set_hud_at(&mut self, f: HudFrame, now: f64) {
        if f == self.hud {
            return;
        }
        let glide = now.is_finite() && f.scale == self.hud.scale;
        self.hud = f;
        for i in 0..self.items.len() {
            if self.items[i].src.anchor == Anchor::Hud {
                let e = self.resolve(&self.items[i].src);
                let it = &mut self.items[i];
                let (dx, dy) = (e.x - it.e.x, e.y - it.e.y);
                it.e = e;
                it.dirty = true;
                if glide && it.cache.is_some() {
                    let (px, py) = match it.moving {
                        Some((t0, ox, oy)) => {
                            let r = 1.0 - ease_out_cubic((now - t0) / MOVE) as f32;
                            (ox * r, oy * r)
                        }
                        None => (0.0, 0.0),
                    };
                    it.moving = Some((now, px - dx, py - dy));
                } else {
                    it.cache = None;
                }
            }
        }
    }

    fn resolve(&self, src: &Element) -> Element {
        if src.anchor != Anchor::Hud {
            return src.clone();
        }
        let k = self.hud.scale;
        let mut e = src.clone();
        e.style.font_size *= k;
        e.style.stroke *= k;
        e.w *= k;
        e.x = self.hud.cx + src.x * k;
        e.y = self.hud.top + src.y * k;
        e
    }

    /// Apply a canvas change. `probe` returns the luminance (0..1) of the
    /// screen inside a desktop rectangle, for ink that adapts to the
    /// background; it is only called for new or rewritten auto-ink text.
    pub fn apply(&mut self, op: CanvasOp, now: f64, fonts: &Fonts, probe: &mut dyn FnMut(Rect) -> Option<f32>) {
        match op {
            CanvasOp::Upsert(e) => self.upsert(*e, now, fonts, probe),
            CanvasOp::Remove(id) => {
                if let Some(it) = self.items.iter_mut().find(|i| i.src.id == id) {
                    it.leaving.get_or_insert(now);
                    it.dirty = true;
                }
            }
            CanvasOp::Clear => {
                for it in &mut self.items {
                    it.leaving.get_or_insert(now);
                    it.dirty = true;
                }
            }
        }
    }

    fn probe_for(e: &Element, fonts: &Fonts, probe: &mut dyn FnMut(Rect) -> Option<f32>) -> Option<f32> {
        if !(e.style.auto_ink && e.style.background == Background::None && matches!(e.kind, Kind::Text | Kind::Label)) {
            return None;
        }
        let w = text_block_width(e, fonts).max(8.0);
        let left = match e.style.align {
            glide_core::canvas::Align::Left => e.x,
            glide_core::canvas::Align::Center => e.x - w / 2.0,
            glide_core::canvas::Align::Right => e.x - w,
        };
        let lines = e.text.lines().count().max(1) as f32;
        probe(Rect::new(left as i32, e.y as i32, w as i32, (e.style.font_size * 1.25 * lines) as i32))
    }

    fn fresh_anim(e: &Element, now: f64, fonts: &Fonts) -> Anim {
        match e.kind {
            Kind::Text | Kind::Label => {
                let total = reveal_len(e, fonts);
                Anim::Write { t0: now, from: 0.0, rate: write_rate(total), total, pop: true, reattach: false }
            }
            k if is_panel(k) => Anim::Panel { t0: now, prev: None, fresh: true },
            Kind::Highlight => Anim::Draw { t0: now, dur: 0.28 },
            _ => Anim::Draw { t0: now, dur: (stroke_len(e) as f64 / DRAW_PX_PER_S).clamp(DRAW_MIN, DRAW_MAX) },
        }
    }

    /// Characters currently written and whether the pen is out and resting.
    fn write_progress(it: &Item, now: f64) -> (f32, bool, bool) {
        match it.anim {
            Anim::Write { t0, from, rate, total, pop, reattach } => {
                let (c, pen, _) = write_state(now - t0, from, rate, total, pop, reattach, it.persist_pen);
                (c, pen.is_some(), pen.map(|p| p.rest > 0.5).unwrap_or(false))
            }
            _ => (f32::MAX, false, false),
        }
    }

    fn upsert(&mut self, src: Element, now: f64, fonts: &Fonts, probe: &mut dyn FnMut(Rect) -> Option<f32>) {
        let e = self.resolve(&src);
        let persist_pen = false;
        // The reply erases itself after a reading time, unless held.
        let auto_erase = src.anchor == Anchor::Hud && !src.hold;
        let k = self.hud.scale;
        let idx = self.items.iter().position(|i| i.src.id == src.id);
        let Some(idx) = idx.filter(|&i| self.items[i].leaving.is_none()) else {
            if let Some(i) = idx {
                self.items.remove(i);
            }
            // The reply is centred under the mark and grows out to both sides.
            let left_dx: Option<f32> = None;
            let backdrop = Self::probe_for(&e, fonts, probe);
            let anim = Self::fresh_anim(&e, now, fonts);
            self.items.push(Item { src, e, anim, persist_pen, auto_erase, done_at: None, backdrop, left_dx, moving: None, leaving: None, last: None, dirty: true, done: false, cache: None });
            return;
        };
        let (written, pen_out, resting) = Self::write_progress(&self.items[idx], now);
        let it = &mut self.items[idx];
        let old = it.e.clone();
        it.src = src;
        it.e = e.clone();
        it.dirty = true;
        it.done = false;
        it.done_at = None;
        it.auto_erase = auto_erase;
        if matches!(it.anim, Anim::Erase { .. }) {
            // A new reply while the old one erases: write it fresh.
            it.anim = Anim::Static { pen: None };
        }
        if let Some(dx) = it.left_dx {
            // Keep the reply's left edge fixed while it grows; recentre only
            // when it would run far past the middle.
            let half = text_block_width(&e, fonts) / 2.0 / k;
            if half > -dx + 60.0 {
                it.left_dx = Some(-half);
            }
        }
        if same_content(&old, &e) {
            return;
        }
        // Only moved: glide there.
        let (dx, dy) = (e.x - old.x, e.y - old.y);
        if same_content(&translated(&old, dx, dy), &e) {
            let (px, py) = match it.moving {
                Some((t0, ox, oy)) => {
                    let r = 1.0 - ease_out_cubic((now - t0) / MOVE) as f32;
                    (ox * r, oy * r)
                }
                None => (0.0, 0.0),
            };
            it.moving = Some((now, px - dx, py - dy));
            return;
        }
        match e.kind {
            Kind::Text | Kind::Label => {
                if old.style != e.style {
                    // Restyled ("make it red"): rewrite it in the new ink.
                    it.backdrop = Self::probe_for(&e, fonts, probe).or(it.backdrop);
                    let total = reveal_len(&e, fonts);
                    it.anim = Anim::Write { t0: now, from: 0.0, rate: write_rate(total), total, pop: !pen_out, reattach: false };
                } else {
                    // New words: keep what is written and continue from there.
                    let keep = (common_prefix_chars(&old.text, &e.text) as f32).min(written).max(0.0);
                    if old.text.is_empty() || keep == 0.0 {
                        it.backdrop = Self::probe_for(&e, fonts, probe).or(it.backdrop);
                    }
                    let total = reveal_len(&e, fonts);
                    let keep = keep.min(total as f32);
                    it.anim = Anim::Write { t0: now, from: keep.floor(), rate: write_rate(total.saturating_sub(keep as usize)), total, pop: !pen_out, reattach: resting };
                }
            }
            k if is_panel(k) => {
                let prev = it.cache.take();
                it.anim = Anim::Panel { t0: now, prev, fresh: false };
            }
            _ => {
                it.anim = Self::fresh_anim(&e, now, fonts);
            }
        }
        it.cache = None;
    }

    /// Anything still moving?
    pub fn busy(&self, now: f64) -> bool {
        self.items.iter().any(|it| it.leaving.is_some() || it.dirty || !it.done || it.moving.map(|(t0, _, _)| now - t0 < MOVE).unwrap_or(false))
    }

    /// Advance to `now`; returns the elements whose pixels, position or
    /// opacity changed. Items that finished fading out are dropped.
    pub fn frames(&mut self, now: f64, fonts: &Fonts) -> Vec<Output> {
        let hud_left = |it: &Item, hud: &HudFrame| it.left_dx.map(|d| hud.cx + d * hud.scale);
        let mut out = vec![];
        let hud = self.hud;
        for it in &mut self.items {
            let mut alpha = 1.0f32;
            let mut y_lift = 0.0f32;
            let mut pixels_change = it.dirty || it.cache.is_none();
            let mut rv = Reveal { backdrop: it.backdrop, left: hud_left(it, &hud), ..Reveal::default() };
            let mut compose: Option<(Pixmap, i32, i32, f32)> = None;
            match &it.anim {
                Anim::Write { t0, from, rate, total, pop, reattach } => {
                    let (chars, pen, done) = write_state(now - t0, *from, *rate, *total, *pop, *reattach, it.persist_pen);
                    rv.chars = Some(chars);
                    rv.pen = pen;
                    pixels_change = true;
                    if done {
                        it.done = true;
                    }
                }
                Anim::Draw { t0, dur } => {
                    let t = now - t0;
                    let pop = ease_out_back(t / POP) as f32;
                    let p = ease_out_cubic((t - 0.08).max(0.0) / dur) as f32;
                    rv.progress = p;
                    let end = 0.08 + dur;
                    rv.pen = if it.e.kind == Kind::Highlight {
                        None
                    } else if t < end {
                        Some(Pen { scale: pop, rest: 0.0 })
                    } else if t < end + DETACH {
                        Some(Pen { scale: 1.0, rest: ease_in_out((t - end) / DETACH) as f32 })
                    } else if t < end + DETACH + REST * 0.6 {
                        Some(Pen { scale: 1.0, rest: 1.0 })
                    } else if t < end + DETACH + REST * 0.6 + SHRINK {
                        Some(Pen { scale: 1.0 - ease_in_out((t - end - DETACH - REST * 0.6) / SHRINK) as f32, rest: 1.0 })
                    } else {
                        it.done = true;
                        None
                    };
                    pixels_change = true;
                }
                Anim::Panel { t0, prev, fresh } => {
                    let t = now - t0;
                    if *fresh {
                        let a = ease_out_cubic(t / PANEL_IN) as f32;
                        alpha = a;
                        y_lift = (1.0 - a) * 8.0 * hud.scale.max(1.0);
                        if t >= PANEL_IN {
                            it.done = true;
                        }
                    } else if let Some((pm, x, y)) = prev {
                        let a = ease_in_out(t / XFADE) as f32;
                        if t < XFADE {
                            compose = Some((pm.clone(), *x, *y, 1.0 - a));
                            pixels_change = true;
                        } else {
                            it.done = true;
                            pixels_change = true;
                        }
                    } else {
                        it.done = true;
                    }
                }
                Anim::Static { pen } => {
                    rv.pen = *pen;
                    it.done = true;
                    if it.auto_erase && it.leaving.is_none() {
                        // Keep ticking until it is time to erase.
                        it.done = false;
                        let done_at = *it.done_at.get_or_insert(now);
                        let pen_tail = HOLD + DETACH + REST + SHRINK;
                        let dwell = glide_core::canvas::reply_dwell_secs(&it.e.text).max(REPLY_VISIBLE);
                        if now - done_at >= (dwell - pen_tail).max(0.3) {
                            it.anim = Anim::Erase { t0: now };
                        }
                    }
                }
                Anim::Erase { t0 } => {
                    // The write played backwards: the pen pops back in at the
                    // end of the text and un-writes it (slow start, fast
                    // finish), the pill shrinking around it; then the pen
                    // shrinks away.
                    let total = reveal_len(&it.e, fonts) as f64;
                    let dur = (total / write_rate(total as usize)).clamp(ERASE_MIN, ERASE_MAX);
                    let t = now - t0;
                    let k = ((t - POP * 0.6) / dur).clamp(0.0, 1.0);
                    let erased = k * k * k;
                    rv.chars = Some((total * (1.0 - erased)) as f32);
                    let end = POP * 0.6 + dur;
                    let scale = if t < end { ease_out_back(t / POP) as f32 } else { 1.0 - ease_in_out((t - end) / SHRINK) as f32 };
                    rv.pen = (scale > 0.01).then_some(Pen { scale, rest: 0.0 });
                    if t >= end + SHRINK {
                        rv.chars = Some(0.0);
                        rv.pen = None;
                        it.leaving.get_or_insert(now);
                    }
                    pixels_change = true;
                }
            }
            if let Some(t0) = it.leaving {
                alpha *= 1.0 - ease_in_out((now - t0) / LEAVE) as f32;
            }
            let (mut mx, mut my) = (0.0f32, 0.0f32);
            if let Some((t0, ox, oy)) = it.moving {
                let r = 1.0 - ease_out_cubic((now - t0) / MOVE) as f32;
                (mx, my) = (ox * r, oy * r);
                if now - t0 >= MOVE {
                    it.moving = None;
                }
            }
            let gone = it.leaving.map(|t0| now - t0 >= LEAVE).unwrap_or(false);
            let mut new_pm = None;
            if pixels_change && !gone {
                if let Some(r) = render_element_ex(&it.e, fonts, &rv) {
                    let Rendered { pm, x, y } = r;
                    let (pm, x, y) = match compose {
                        Some((old, ox, oy, oa)) => crossfade(&old, ox, oy, &pm, x, y, oa),
                        None => (pm, x, y),
                    };
                    it.cache = Some((pm.clone(), x, y));
                    new_pm = Some(pm);
                }
                it.dirty = false;
            }
            if it.done && !matches!(it.anim, Anim::Static { .. } | Anim::Erase { .. }) {
                it.anim = Anim::Static { pen: rv.pen };
                if it.auto_erase {
                    it.done_at = Some(now);
                    it.done = false;
                }
            }
            let Some((_, cx, cy)) = it.cache.as_ref().map(|(p, x, y)| (p.width(), *x, *y)) else {
                continue;
            };
            let x = cx + mx.round() as i32;
            let y = cy + (my + y_lift).round() as i32;
            let a16 = (alpha.clamp(0.0, 1.0) * 1000.0) as u16;
            if new_pm.is_none() && !gone && it.last == Some((x, y, a16)) {
                continue;
            }
            it.last = Some((x, y, a16));
            out.push(Output { id: it.src.id.clone(), pm: new_pm, x, y, alpha: alpha.clamp(0.0, 1.0), gone });
        }
        self.items.retain(|it| !it.leaving.map(|t0| now - t0 >= LEAVE).unwrap_or(false));
        out
    }
}

/// Blend the previous pixels (fading out) under the new ones, in a frame
/// covering both.
fn crossfade(old: &Pixmap, ox: i32, oy: i32, new: &Pixmap, nx: i32, ny: i32, old_alpha: f32) -> (Pixmap, i32, i32) {
    let x0 = ox.min(nx);
    let y0 = oy.min(ny);
    let x1 = (ox + old.width() as i32).max(nx + new.width() as i32);
    let y1 = (oy + old.height() as i32).max(ny + new.height() as i32);
    let Some(mut pm) = Pixmap::new((x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32) else {
        return (new.clone(), nx, ny);
    };
    pm.draw_pixmap(ox - x0, oy - y0, old.as_ref(), &PixmapPaint { opacity: old_alpha, ..Default::default() }, Transform::identity(), None);
    pm.draw_pixmap(nx - x0, ny - y0, new.as_ref(), &PixmapPaint { opacity: 1.0 - old_alpha * 0.6, ..Default::default() }, Transform::identity(), None);
    (pm, x0, y0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glide_core::canvas::Canvas;
    use glide_core::geometry::CoordMap;
    use serde_json::json;

    fn map() -> CoordMap {
        CoordMap::new(Rect::new(0, 0, 1920, 1080), 1920, 1080)
    }

    #[test]
    fn pen_writes_then_rests_then_leaves() {
        let total = 19;
        let rate = write_rate(total);
        let (c0, p0, _) = write_state(0.05, 0.0, rate, total, true, false, false);
        assert_eq!(c0, 0.0);
        assert!(p0.unwrap().scale > 0.3);
        let (c1, p1, _) = write_state(0.3, 0.0, rate, total, true, false, false);
        assert!(c1 > 5.0 && c1 < 19.0 && p1.unwrap().rest == 0.0);
        let end = WRITE_DELAY + total as f64 / rate;
        let (c2, p2, _) = write_state(end + HOLD + DETACH + 0.1, 0.0, rate, total, true, false, false);
        assert_eq!((c2, p2.unwrap().rest), (19.0, 1.0));
        let (_, p3, done) = write_state(end + 3.0, 0.0, rate, total, true, false, false);
        assert!(p3.is_none() && done);
        // The reply keeps its dot.
        let (_, p4, done) = write_state(end + 3.0, 0.0, rate, total, true, false, true);
        assert!(p4.is_some() && done);
        // Long text never takes much longer than MAX_WRITE.
        assert!(400.0 / write_rate(400) <= MAX_WRITE + 1e-9);
    }

    #[test]
    fn animator_writes_rewrites_moves_and_fades() {
        let fonts = Fonts::new();
        let mut c = Canvas::default();
        let mut a = Animator::new();
        let mut probe = |_r: Rect| Some(0.9f32);
        let (e, _) = c.apply_draw(&json!({"kind":"label","text":"Luke","x":400,"y":300}), &map(), 0).unwrap();
        a.apply(CanvasOp::Upsert(Box::new(e.clone())), 0.0, &fonts, &mut probe);
        let f = a.frames(0.0, &fonts);
        assert_eq!(f.len(), 1);
        assert!(f[0].pm.is_some());
        let size0 = {
            let p = f[0].pm.as_ref().unwrap();
            (p.width(), p.height(), f[0].x, f[0].y)
        };
        // Mid-write frames keep the same window size and position.
        let f = a.frames(0.2, &fonts);
        let p = f[0].pm.as_ref().unwrap();
        assert_eq!((p.width(), p.height(), f[0].x, f[0].y), size0);
        assert!(a.busy(0.2));
        // After the pen leaves, nothing changes any more.
        let _ = a.frames(3.0, &fonts);
        assert!(a.frames(3.1, &fonts).is_empty());
        assert!(!a.busy(3.2));
        // "Luke 0" -> "Luke 1": only the changed part is rewritten.
        let (e2, _) = c.apply_draw(&json!({"id": e.id, "text":"Luke 1"}), &map(), 0).unwrap();
        a.apply(CanvasOp::Upsert(Box::new(e2.clone())), 4.0, &fonts, &mut probe);
        match &a.items[0].anim {
            Anim::Write { from, .. } => assert_eq!(*from, 4.0),
            _ => panic!("expected a write"),
        }
        // Move only: no rewrite, just a glide.
        let _ = a.frames(6.0, &fonts);
        let (e3, _) = c.apply_draw(&json!({"id": e.id, "x":500,"y":300}), &map(), 0).unwrap();
        a.apply(CanvasOp::Upsert(Box::new(e3)), 7.0, &fonts, &mut probe);
        assert!(a.items[0].moving.is_some());
        // Remove fades, then the item is gone.
        a.apply(CanvasOp::Remove(e.id.clone()), 8.0, &fonts, &mut probe);
        let f = a.frames(8.0 + LEAVE + 0.01, &fonts);
        assert!(f.iter().any(|o| o.gone));
        assert!(a.is_empty());
    }

    #[test]
    fn reply_is_centred_under_the_hud_and_grows_both_ways() {
        let fonts = Fonts::new();
        let mut c = Canvas::default();
        let mut a = Animator::new();
        a.set_hud(HudFrame { cx: 1000.0, top: 100.0, scale: 1.5 });
        let mut probe = |_r: Rect| None;
        let r = c.set_reply("Yes, I can", true);
        a.apply(CanvasOp::Upsert(Box::new(r)), 0.0, &fonts, &mut probe);
        let f = a.frames(0.1, &fonts);
        let x_first = f[0].x;
        assert!(x_first < 1000 && f[0].y < 100);
        let r = c.set_reply("Yes, I can hear you", false);
        a.apply(CanvasOp::Upsert(Box::new(r)), 0.2, &fonts, &mut probe);
        let f = a.frames(0.3, &fonts);
        assert!(f[0].x < x_first, "longer text extends to the left as well");
        // Mid-write, the pill is symmetric around the HUD centre.
        let pm = f[0].pm.as_ref().unwrap();
        let row = (pm.height() / 2) as usize;
        let w = pm.width() as usize;
        let dark: Vec<usize> = (0..w).filter(|&x| { let p = &pm.data()[(row * w + x) * 4..][..4]; p[3] > 200 && p[0] < 40 }).collect();
        let (l, rr) = (*dark.first().unwrap() as f32 + f[0].x as f32, *dark.last().unwrap() as f32 + f[0].x as f32);
        assert!(((l + rr) / 2.0 - 1000.0).abs() < 12.0, "pill centre {} vs 1000", (l + rr) / 2.0);
    }

    #[test]
    fn reply_dot_leaves_then_the_reply_erases_itself() {
        let fonts = Fonts::new();
        let mut c = Canvas::default();
        let mut a = Animator::new();
        a.set_hud(HudFrame { cx: 960.0, top: 110.0, scale: 1.25 });
        let r = c.set_reply("Playing again.", true);
        a.apply(CanvasOp::Upsert(Box::new(r)), 0.0, &fonts, &mut |_r| None);
        let mut t = 0.0;
        let mut gone_at = None;
        while t < 10.0 {
            for o in a.frames(t, &fonts) {
                if o.gone {
                    gone_at.get_or_insert(t);
                }
            }
            t += 1.0 / 30.0;
        }
        let write_end = WRITE_DELAY + 14.0 / write_rate(14);
        let g = gone_at.expect("the reply erases itself");
        // A short reply is readable for 5 s (0.5.7: 2 s), then a short erase.
        assert!(g > write_end + REPLY_VISIBLE && g < write_end + REPLY_VISIBLE + ERASE_MAX + 0.6, "gone at {g}, written at {write_end}");
        assert!(a.is_empty());

        // A longer reply stays longer: about three words a second.
        let long = "The pilot starts on the eighth of April and runs on weekdays from seven to seven, except Wednesdays from nine.";
        let mut a = Animator::new();
        a.set_hud(HudFrame { cx: 960.0, top: 110.0, scale: 1.25 });
        a.apply(CanvasOp::Upsert(Box::new(c.set_reply(long, true))), 0.0, &fonts, &mut |_r| None);
        let (mut t, mut gone_at) = (0.0, None);
        while t < 20.0 {
            if a.frames(t, &fonts).iter().any(|o| o.gone) {
                gone_at.get_or_insert(t);
            }
            t += 1.0 / 30.0;
        }
        let g = gone_at.expect("erased eventually");
        assert!(g > glide_core::canvas::reply_dwell_secs(long) && g > 8.0, "gone at {g}");

        // "Keep it": a held reply is never erased.
        let mut a = Animator::new();
        a.set_hud(HudFrame { cx: 960.0, top: 110.0, scale: 1.25 });
        a.apply(CanvasOp::Upsert(Box::new(c.set_reply("Keep this one.", true))), 0.0, &fonts, &mut |_r| None);
        a.apply(CanvasOp::Upsert(Box::new(c.hold_reply(true).unwrap())), 0.5, &fonts, &mut |_r| None);
        let mut t = 0.5;
        while t < 30.0 {
            assert!(!a.frames(t, &fonts).iter().any(|o| o.gone), "held reply erased at {t}");
            t += 1.0 / 10.0;
        }
    }
}
