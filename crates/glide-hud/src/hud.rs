//! The HUD: mark, state chip, caption pill, confirmation buttons and an
//! optional history card, anchored bottom-centre in a fixed-size canvas.
//!
//! Rendering is split into a layout pass and a paint pass (z-order: history,
//! mark, chip, caption). Expensive pieces (the mark with its shadow, caption
//! pills, chip backgrounds) are cached as sprites, so an animation frame is
//! mostly blits plus a few waveform bars.

use crate::icons::{self, Icon};
use crate::shapes::{circle, pill, shadow, solid, squircle};
use crate::text::{Fonts, Weight};
use crate::theme::*;
use std::collections::HashMap;
use tiny_skia::{RadialGradient, Color, FillRule, GradientStop, LineJoin, LinearGradient, Paint, PathBuilder, Pixmap, PixmapPaint, Point, SpreadMode, Stroke, Transform};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HudState {
    Idle,
    Listening,
    Thinking,
    Acting,
    Speaking,
    Confirming,
    Muted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    User,
    Glide,
    Note,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HitTarget {
    Mark,
    Stop,
    Caption,
    Allow,
    Deny,
    History,
}

#[derive(Clone, Debug)]
pub struct HudModel {
    pub state: HudState,
    /// Short state label shown in the chip ("Listening", "Clicking Send").
    pub chip: String,
    pub caption: String,
    pub caption_role: Role,
    /// 0..1, for fades.
    pub caption_alpha: f32,
    /// Mic or speaker level, 0..1.
    pub level: f32,
    /// Animation clock, seconds.
    pub t: f32,
    pub history: Vec<(Role, String)>,
    pub show_history: bool,
    pub hover: Option<HitTarget>,
    /// Hint text shown on hover while idle.
    pub idle_hint: String,
    /// Observation mode is active (purpose shown in the chip).
    pub watching: Option<String>,
}

impl Default for HudModel {
    fn default() -> Self {
        HudModel {
            state: HudState::Idle,
            chip: String::new(),
            caption: String::new(),
            caption_role: Role::Glide,
            caption_alpha: 1.0,
            level: 0.0,
            t: 0.0,
            history: vec![],
            show_history: false,
            hover: None,
            idle_hint: "Alt+C to talk".into(),
            watching: None,
        }
    }
}

impl HudModel {
    /// Does this model need continuous frames (animation)?
    pub fn animating(&self) -> bool {
        matches!(self.state, HudState::Listening | HudState::Speaking | HudState::Thinking | HudState::Acting) || self.watching.is_some()
    }
}

#[derive(Clone, Debug, Default)]
pub struct HudLayout {
    pub w: u32,
    pub h: u32,
    /// Hit regions in canvas pixels.
    pub hits: Vec<(HitTarget, [f32; 4])>,
}

impl HudLayout {
    pub fn hit(&self, x: f32, y: f32) -> Option<HitTarget> {
        self.hits.iter().rev().find(|(_, r)| x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]).map(|(t, _)| *t)
    }
}

/// Canvas size in device pixels for a DPI scale. Fixed so the window never
/// needs resizing while the content changes.
pub fn canvas_size(scale: f32, show_history: bool) -> (u32, u32) {
    // Top-anchored: the mark sits at a fixed spot near the top edge and
    // everything else hangs below it, so nothing moves as captions change.
    let h = if show_history { 470.0 } else { 160.0 };
    ((460.0 * scale).ceil() as u32, (h * scale).ceil() as u32)
}

/// Top of the slot under the chip where Glide's on-screen reply hangs, in
/// logical px from the top of the HUD canvas: the caption slot, or just
/// below the caption while the user's words are shown.
pub fn reply_top(caption_visible: bool) -> f32 {
    let chip_bottom = 12.0 + 23.0 + 23.0 - 6.0 + CHIP_H;
    let slot = chip_bottom + 10.0;
    if caption_visible {
        slot + CAPTION_H + 10.0
    } else {
        slot
    }
}

fn paint_rgba(c: (u8, u8, u8), a: f32) -> Paint<'static> {
    solid(c, (a.clamp(0.0, 1.0) * 255.0) as u8)
}

/// Royal blue of the Glide cursor (from the Yune palette).
pub const MARK_CURSOR: (u8, u8, u8) = (2, 57, 147);

/// The Glide mark: a white rosette with six lobes and a dark pointer.
/// Drawn centred at (cx, cy) in logical px. `rot` advances while Glide
/// thinks or acts (it turns in steps), `breathe` follows the voice.
pub fn draw_mark(pm: &mut Pixmap, cx: f32, cy: f32, size: f32, rot: f32, breathe: f32, alpha: f32, base: Transform) {
    let s = size * (1.0 + breathe);
    // While working the rosette turns a bit, pauses, turns a bit: 30 degrees
    // per step with an eased turn, then a rest. With six lobes it always
    // comes to rest in the same pose as the still mark.
    let rot = {
        let period = std::f32::consts::FRAC_PI_4;
        let n = (rot / period).floor();
        let f = ((rot / period) - n).clamp(0.0, 1.0);
        let t = (f / 0.4).min(1.0);
        let eased = t * t * (3.0 - 2.0 * t);
        (n + eased) * std::f32::consts::PI / 6.0
    };
    let mut pb = PathBuilder::new();
    let lobe_r = 0.235 * s;
    let d = 0.245 * s;
    for i in 0..6 {
        let a = rot + i as f32 * std::f32::consts::TAU / 6.0;
        pb.push_circle(cx + d * a.cos(), cy + d * a.sin(), lobe_r);
    }
    pb.push_circle(cx, cy, 0.30 * s);
    let rosette = pb.finish().unwrap();
    shadow(pm, &rosette, 3.0 * size / 46.0, 9.0 * size / 46.0, (52.0 * alpha) as u8, base);
    let a8 = |v: f32| (v * alpha) as u8;
    let mut p = Paint::default();
    p.anti_alias = true;
    p.shader = LinearGradient::new(
        Point::from_xy(cx - s * 0.5, cy - s * 0.5),
        Point::from_xy(cx + s * 0.45, cy + s * 0.5),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, a8(255.0))),
            GradientStop::new(0.55, Color::from_rgba8(234, 236, 239, a8(255.0))),
            GradientStop::new(1.0, Color::from_rgba8(192, 197, 205, a8(255.0))),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    pm.fill_path(&rosette, &p, FillRule::Winding, base, None);
    let mut hl = Paint::default();
    hl.anti_alias = true;
    hl.shader = RadialGradient::new(
        Point::from_xy(cx - s * 0.18, cy - s * 0.22),
        0.0,
        Point::from_xy(cx - s * 0.18, cy - s * 0.22),
        s * 0.42,
        vec![GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, a8(190.0))), GradientStop::new(1.0, Color::from_rgba8(255, 255, 255, 0))],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    pm.fill_path(&rosette, &hl, FillRule::Winding, base, None);
    // Pointer: a rounded navigation arrow, tilted like a cursor.
    let k = s * 0.034;
    let mut ab = PathBuilder::new();
    let pts = [(-4.6, -5.2), (6.2, -0.4), (1.2, 0.9), (-0.6, 6.0)];
    let (sn, cs) = (-0.12f32).sin_cos();
    for (i, (x, y)) in pts.iter().enumerate() {
        let (x, y) = (x * k, y * k);
        let (x, y) = (x * cs - y * sn + cx + 0.2 * k, x * sn + y * cs + cy - 0.1 * k);
        if i == 0 {
            ab.move_to(x, y);
        } else {
            ab.line_to(x, y);
        }
    }
    ab.close();
    let arrow = ab.finish().unwrap();
    let ink = paint_rgba((24, 24, 28), alpha);
    pm.fill_path(&arrow, &ink, FillRule::Winding, base, None);
    let st = Stroke { width: 1.4 * k, line_join: LineJoin::Round, ..Stroke::default() };
    pm.stroke_path(&arrow, &ink, &st, base, None);
}

/// White filling the body, fading to nothing just inside its edge so the
/// glass rim shows the desktop through it. Built from the body's own mask:
/// blurred, then contrast-mapped so the middle is solid and the last few
/// pixels before the edge ramp down. No glow: nothing goes outside.
#[allow(dead_code)]
fn glass_white(pm: &mut Pixmap, body: &tiny_skia::Path, cx: f32, cy: f32, s: f32, alpha: f32, base: Transform) {
    let Some(b) = body.clone().transform(base).map(|p| p.bounds()) else { return };
    let sc = base.sy.abs().max(0.01);
    // Width of the see-through band, in device px (stays visible when small).
    let band = (s * sc * 0.085).max(3.0);
    let r = (band / 2.4).round().max(1.0) as usize;
    let margin = 2.0;
    let ox = (b.left() - margin).floor();
    let oy = (b.top() - margin).floor();
    let w = (b.width() + 2.0 * margin).ceil() as u32 + 1;
    let h = (b.height() + 2.0 * margin).ceil() as u32 + 1;
    let (Some(mut shape), Some(mut layer)) = (tiny_skia::Mask::new(w, h), Pixmap::new(w, h)) else { return };
    let to_local = base.post_translate(-ox, -oy);
    shape.fill_path(body, FillRule::Winding, true, to_local);
    let mut blurred = shape.data().to_vec();
    let mut tmp = vec![0u8; blurred.len()];
    for _ in 0..3 {
        crate::shapes::box_blur_h(&blurred, &mut tmp, w as usize, h as usize, r);
        crate::shapes::box_blur_v(&tmp, &mut blurred, w as usize, h as usize, r);
    }
    // Blurred coverage is ~50% at the edge and 100% deep inside: map
    // 55%..97% to 0..1 (eased), and never past the shape itself.
    let data: Vec<u8> = blurred
        .iter()
        .zip(shape.data())
        .map(|(&bv, &sv)| {
            let t = ((bv as f32 / 255.0 - 0.55) / 0.42).clamp(0.0, 1.0);
            let t = t * t * (3.0 - 2.0 * t);
            (t * sv as f32).min(sv as f32) as u8
        })
        .collect();
    let Some(mask) = tiny_skia::Mask::from_vec(data, tiny_skia::IntSize::from_wh(w, h).unwrap()) else { return };
    let mut p = Paint::default();
    p.anti_alias = true;
    let a8 = (255.0 * alpha) as u8;
    // White, a touch cooler towards the bottom (as in the app icon).
    let (x0, y0) = to_local.map_point_pair(cx, cy - s * 0.5);
    let (x1, y1) = to_local.map_point_pair(cx + s * 0.2, cy + s * 0.5);
    p.shader = LinearGradient::new(
        Point::from_xy(x0, y0),
        Point::from_xy(x1, y1),
        vec![GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, a8)), GradientStop::new(1.0, Color::from_rgba8(236, 239, 245, a8))],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    layer.fill_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, w as f32, h as f32).unwrap(), &p, Transform::identity(), Some(&mask));
    pm.draw_pixmap(ox as i32, oy as i32, layer.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
}

#[allow(dead_code)]
trait MapPair {
    fn map_point_pair(&self, x: f32, y: f32) -> (f32, f32);
}
impl MapPair for Transform {
    fn map_point_pair(&self, x: f32, y: f32) -> (f32, f32) {
        let mut p = [Point::from_xy(x, y)];
        self.map_points(&mut p);
        (p[0].x, p[0].y)
    }
}

/// A cached sprite: pixels plus where its (0,0) sits in logical px.
struct Sprite {
    pm: Pixmap,
    ox: f32,
    oy: f32,
}

#[derive(Clone, Copy)]
enum Chip {
    Normal { y: f32, w: f32, wave: bool, stop: bool, icon: Option<Icon> },
    Buttons { y: f32, xs: [f32; 2], ws: [f32; 2] },
    None,
}

pub struct HudRenderer {
    pub fonts: Fonts,
    marks: HashMap<(u32, u32, u32, u32, u32), Sprite>,
    caption_bgs: HashMap<(u32, u32), Sprite>,
    caption_text: Option<((String, Role, u32), Sprite, f32)>,
    chips: HashMap<(u32, bool, bool, u32), Sprite>,
    /// Chip label transition: current (label, width, text x offset), the
    /// previous one fading out, and when it started (model seconds).
    chip_cur: Option<(String, f32, f32)>,
    chip_prev: Option<(String, f32, f32)>,
    chip_t0: f32,
    /// Working float: phase, and the model time of the last frame. When work
    /// ends the float carries on to the end of its cycle, so the mark comes
    /// to rest exactly in the pose it started from.
    work_rot: f32,
    last_t: Option<f32>,
    /// Mark size eases between idle and active instead of jumping.
    mark_size_now: f32,
    mark_easing: bool,
}

/// Chip label crossfade and width tween, seconds.
const CHIP_TWEEN: f32 = 0.22;

impl Default for HudRenderer {
    fn default() -> Self {
        Self::new()
    }
}

const CHIP_H: f32 = 26.0;
const CAPTION_H: f32 = 40.0;
const CAPTION_PAD: f32 = 18.0;
/// About five words at 15 px; longer text keeps its newest words visible and
/// fades the older ones out on the left.
const CAPTION_MAX_TEXT: f32 = 230.0;
const CAPTION_FADE: f32 = 72.0;

/// The last `n` characters of `s`, on a word boundary when possible.
fn tail(s: &str, n: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = s.chars().count();
    if count <= n {
        return s;
    }
    let t: String = s.chars().skip(count - n).collect();
    match t.find(' ') {
        Some(i) if i < t.len() / 3 => t[i + 1..].to_string(),
        _ => t,
    }
}

impl HudRenderer {
    pub fn new() -> Self {
        HudRenderer { fonts: Fonts::new(), marks: HashMap::new(), caption_bgs: HashMap::new(), caption_text: None, chips: HashMap::new(), chip_cur: None, chip_prev: None, chip_t0: 0.0, work_rot: 0.0, last_t: None, mark_size_now: 0.0, mark_easing: false }
    }

    /// A chip transition is still running at model time `t`.
    pub fn busy(&self, t: f32) -> bool {
        (self.chip_prev.is_some() && t - self.chip_t0 < CHIP_TWEEN + 0.02) || self.work_rot != 0.0 || self.mark_easing
    }

    fn mark_sprite(&mut self, size: f32, rot: f32, breathe: f32, alpha: f32, scale: f32) -> &Sprite {
        // The float repeats every half turn of `rot`.
        let period = std::f32::consts::PI;
        let rot_step = ((rot.rem_euclid(period) / period) * 48.0).round() as u32 % 48;
        let br_step = (breathe * 400.0).round() as u32; // 0..14
        let key = (size as u32, rot_step, br_step, (alpha * 20.0) as u32, (scale * 100.0) as u32);
        if self.marks.len() > 400 {
            self.marks.clear();
        }
        self.marks.entry(key).or_insert_with(|| {
            let half = size * 0.95;
            let px = ((half * 2.0) * scale).ceil() as u32;
            let mut pm = Pixmap::new(px, px).unwrap();
            let rot_q = rot_step as f32 / 48.0 * period;
            draw_mark(&mut pm, half, half, size, rot_q, br_step as f32 / 400.0, alpha, Transform::from_scale(scale, scale));
            Sprite { pm, ox: -half, oy: -half }
        })
    }

    /// Pill background (with shadow) for a caption of width `w`.
    fn caption_bg(&mut self, w: f32, scale: f32) -> &Sprite {
        let key = ((w * 4.0) as u32, (scale * 100.0) as u32);
        if self.caption_bgs.len() > 64 {
            self.caption_bgs.clear();
        }
        self.caption_bgs.entry(key).or_insert_with(|| {
            let m = 24.0;
            let mut pm = Pixmap::new(((w + 2.0 * m) * scale).ceil() as u32, ((CAPTION_H + 2.0 * m) * scale).ceil() as u32).unwrap();
            let base = Transform::from_scale(scale, scale);
            let path = pill(m, m, w, CAPTION_H);
            shadow(&mut pm, &path, 6.0, 16.0, 62, base);
            pm.fill_path(&path, &paint_rgba(INK, 0.97), FillRule::Winding, base, None);
            Sprite { pm, ox: -m, oy: -m }
        })
    }

    /// Single-line caption text. Returns the pill width. When the text is
    /// longer than the pill, its end stays visible and the start fades out.
    fn caption_layer(&mut self, text: &str, role: Role, scale: f32) -> f32 {
        let t = tail(text, 140);
        let key = (t.clone(), role, (scale * 100.0) as u32);
        if let Some((k, _, w)) = &self.caption_text {
            if *k == key {
                return *w;
            }
        }
        let fonts = &self.fonts;
        let full = fonts.measure(&t, Weight::Regular, FONT_CAPTION, -0.005);
        let overflow = full > CAPTION_MAX_TEXT;
        let area = if overflow { CAPTION_MAX_TEXT } else { full.max(28.0) };
        let w = area + 2.0 * CAPTION_PAD;
        let mut pm = Pixmap::new((area * scale).ceil().max(1.0) as u32, (CAPTION_H * scale).ceil() as u32).unwrap();
        let base = Transform::from_scale(scale, scale);
        let col = if role == Role::User { ON_INK_2 } else { ON_INK };
        let cap = fonts.cap_height(Weight::Regular, FONT_CAPTION);
        let x = if overflow { area - full } else { (area - full) / 2.0 };
        fonts.draw(&mut pm, &t, Weight::Regular, FONT_CAPTION, -0.005, x, (CAPTION_H + cap) / 2.0, &paint_rgba(col, 1.0), base);
        if overflow {
            let fade_px = (CAPTION_FADE * scale) as usize;
            let wpx = pm.width() as usize;
            let data = pm.data_mut();
            for row in data.chunks_exact_mut(wpx * 4) {
                for (x, px) in row.chunks_exact_mut(4).take(fade_px).enumerate() {
                    let f = (x as f32 / fade_px as f32).powf(1.4);
                    for c in px.iter_mut() {
                        *c = (*c as f32 * f) as u8;
                    }
                }
            }
        }
        self.caption_text = Some((key, Sprite { pm, ox: 0.0, oy: 0.0 }, w));
        w
    }

    fn chip_sprite(&mut self, w: f32, stop: bool, hover_stop: bool, scale: f32) -> &Sprite {
        let key = ((w * 4.0) as u32, stop, hover_stop, (scale * 100.0) as u32);
        if self.chips.len() > 64 {
            self.chips.clear();
        }
        self.chips.entry(key).or_insert_with(|| {
            let m = 14.0;
            let mut pm = Pixmap::new(((w + 2.0 * m) * scale).ceil() as u32, ((CHIP_H + 2.0 * m) * scale).ceil() as u32).unwrap();
            let base = Transform::from_scale(scale, scale);
            let p = pill(m, m, w, CHIP_H);
            shadow(&mut pm, &p, 2.0, 8.0, 30, base);
            // Glass: frosted white that lets a little of the desktop through,
            // brighter at the top, with a white rim and a thin outline.
            let mut g = Paint::default();
            g.anti_alias = true;
            g.shader = LinearGradient::new(
                Point::from_xy(0.0, m),
                Point::from_xy(0.0, m + CHIP_H),
                vec![GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, 236)), GradientStop::new(1.0, Color::from_rgba8(240, 245, 252, 205))],
                SpreadMode::Pad,
                Transform::identity(),
            )
            .unwrap();
            pm.fill_path(&p, &g, FillRule::Winding, base, None);
            let hi = pill(m + 6.0, m + 1.2, w - 12.0, CHIP_H * 0.42);
            pm.fill_path(&hi, &paint_rgba((255, 255, 255), 0.45), FillRule::Winding, base, None);
            let rim = Stroke { width: 1.2, ..Stroke::default() };
            pm.stroke_path(&p, &paint_rgba((255, 255, 255), 0.95), &rim, base, None);
            let st = Stroke { width: 0.8 / scale.max(1.0), ..Stroke::default() };
            pm.stroke_path(&p, &paint_rgba((61, 90, 168), 0.35), &st, base.pre_translate(0.0, 0.5), None);
            if stop {
                let r = 10.0;
                let scx = m + w - 3.0 - r;
                let scy = m + CHIP_H / 2.0;
                pm.fill_path(&circle(scx, scy, r), &paint_rgba(INK, if hover_stop { 0.8 } else { 1.0 }), FillRule::Winding, base, None);
                let sq = squircle(scx - 3.4, scy - 3.4, 6.8, 6.8, 1.6);
                pm.fill_path(&sq, &paint_rgba(ON_INK, 1.0), FillRule::Winding, base, None);
            }
            Sprite { pm, ox: -m, oy: -m }
        })
    }

    /// Render the HUD into `pm` (cleared first). Returns hit regions.
    pub fn render(&mut self, pm: &mut Pixmap, m: &HudModel, scale: f32) -> HudLayout {
        pm.fill(Color::TRANSPARENT);
        let base = Transform::from_scale(scale, scale);
        let cw = pm.width() as f32 / scale;
        let cx = cw / 2.0;
        let mut hits: Vec<(HitTarget, [f32; 4])> = vec![];
        let add = |hits: &mut Vec<(HitTarget, [f32; 4])>, t: HitTarget, r: [f32; 4]| hits.push((t, [r[0] * scale, r[1] * scale, r[2] * scale, r[3] * scale]));
        let blit = |pm: &mut Pixmap, s: &Sprite, x: f32, y: f32, alpha: f32| {
            let paint = PixmapPaint { opacity: alpha.clamp(0.0, 1.0), ..PixmapPaint::default() };
            pm.draw_pixmap(((x + s.ox) * scale).round() as i32, ((y + s.oy) * scale).round() as i32, s.pm.as_ref(), &paint, Transform::identity(), None);
        };

        // ---------------- layout (top-down, mark fixed) ----------------
        let watch = m.watching.as_deref().filter(|_| matches!(m.state, HudState::Idle | HudState::Listening | HudState::Thinking | HudState::Acting));
        let idle_small = m.state == HudState::Idle && m.hover.is_none() && watch.is_none();
        let dt = self.last_t.map(|l| (m.t - l).clamp(0.0, 0.1)).unwrap_or(0.0);
        self.last_t = Some(m.t);
        let target_size = if idle_small { 40.0 } else { 46.0 };
        if self.mark_size_now == 0.0 {
            self.mark_size_now = target_size;
        }
        let ds = target_size - self.mark_size_now;
        self.mark_size_now = if ds.abs() < 0.05 { target_size } else { self.mark_size_now + ds * (1.0 - (-dt * 14.0).exp()) };
        self.mark_easing = self.mark_size_now != target_size;
        let mark_size = self.mark_size_now;
        // Working float: runs while Glide acts, then finishes its cycle.
        // (Not while it thinks: right after the user stops talking the pill
        // stays, its bars resting as dots, so the pause reads as "heard
        // you", not as a loading animation.)
        // The rosette's step-spin is the loading animation: thinking and acting.
        let working = matches!(m.state, HudState::Thinking | HudState::Acting) && watch.is_none();
        const FLOAT_SPEED: f32 = 1.6;
        if working {
            self.work_rot = (self.work_rot + dt * FLOAT_SPEED) % (std::f32::consts::PI * 64.0);
            if self.work_rot == 0.0 {
                self.work_rot = 1e-4;
            }
        } else if self.work_rot != 0.0 {
            let pi = std::f32::consts::PI;
            let end = (self.work_rot / pi).ceil() * pi;
            self.work_rot = (self.work_rot + dt * FLOAT_SPEED).min(end);
            if self.work_rot >= end - 1e-4 {
                self.work_rot = 0.0;
            }
        }
        debug_assert_eq!(reply_top(false), 88.0);
        let mcy = 12.0 + 23.0;
        let mark_bottom = mcy + mark_size / 2.0;
        let (chip, chip_label) = match m.state {
            HudState::Confirming => {
                let ws = [self.fonts.measure("Allow", Weight::Medium, 13.0, 0.0) + 36.0, self.fonts.measure("Not now", Weight::Medium, 13.0, 0.0) + 36.0];
                let total = ws[0] + ws[1] + 8.0;
                let x0 = cx - total / 2.0;
                (Chip::Buttons { y: mark_bottom + 8.0, xs: [x0, x0 + ws[0] + 8.0], ws }, String::new())
            }
            _ if idle_small => (Chip::None, String::new()),
            // Acting needs no words: the turning mark says it.
            HudState::Acting if watch.is_none() => (Chip::None, String::new()),
            _ => {
                let watch_label = watch.map(|p| if p.is_empty() { "Watching".to_string() } else { format!("Watching \u{00B7} {p}") });
                let (label, wave, stop) = match m.state {
                    _ if watch_label.is_some() => (watch_label.as_deref().unwrap(), m.state == HudState::Listening && m.level > 0.15, true),
                    HudState::Idle => (m.idle_hint.as_str(), false, false),
                    HudState::Muted => ("Mic off", false, false),
                    HudState::Listening => (if m.chip.is_empty() { "Listening" } else { m.chip.as_str() }, true, true),
                    HudState::Speaking => (if m.chip.is_empty() { "Speaking" } else { m.chip.as_str() }, true, true),
                    // Heard: the voice bars come to rest as breathing dots.
                    HudState::Thinking => (m.chip.as_str(), true, true),
                    HudState::Acting => (if m.chip.is_empty() { "Working" } else { m.chip.as_str() }, false, true),
                    HudState::Confirming => unreachable!(),
                };
                let label = self.fonts.wrap(label, Weight::Medium, FONT_CHIP, 230.0, 1, false).pop().unwrap_or_default();
                let tw = self.fonts.measure(&label, Weight::Medium, FONT_CHIP, 0.0);
                let icon = if watch.is_some() && !wave {
                    Some(Icon::Eye)
                } else if m.state == HudState::Muted {
                    Some(Icon::MicOff)
                } else {
                    None
                };
                let w = 11.0 + if wave { 30.0 } else { 0.0 } + if icon.is_some() { 19.0 } else { 0.0 } + tw + if stop { 29.0 } else { 11.0 };
                (Chip::Normal { y: mark_bottom - 6.0, w, wave, stop, icon }, label)
            }
        };
        let below = match chip {
            Chip::Normal { y, .. } => y + CHIP_H + 10.0,
            Chip::Buttons { y, .. } => y + 32.0 + 10.0,
            Chip::None => mark_bottom + 10.0,
        };
        let show_caption = !m.caption.trim().is_empty() && m.caption_alpha > 0.01;
        let caption_box = if show_caption {
            let w = self.caption_layer(&m.caption, m.caption_role, scale);
            Some([cx - w / 2.0, below, w, CAPTION_H])
        } else {
            None
        };

        // ---------------- paint ----------------
        let (rot, breathe) = match m.state {
            _ if watch.is_some() && matches!(m.state, HudState::Idle | HudState::Listening) => (self.work_rot, 0.02 * (0.5 + 0.5 * (m.t * 1.6).sin())),
            HudState::Thinking | HudState::Acting => (self.work_rot, 0.0),
            // Listening: the mark grows and shrinks with the voice.
            HudState::Listening | HudState::Speaking => (self.work_rot, 0.09 * m.level.clamp(0.0, 1.0).powf(0.8)),
            _ => (self.work_rot, 0.0),
        };
        let mark_alpha = match m.state {
            HudState::Muted => 0.7,
            _ if idle_small => 0.95,
            _ => 1.0,
        };
        let s = self.mark_sprite(mark_size, rot, breathe, mark_alpha, scale);
        blit(pm, s, cx, mcy, 1.0);
        add(&mut hits, HitTarget::Mark, [cx - mark_size / 2.0, mcy - mark_size / 2.0, mark_size, mark_size]);

        match chip {
            Chip::Normal { y, w: w_target, wave, stop, icon } => {
                // Label changes crossfade while the pill eases to its new width.
                let text_off = 11.0 + if wave { 30.0 } else { 0.0 } + if icon.is_some() { 19.0 } else { 0.0 };
                if self.chip_cur.as_ref().map(|c| c.0 != chip_label).unwrap_or(true) {
                    self.chip_prev = self.chip_cur.take();
                    self.chip_t0 = m.t;
                }
                self.chip_cur = Some((chip_label.clone(), w_target, text_off));
                let k = ((m.t - self.chip_t0) / CHIP_TWEEN).clamp(0.0, 1.0);
                let e = 1.0 - (1.0 - k).powi(3);
                if k >= 1.0 {
                    self.chip_prev = None;
                }
                let prev = self.chip_prev.clone();
                let w = match &prev {
                    Some((_, pw, _)) => pw + (w_target - pw) * e,
                    None => w_target,
                };
                let x = cx - w / 2.0;
                let hover_stop = m.hover == Some(HitTarget::Stop);
                let s = self.chip_sprite((w * 2.0).round() / 2.0, stop, hover_stop, scale);
                blit(pm, s, x, y, 1.0);
                let mut tx = x + 11.0;
                if wave {
                    tx += waveform(pm, tx, y + CHIP_H / 2.0, m.level, m.t, MARK_CURSOR, base) + 8.0;
                }
                if let Some(ic) = icon {
                    icons::draw(pm, ic, tx - 1.0, y + 5.5, 15.0, &paint_rgba(INK_2, 1.0), base);
                    tx += 19.0;
                }
                let cap = self.fonts.cap_height(Weight::Medium, FONT_CHIP);
                let a = if m.state == HudState::Thinking && watch.is_none() { 0.55 + 0.45 * (0.5 + 0.5 * (m.t * 4.0).cos()) } else { 1.0 };
                let base_y = y + (CHIP_H + cap) / 2.0;
                if let Some((pl, _, poff)) = &prev {
                    self.fonts.draw(pm, pl, Weight::Medium, FONT_CHIP, 0.0, x + poff, base_y - 4.0 * e, &paint_rgba(INK_2, a * (1.0 - e) * (1.0 - e)), base);
                    self.fonts.draw(pm, &chip_label, Weight::Medium, FONT_CHIP, 0.0, tx, base_y + 4.0 * (1.0 - e), &paint_rgba(INK_2, a * e), base);
                } else {
                    self.fonts.draw(pm, &chip_label, Weight::Medium, FONT_CHIP, 0.0, tx, base_y, &paint_rgba(INK_2, a), base);
                }
                if stop {
                    let scx = x + w - 13.0;
                    let scy = y + CHIP_H / 2.0;
                    add(&mut hits, HitTarget::Stop, [scx - 13.0, scy - 13.0, 26.0, 26.0]);
                }
            }
            Chip::Buttons { y, xs, ws } => {
                self.chip_cur = None;
                self.chip_prev = None;
                let bh = 32.0;
                for (i, (label, hit, primary)) in [("Allow", HitTarget::Allow, true), ("Not now", HitTarget::Deny, false)].iter().enumerate() {
                    let p = pill(xs[i], y, ws[i], bh);
                    shadow(pm, &p, 3.0, 10.0, 40, base);
                    let (bg, fg) = if *primary { (PAPER, INK) } else { (INK, ON_INK) };
                    let hovered = m.hover == Some(*hit);
                    pm.fill_path(&p, &paint_rgba(bg, if hovered { 0.88 } else { 1.0 }), FillRule::Winding, base, None);
                    let tw = self.fonts.measure(label, Weight::Medium, 13.0, 0.0);
                    let cap = self.fonts.cap_height(Weight::Medium, 13.0);
                    self.fonts.draw(pm, label, Weight::Medium, 13.0, 0.0, xs[i] + (ws[i] - tw) / 2.0, y + (bh + cap) / 2.0, &paint_rgba(fg, 1.0), base);
                    add(&mut hits, *hit, [xs[i], y, ws[i], bh]);
                }
            }
            Chip::None => {
                self.chip_cur = None;
                self.chip_prev = None;
            }
        }

        let mut history_top = below;
        if let Some(r) = caption_box {
            let bg = self.caption_bg(r[2], scale);
            blit(pm, bg, r[0], r[1], m.caption_alpha);
            if let Some((_, layer, _)) = &self.caption_text {
                blit(pm, layer, r[0] + CAPTION_PAD, r[1], m.caption_alpha);
            }
            add(&mut hits, HitTarget::Caption, r);
            history_top = r[1] + CAPTION_H + 12.0;
        }
        if m.show_history && !m.history.is_empty() {
            self.paint_history(pm, m, cx, history_top, base, &mut hits, scale);
        }

        HudLayout { w: pm.width(), h: pm.height(), hits }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_history(&mut self, pm: &mut Pixmap, m: &HudModel, cx: f32, top_y: f32, base: Transform, hits: &mut Vec<(HitTarget, [f32; 4])>, scale: f32) {
        let fonts = &self.fonts;
        let w = 400.0;
        let limit = pm.height() as f32 / scale - 24.0;
        let mut rows: Vec<(Role, Vec<String>)> = vec![];
        let mut needed = 28.0;
        for (role, text) in m.history.iter().rev() {
            let lines = fonts.wrap(text, Weight::Regular, FONT_SMALL, w - 92.0, 3, false);
            let h = lines.len() as f32 * 18.0 + 10.0;
            if top_y + needed + h > limit {
                break;
            }
            needed += h;
            rows.push((*role, lines));
        }
        if rows.is_empty() {
            return;
        }
        rows.reverse();
        let h = needed - 10.0;
        let x = cx - w / 2.0;
        let y = top_y;
        let card = squircle(x, y, w, h, 22.0);
        shadow(pm, &card, 8.0, 22.0, 70, base);
        pm.fill_path(&card, &paint_rgba(INK, 0.95), FillRule::Winding, base, None);
        let mut ty = y + 14.0;
        let cap = fonts.cap_height(Weight::Regular, FONT_SMALL);
        for (role, lines) in rows {
            let (col, label) = match role {
                Role::User => (ON_INK_2, "You"),
                Role::Glide => (ON_INK, "Glide"),
                Role::Note => ((120, 120, 128), ""),
            };
            fonts.draw(pm, label, Weight::Medium, 12.0, 0.0, x + 22.0, ty + cap, &paint_rgba((118, 118, 126), 1.0), base);
            for (i, l) in lines.iter().enumerate() {
                fonts.draw(pm, l, Weight::Regular, FONT_SMALL, 0.0, x + 72.0, ty + cap + i as f32 * 18.0, &paint_rgba(col, 1.0), base);
            }
            ty += lines.len() as f32 * 18.0 + 10.0;
        }
        hits.push((HitTarget::History, [x * scale, y * scale, w * scale, h * scale]));
    }
}

/// Live voice waveform: five rounded bars that rise with the voice (the
/// middle ones most) and ripple while sound comes in; a calm baseline when
/// quiet.
fn waveform(pm: &mut Pixmap, x: f32, cy: f32, level: f32, t: f32, color: (u8, u8, u8), base: Transform) -> f32 {
    let (bw, gap) = (2.6, 2.2);
    let lv = level.clamp(0.0, 1.0).powf(0.6);
    let shape = [0.55, 0.85, 1.0, 0.8, 0.6];
    for i in 0..5 {
        let phase = [0.0, 1.9, 0.7, 2.6, 1.3][i];
        let wob = 0.55 + 0.45 * (t * 11.0 + phase).sin().abs();
        // At rest (no voice) the bars are dots that breathe slowly, so the
        // pill never looks frozen while Glide works out the answer.
        let rest = (1.0 - lv * 4.0).clamp(0.0, 1.0) * 1.2 * (0.5 + 0.5 * (t * 2.4 + phase * 1.7).sin());
        let h = 3.0 + rest + 14.0 * lv * shape[i] * wob;
        let p = pill(x + i as f32 * (bw + gap), cy - h / 2.0, bw, h.max(bw));
        pm.fill_path(&p, &solid(color, 255), FillRule::Winding, base, None);
    }
    5.0 * (bw + gap) - gap
}

/// Convenience wrapper for one-off renders.
pub fn render_hud(pm: &mut Pixmap, r: &mut HudRenderer, m: &HudModel, scale: f32) -> HudLayout {
    r.render(pm, m, scale)
}
