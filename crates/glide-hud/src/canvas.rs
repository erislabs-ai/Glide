//! Renders screen-canvas elements (see `glide_core::canvas`) into small
//! pixmaps positioned in desktop pixels. Each element gets its own pixmap and,
//! on Windows, its own click-through layered window, so drawing cost scales
//! with the element, never with the size of the desktop.

use crate::shapes::{halo_under_rgb, pill, shadow, squircle};
use crate::text::{Fonts, Weight};
use glide_core::canvas::{fmt_num, Align, Anchor, Background, Element, Kind, Weight as CW};
use tiny_skia::{Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Rect as SkRect, Stroke, Transform};

/// A rendered element: pixels plus the desktop position of the top-left.
pub struct Rendered {
    pub pm: Pixmap,
    pub x: i32,
    pub y: i32,
}

const MARGIN: f32 = 18.0;
const MAX_PX: f32 = 6000.0;

fn weight(w: CW) -> Weight {
    match w {
        CW::Regular => Weight::Regular,
        CW::Medium => Weight::Medium,
        CW::SemiBold => Weight::SemiBold,
        CW::Bold => Weight::Bold,
    }
}

fn paint(c: [u8; 4], opacity: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(Color::from_rgba8(c[0], c[1], c[2], ((c[3] as f32) * opacity.clamp(0.0, 1.0)) as u8));
    p.anti_alias = true;
    p
}

fn bg_color(b: Background) -> Option<[u8; 4]> {
    match b {
        Background::None => None,
        Background::Dark => Some([17, 17, 19, 242]),
        Background::Light => Some([247, 247, 248, 245]),
        Background::Color(c) => Some(c),
    }
}

/// Text colour that reads on a background: keep the user's colour unless it
/// would vanish (white on light).
fn fg_on(bg: Option<[u8; 4]>, fg: [u8; 4]) -> [u8; 4] {
    match bg {
        Some(b) if (b[0] as u32 + b[1] as u32 + b[2] as u32) > 600 && (fg[0] as u32 + fg[1] as u32 + fg[2] as u32) > 600 => [17, 17, 19, 255],
        _ => fg,
    }
}

fn lines(fonts: &Fonts, text: &str, w: Weight, px: f32, max_w: f32) -> Vec<String> {
    let mut out = vec![];
    for para in text.split('\n') {
        if para.trim().is_empty() {
            out.push(String::new());
        } else {
            out.extend(fonts.wrap(para, w, px, max_w, 24, false));
        }
    }
    out
}

fn new_pm(w: f32, h: f32) -> Option<Pixmap> {
    Pixmap::new(w.clamp(1.0, MAX_PX).ceil() as u32, h.clamp(1.0, MAX_PX).ceil() as u32)
}

fn draw_lines(pm: &mut Pixmap, fonts: &Fonts, ls: &[String], wgt: Weight, px: f32, left: f32, top: f32, block_w: f32, align: Align, color: [u8; 4], opacity: f32) {
    let lh = px * 1.25;
    let cap = fonts.cap_height(wgt, px);
    for (i, l) in ls.iter().enumerate() {
        let lw = fonts.measure(l, wgt, px, 0.0);
        let x = match align {
            Align::Left => left,
            Align::Center => left + (block_w - lw) / 2.0,
            Align::Right => left + block_w - lw,
        };
        fonts.draw(pm, l, wgt, px, 0.0, x, top + i as f32 * lh + (lh + cap) / 2.0, &paint(color, opacity), Transform::identity());
    }
}

/// The pen that writes Glide's ink: a ring at the writing tip that settles
/// into a solid dot beside the finished ink.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pen {
    /// Size multiplier (pop-in overshoot, shrink-out); 0 hides it.
    pub scale: f32,
    /// 0 = ring at the writing tip, 1 = solid dot resting beside the ink.
    pub rest: f32,
}

/// How much of an element is drawn (write-on animation).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reveal {
    /// Characters of text shown, fractional (the next glyph fades in);
    /// None shows everything.
    pub chars: Option<f32>,
    /// Stroke progress for shapes, 0..1.
    pub progress: f32,
    pub pen: Option<Pen>,
    /// Luminance (0..1) of the screen behind the element, for auto ink.
    pub backdrop: Option<f32>,
    /// Fixed left edge for text, desktop px (overrides alignment).
    pub left: Option<f32>,
    /// Erasing: characters from this index on are drawn (and take space)
    /// at this opacity.
    pub fade: Option<(usize, f32)>,
    /// Override the pill's opacity (the last moment of an erase).
    pub pill_alpha: Option<f32>,
}

impl Default for Reveal {
    fn default() -> Self {
        Reveal { chars: None, progress: 1.0, pen: None, backdrop: None, left: None, fade: None, pill_alpha: None }
    }
}

const PEN_DARK: [u8; 4] = [17, 17, 19, 255];

fn luma(c: [u8; 4]) -> f32 {
    (0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32) / 255.0
}

/// Ink colour and halo colour for bare (no background) text.
fn bare_ink(e: &Element, backdrop: Option<f32>) -> ([u8; 4], [u8; 3]) {
    let st = &e.style;
    let fg = if st.auto_ink && backdrop.map(|l| l > 0.58).unwrap_or(false) { [24, 24, 28, 255] } else { st.color };
    let halo = if luma(fg) < 0.35 { [255, 255, 255] } else { [0, 0, 0] };
    (fg, halo)
}

/// Draw the pen at (x, y) with base radius r.
pub fn draw_pen(pm: &mut Pixmap, x: f32, y: f32, r: f32, pen: Pen, ink: [u8; 4], opacity: f32) {
    let s = pen.scale.max(0.0);
    if s <= 0.01 {
        return;
    }
    let rest = pen.rest.clamp(0.0, 1.0);
    let outer = r * s * (1.0 - 0.22 * rest);
    let centre = if luma(ink) < 0.35 { [255, 255, 255, 255] } else { ink };
    if let Some(p) = PathBuilder::from_circle(x, y, outer) {
        pm.fill_path(&p, &paint(PEN_DARK, opacity), FillRule::Winding, Transform::identity(), None);
    }
    let inner = outer * 0.52 * (1.0 - rest);
    if inner > 0.4 {
        if let Some(p) = PathBuilder::from_circle(x, y, inner) {
            pm.fill_path(&p, &paint(centre, opacity), FillRule::Winding, Transform::identity(), None);
        }
    }
}

/// Render one element. Returns None for degenerate geometry.
pub fn render_element(e: &Element, fonts: &Fonts) -> Option<Rendered> {
    render_element_ex(e, fonts, &Reveal::default())
}

/// Render one element, partly written (see [`Reveal`]). For a given element
/// the pixmap size and position do not depend on the reveal, so an animation
/// can redraw into the same window every frame.
pub fn render_element_ex(e: &Element, fonts: &Fonts, rv: &Reveal) -> Option<Rendered> {
    match e.kind {
        Kind::Text | Kind::Label => render_text(e, fonts, rv),
        Kind::Card | Kind::Counter | Kind::Scoreboard | Kind::Table | Kind::Grid => render_panel(e, fonts),
        Kind::Arrow | Kind::Line | Kind::Rect | Kind::Circle | Kind::Highlight | Kind::Path => render_shape(e, rv),
    }
}

/// Characters in each wrapped line (a line break counts as one character).
fn line_counts(ls: &[String]) -> Vec<usize> {
    ls.iter().map(|l| l.chars().count()).collect()
}

/// Total characters a reveal walks through for this text.
pub fn reveal_len(e: &Element, fonts: &Fonts) -> usize {
    if !matches!(e.kind, Kind::Text | Kind::Label) {
        return 0;
    }
    let px = e.style.font_size.max(6.0);
    let ls = lines(fonts, &e.text, weight(e.style.weight), px, text_max_w(e, px));
    let c = line_counts(&ls);
    c.iter().sum::<usize>() + c.len().saturating_sub(1)
}

fn text_max_w(e: &Element, px: f32) -> f32 {
    if e.w > 0.0 {
        e.w
    } else if e.anchor == Anchor::Hud {
        px * 24.0
    } else {
        px * if e.kind == Kind::Label { 14.0 } else { 26.0 }
    }
}

/// Width of a text pill/block as laid out (for placement before rendering).
pub fn text_block_width(e: &Element, fonts: &Fonts) -> f32 {
    let st = &e.style;
    let px = st.font_size.max(6.0);
    let wgt = weight(st.weight);
    let ls = lines(fonts, &e.text, wgt, px, text_max_w(e, px));
    let bw = ls.iter().map(|l| fonts.measure(l, wgt, px, 0.0)).fold(0.0f32, f32::max).max(1.0);
    let has_bg = !(st.background == Background::None);
    bw + if has_bg { 2.0 * px * 0.65 } else { 0.0 }
}

fn render_text(e: &Element, fonts: &Fonts, rv: &Reveal) -> Option<Rendered> {
    let st = &e.style;
    let px = st.font_size.max(6.0);
    let op = st.opacity;
    let wgt = weight(st.weight);
    let bg = if e.kind == Kind::Label && st.background == Background::None { None } else { bg_color(st.background) };
    let ls = lines(fonts, &e.text, wgt, px, text_max_w(e, px));
    let widths: Vec<f32> = ls.iter().map(|l| fonts.measure(l, wgt, px, 0.0)).collect();
    let bw = widths.iter().copied().fold(0.0f32, f32::max).max(1.0);
    let lh = px * 1.25;
    let bh = ls.len() as f32 * lh;
    let (padx, pady) = if bg.is_some() { (px * 0.65, px * 0.35) } else { (0.0, 0.0) };
    let pointer = matches!(e.anchor, Anchor::Object { .. }) && e.kind == Kind::Label && bg.is_some();
    let pw = bw + 2.0 * padx;
    let ph = bh + 2.0 * pady;
    let line_box = lh + 2.0 * pady;
    let r = if bg.is_some() { line_box * 0.31 } else { (px * 0.30).max(4.0) };
    let gap = px * 0.18;
    let rest_gap = px * 0.4;
    // Room on the right for the pen, always reserved so the pixmap keeps
    // its size through the animation.
    let room = rest_gap + 2.0 * r + 6.0;
    let left = rv.left.unwrap_or(match st.align {
        Align::Left => e.x,
        Align::Center => e.x - pw / 2.0,
        Align::Right => e.x - pw,
    });
    let ox = left - MARGIN;
    let oy = e.y - MARGIN;
    let tail = if pointer { px * 0.45 } else { 0.0 };
    let (w_all, h_all) = (pw + 2.0 * MARGIN + room, ph + tail + 2.0 * MARGIN);
    let mut pm = new_pm(w_all, h_all)?;

    // How much is revealed: per line, (chars shown, fractional next glyph).
    let counts = line_counts(&ls);
    let total = counts.iter().sum::<usize>() + counts.len().saturating_sub(1);
    let n = rv.chars.unwrap_or(total as f32).clamp(0.0, total as f32);
    let mut shown: Vec<(usize, f32)> = vec![];
    let mut acc = 0.0f32;
    for c in &counts {
        let avail = (n - acc).max(0.0);
        let full = (avail.floor() as usize).min(*c);
        let frac = if full < *c { (avail - full as f32).clamp(0.0, 1.0) } else { 0.0 };
        shown.push((full, frac));
        acc += *c as f32 + 1.0;
    }
    let line_x = |i: usize, area_left: f32| match st.align {
        Align::Left => area_left,
        Align::Center => area_left + (bw - widths[i]) / 2.0,
        Align::Right => area_left + bw - widths[i],
    };
    let area_left = MARGIN + padx;
    let top = MARGIN + pady;
    // Revealed width of each line.
    let mut rw: Vec<f32> = vec![0.0; ls.len()];
    let mut last_line = 0usize;
    let mut line_start = 0usize;
    let mut starts = vec![0usize; ls.len()];
    for (i, l) in ls.iter().enumerate() {
        starts[i] = line_start;
        line_start += counts[i] + 1;
        let (k, frac) = shown[i];
        if k == 0 && frac <= 0.0 && i > 0 {
            break;
        }
        let pre: String = l.chars().take(k).collect();
        let mut w = match rv.fade {
            Some((from, a)) if from < starts[i] + k => {
                let solid = from.saturating_sub(starts[i]).min(k);
                let sp: String = l.chars().take(solid).collect();
                let fp: String = l.chars().skip(solid).take(k - solid).collect();
                fonts.measure(&sp, wgt, px, 0.0) + fonts.measure(&fp, wgt, px, 0.0) * a
            }
            _ => fonts.measure(&pre, wgt, px, 0.0),
        };
        if frac > 0.0 {
            let next: String = l.chars().skip(k).take(1).collect();
            w += fonts.measure(&next, wgt, px, 0.0) * frac;
        }
        rw[i] = w;
        last_line = i;
    }
    let writing = rv.chars.is_some() && n < total as f32;
    let pen = rv.pen.filter(|p| p.scale > 0.01);
    let rest = pen.map(|p| p.rest).unwrap_or(1.0);
    // Centred pills (the reply under the mark) grow from the middle out to
    // both sides as they are written; others grow from their final layout.
    let centre = bg.is_some() && st.align == Align::Center && rv.chars.is_some();
    let block = rw.iter().copied().fold(0.0f32, f32::max);
    let extra = if pen.is_some() { (gap + 2.0 * r - 0.55 * padx).max(0.0) * (1.0 - rest) } else { 0.0 };
    let text_left = if centre { MARGIN + pw / 2.0 - (block + extra) / 2.0 } else { area_left };
    let line_pos: Vec<f32> = (0..ls.len())
        .map(|i| {
            if centre {
                text_left + (block - rw[i]) / 2.0
            } else {
                line_x(i, area_left)
            }
        })
        .collect();
    let tip_x = line_pos[last_line] + rw[last_line];
    let extent = (0..=last_line).map(|i| line_pos[i] + rw[i]).fold(area_left, f32::max);
    let tip_y = top + last_line as f32 * lh + lh / 2.0;
    let pen_write_x = tip_x + gap + r;
    let pen_rest_x = extent + padx + rest_gap + r * 0.8;
    let pen_x = pen_write_x + (pen_rest_x - pen_write_x) * rest;

    let fg_pill = fg_on(bg, st.color);
    if let Some(b) = bg {
        let rows = last_line + 1;
        let pill_left = if centre { text_left - padx } else { MARGIN };
        let hug = pen_write_x + r + padx * 0.45;
        let snug = extent + padx;
        let right = if pen.is_some() { hug + (snug - hug) * rest } else { snug }.max(pill_left + line_box * 0.9);
        let (pill_left, right) = if centre && right - pill_left < line_box * 0.9 + 0.01 {
            let c = MARGIN + pw / 2.0;
            (c - line_box * 0.45, c + line_box * 0.45)
        } else {
            (pill_left, right)
        };
        let pill_w = right - pill_left;
        let pill_h = rows as f32 * lh + 2.0 * pady;
        let alpha = rv.pill_alpha.unwrap_or(if rv.chars.is_some() { (n * 1.6).clamp(0.0, 1.0) } else { 1.0 });
        if alpha > 0.0 {
            let path = if rows == 1 { pill(pill_left, MARGIN, pill_w, pill_h) } else { squircle(pill_left, MARGIN, pill_w, pill_h, px * 0.6) };
            shadow(&mut pm, &path, 3.0, 10.0, (60.0 * op * alpha) as u8, Transform::identity());
            pm.fill_path(&path, &paint(b, op * alpha), FillRule::Winding, Transform::identity(), None);
            if pointer && !writing {
                let cx = MARGIN + pw / 2.0;
                let mut pb = PathBuilder::new();
                pb.move_to(cx - tail, MARGIN + ph - 1.0);
                pb.line_to(cx + tail, MARGIN + ph - 1.0);
                pb.line_to(cx, MARGIN + ph + tail);
                pb.close();
                if let Some(p) = pb.finish() {
                    pm.fill_path(&p, &paint(b, op), FillRule::Winding, Transform::identity(), None);
                }
            }
        }
        if rv.fade.is_some() {
            // Erasing: keep the letters inside the shrinking pill.
            let rows = last_line + 1;
            let pill_left = if centre { text_left - padx } else { MARGIN };
            let snug = extent + padx;
            let path = if rows == 1 { pill(pill_left, MARGIN, (snug - pill_left).max(line_box * 0.9), rows as f32 * lh + 2.0 * pady) } else { squircle(pill_left, MARGIN, (snug - pill_left).max(line_box * 0.9), rows as f32 * lh + 2.0 * pady, px * 0.6) };
            if let (Some(mut layer), Some(mut mask)) = (new_pm(w_all, h_all), tiny_skia::Mask::new(pm.width(), pm.height())) {
                draw_partial(&mut layer, fonts, &ls, &shown, &starts, rv.fade, wgt, px, top, |i| line_pos[i], fg_pill, op);
                mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
                pm.draw_pixmap(0, 0, layer.as_ref(), &tiny_skia::PixmapPaint::default(), Transform::identity(), Some(&mask));
            }
        } else {
            draw_partial(&mut pm, fonts, &ls, &shown, &starts, rv.fade, wgt, px, top, |i| line_pos[i], fg_pill, op);
        }
        if let Some(p) = pen {
            draw_pen(&mut pm, pen_x, tip_y, r, p, fg_pill, op);
        }
    } else {
        let (fg, halo) = bare_ink(e, rv.backdrop);
        let mut layer = new_pm(w_all, h_all)?;
        draw_partial(&mut layer, fonts, &ls, &shown, &starts, rv.fade, wgt, px, top, |i| line_pos[i], fg, op);
        if let Some(p) = pen {
            draw_pen(&mut layer, pen_x, tip_y, r, p, fg, op);
        }
        pm = halo_under_rgb(&layer, (px * 0.22).clamp(3.0, 14.0), (if halo[0] > 128 { 150.0 } else { 120.0 } * op) as u8, halo);
    }
    Some(Rendered { pm, x: ox as i32, y: oy as i32 })
}

#[allow(clippy::too_many_arguments)]
fn draw_partial(pm: &mut Pixmap, fonts: &Fonts, ls: &[String], shown: &[(usize, f32)], starts: &[usize], fade: Option<(usize, f32)>, wgt: Weight, px: f32, top: f32, line_x: impl Fn(usize) -> f32, color: [u8; 4], op: f32) {
    let lh = px * 1.25;
    let cap = fonts.cap_height(wgt, px);
    for (i, l) in ls.iter().enumerate() {
        let (k, frac) = shown[i];
        if k == 0 && frac <= 0.0 {
            continue;
        }
        let y = top + i as f32 * lh + (lh + cap) / 2.0;
        let x = line_x(i);
        let pre: String = l.chars().take(k).collect();
        if let Some((from, a)) = fade.filter(|(f, _)| *f < starts[i] + k) {
            let solid = from.saturating_sub(starts[i]).min(k);
            let sp: String = l.chars().take(solid).collect();
            let fp: String = l.chars().skip(solid).take(k - solid).collect();
            fonts.draw(pm, &sp, wgt, px, 0.0, x, y, &paint(color, op), Transform::identity());
            let fx = x + fonts.measure(&sp, wgt, px, 0.0);
            fonts.draw(pm, &fp, wgt, px, 0.0, fx, y, &paint(color, op * a), Transform::identity());
            continue;
        }
        fonts.draw(pm, &pre, wgt, px, 0.0, x, y, &paint(color, op), Transform::identity());
        if frac > 0.0 {
            let next: String = l.chars().skip(k).take(1).collect();
            let nx = x + fonts.measure(&pre, wgt, px, 0.0);
            fonts.draw(pm, &next, wgt, px, 0.0, nx, y, &paint(color, op * frac), Transform::identity());
        }
    }
}

fn panel_frame(w: f32, h: f32, px: f32, bg: [u8; 4], op: f32) -> Option<Pixmap> {
    let mut pm = new_pm(w + 2.0 * MARGIN, h + 2.0 * MARGIN)?;
    let path = squircle(MARGIN, MARGIN, w, h, (px * 0.9).min(26.0));
    shadow(&mut pm, &path, 6.0, 18.0, (70.0 * op) as u8, Transform::identity());
    pm.fill_path(&path, &paint(bg, op), FillRule::Winding, Transform::identity(), None);
    Some(pm)
}

fn render_panel(e: &Element, fonts: &Fonts) -> Option<Rendered> {
    let st = &e.style;
    let px = st.font_size.max(8.0);
    let op = st.opacity;
    let bg = bg_color(st.background).unwrap_or([17, 17, 19, 242]);
    let fg = fg_on(Some(bg), st.color);
    let muted = [fg[0] / 2 + 60, fg[1] / 2 + 60, fg[2] / 2 + 64, fg[3]];
    let pad = px * 1.0;
    let left_of = |w: f32| match st.align {
        Align::Left => e.x,
        Align::Center => e.x - w / 2.0,
        Align::Right => e.x - w,
    };
    match e.kind {
        Kind::Card => {
            let w = if e.w > 0.0 { e.w } else { px * 22.0 };
            let inner = w - 2.0 * pad;
            let title = if e.title.is_empty() { vec![] } else { lines(fonts, &e.title, Weight::SemiBold, px * 1.12, inner) };
            let body = lines(fonts, &e.text, weight(st.weight), px, inner);
            let th = title.len() as f32 * px * 1.12 * 1.25;
            let gap = if title.is_empty() || body.is_empty() { 0.0 } else { px * 0.35 };
            let h = pad * 2.0 + th + gap + body.len() as f32 * px * 1.25;
            let mut pm = panel_frame(w, h, px, bg, op)?;
            draw_lines(&mut pm, fonts, &title, Weight::SemiBold, px * 1.12, MARGIN + pad, MARGIN + pad, inner, Align::Left, fg, op);
            draw_lines(&mut pm, fonts, &body, weight(st.weight), px, MARGIN + pad, MARGIN + pad + th + gap, inner, Align::Left, if title.is_empty() { fg } else { muted }, op);
            let l = left_of(w);
            Some(Rendered { pm, x: (l - MARGIN) as i32, y: (e.y - MARGIN) as i32 })
        }
        Kind::Counter => {
            let big = fmt_num(e.value);
            let bpx = px * 2.6;
            let tw = fonts.measure(&e.title, Weight::Medium, px * 0.85, 0.0);
            let vw = fonts.measure(&big, Weight::Bold, bpx, -0.02);
            let w = tw.max(vw) + 2.0 * pad;
            let h = pad * 2.0 + if e.title.is_empty() { 0.0 } else { px * 1.2 } + bpx * 1.1;
            let mut pm = panel_frame(w, h, px, bg, op)?;
            let mut y = MARGIN + pad;
            if !e.title.is_empty() {
                draw_lines(&mut pm, fonts, std::slice::from_ref(&e.title), Weight::Medium, px * 0.85, MARGIN + pad, y, w - 2.0 * pad, Align::Center, muted, op);
                y += px * 1.2;
            }
            let cap = fonts.cap_height(Weight::Bold, bpx);
            fonts.draw(&mut pm, &big, Weight::Bold, bpx, -0.02, MARGIN + (w - vw) / 2.0, y + (bpx * 1.1 + cap) / 2.0, &paint(fg, op), Transform::identity());
            let l = left_of(w);
            Some(Rendered { pm, x: (l - MARGIN) as i32, y: (e.y - MARGIN) as i32 })
        }
        Kind::Scoreboard => {
            let npx = px * 1.05;
            let spx = px * 1.7;
            let name_w = e.scores.iter().map(|(n, _)| fonts.measure(n, Weight::Medium, npx, 0.0)).fold(0.0f32, f32::max);
            let score_w = e.scores.iter().map(|(_, v)| fonts.measure(&fmt_num(*v), Weight::Bold, spx, 0.0)).fold(0.0f32, f32::max);
            let title_w = fonts.measure(&e.title, Weight::SemiBold, px, 0.0);
            let w = (name_w + score_w + px * 2.5).max(title_w).max(px * 10.0) + 2.0 * pad;
            let row_h = spx * 1.25;
            let th = if e.title.is_empty() { 0.0 } else { px * 1.6 };
            let h = pad * 2.0 + th + e.scores.len() as f32 * row_h;
            let mut pm = panel_frame(w, h, px, bg, op)?;
            if !e.title.is_empty() {
                draw_lines(&mut pm, fonts, std::slice::from_ref(&e.title), Weight::SemiBold, px, MARGIN + pad, MARGIN + pad - px * 0.1, w - 2.0 * pad, Align::Left, muted, op);
            }
            let lead = e.scores.iter().map(|(_, v)| *v).fold(f64::MIN, f64::max);
            let tie = e.scores.iter().filter(|(_, v)| *v == lead).count() > 1;
            for (i, (name, v)) in e.scores.iter().enumerate() {
                let ry = MARGIN + pad + th + i as f32 * row_h;
                if i > 0 {
                    let sep = SkRect::from_xywh(MARGIN + pad, ry, w - 2.0 * pad, 1.0)?;
                    pm.fill_rect(sep, &paint([255, 255, 255, 28], op), Transform::identity(), None);
                }
                let ncap = fonts.cap_height(Weight::Medium, npx);
                let leader = *v == lead && !tie;
                fonts.draw(&mut pm, name, if leader { Weight::SemiBold } else { Weight::Medium }, npx, 0.0, MARGIN + pad, ry + (row_h + ncap) / 2.0, &paint(fg, op), Transform::identity());
                let s = fmt_num(*v);
                let sw = fonts.measure(&s, Weight::Bold, spx, 0.0);
                let scap = fonts.cap_height(Weight::Bold, spx);
                fonts.draw(&mut pm, &s, Weight::Bold, spx, 0.0, MARGIN + w - pad - sw, ry + (row_h + scap) / 2.0, &paint(fg, op), Transform::identity());
            }
            let l = left_of(w);
            Some(Rendered { pm, x: (l - MARGIN) as i32, y: (e.y - MARGIN) as i32 })
        }
        Kind::Table => {
            let cols = e.rows.iter().map(|r| r.len()).max().unwrap_or(0);
            if cols == 0 {
                return None;
            }
            let cell_pad = px * 0.8;
            let mut widths = vec![0.0f32; cols];
            for (ri, r) in e.rows.iter().enumerate() {
                for (ci, c) in r.iter().enumerate() {
                    let wgt = if ri == 0 { Weight::SemiBold } else { Weight::Regular };
                    widths[ci] = widths[ci].max(fonts.measure(c, wgt, px, 0.0).min(px * 16.0));
                }
            }
            // Long cells wrap (up to three lines) instead of being cut off;
            // each row is as tall as its tallest cell.
            let lh = px * 1.25;
            let cells: Vec<Vec<Vec<String>>> = e
                .rows
                .iter()
                .enumerate()
                .map(|(ri, r)| {
                    let wgt = if ri == 0 { Weight::SemiBold } else { Weight::Regular };
                    r.iter().enumerate().map(|(ci, c)| fonts.wrap(c, wgt, px, widths[ci] + 1.0, 3, false)).collect()
                })
                .collect();
            let row_hs: Vec<f32> = cells.iter().map(|r| px * 1.9 + (r.iter().map(|c| c.len()).max().unwrap_or(1).max(1) - 1) as f32 * lh).collect();
            let w = widths.iter().map(|w| w + 2.0 * cell_pad).sum::<f32>() + 2.0 * (pad - cell_pad).max(0.0);
            let th = if e.title.is_empty() { 0.0 } else { px * 1.7 };
            let h = th + row_hs.iter().sum::<f32>() + pad;
            let mut pm = panel_frame(w, h, px, bg, op)?;
            if !e.title.is_empty() {
                draw_lines(&mut pm, fonts, std::slice::from_ref(&e.title), Weight::SemiBold, px, MARGIN + pad, MARGIN + pad * 0.5, w - 2.0 * pad, Align::Left, muted, op);
            }
            let mut ry = MARGIN + pad * 0.5 + th;
            for (ri, r) in cells.iter().enumerate() {
                let row_h = row_hs[ri];
                if ri > 0 {
                    let sep = SkRect::from_xywh(MARGIN + pad * 0.6, ry, w - pad * 1.2, 1.0)?;
                    pm.fill_rect(sep, &paint([255, 255, 255, if ri == 1 { 60 } else { 26 }], op), Transform::identity(), None);
                }
                let mut cx = MARGIN + (pad - cell_pad).max(0.0);
                for (ci, ls) in r.iter().enumerate() {
                    let wgt = if ri == 0 { Weight::SemiBold } else { Weight::Regular };
                    let cap = fonts.cap_height(wgt, px);
                    let block = ls.len() as f32 * lh;
                    for (li, l) in ls.iter().enumerate() {
                        let y = ry + (row_h - block) / 2.0 + li as f32 * lh + (lh + cap) / 2.0;
                        fonts.draw(&mut pm, l, wgt, px, 0.0, cx + cell_pad, y, &paint(if ri == 0 { fg } else { muted }, op), Transform::identity());
                    }
                    cx += widths[ci] + 2.0 * cell_pad;
                }
                ry += row_h;
            }
            let l = left_of(w);
            Some(Rendered { pm, x: (l - MARGIN) as i32, y: (e.y - MARGIN) as i32 })
        }
        Kind::Grid => {
            // Equal square cells with glyphs centred: a tic-tac-toe board,
            // not a table squeezed around empty cells.
            let rows = e.rows.len().max(1);
            let cols = e.rows.iter().map(|r| r.len()).max().unwrap_or(0).max(1);
            let cell = if e.w > 0.0 { e.w / cols as f32 } else { px * 4.0 }.clamp(px * 1.6, px * 10.0);
            let gw = cell * cols as f32;
            let gh = cell * rows as f32;
            let th = if e.title.is_empty() { 0.0 } else { px * 1.7 };
            let w = gw + 2.0 * pad;
            let h = gh + 2.0 * pad + th;
            let mut pm = panel_frame(w, h, px, bg, op)?;
            if !e.title.is_empty() {
                draw_lines(&mut pm, fonts, std::slice::from_ref(&e.title), Weight::SemiBold, px, MARGIN + pad, MARGIN + pad * 0.5, w - 2.0 * pad, Align::Center, muted, op);
            }
            let (x0, y0) = (MARGIN + pad, MARGIN + pad + th);
            let line = paint([255, 255, 255, 150], op);
            let lw = (px * 0.12).max(2.0);
            for c in 1..cols {
                let r = SkRect::from_xywh(x0 + c as f32 * cell - lw / 2.0, y0 + cell * 0.08, lw, gh - cell * 0.16)?;
                pm.fill_rect(r, &line, Transform::identity(), None);
            }
            for r in 1..rows {
                let rr = SkRect::from_xywh(x0 + cell * 0.08, y0 + r as f32 * cell - lw / 2.0, gw - cell * 0.16, lw)?;
                pm.fill_rect(rr, &line, Transform::identity(), None);
            }
            let gpx = cell * 0.55;
            for (ri, r) in e.rows.iter().enumerate() {
                for (ci, c) in r.iter().enumerate() {
                    let t = c.trim();
                    if t.is_empty() {
                        continue;
                    }
                    let t: String = t.chars().take(3).collect();
                    let tw = fonts.measure(&t, Weight::SemiBold, gpx, 0.0);
                    let cap = fonts.cap_height(Weight::SemiBold, gpx);
                    let cx = x0 + ci as f32 * cell + (cell - tw) / 2.0;
                    let cy = y0 + ri as f32 * cell + (cell + cap) / 2.0;
                    fonts.draw(&mut pm, &t, Weight::SemiBold, gpx, 0.0, cx, cy, &paint(fg, op), Transform::identity());
                }
            }
            let l = left_of(w);
            Some(Rendered { pm, x: (l - MARGIN) as i32, y: (e.y - MARGIN) as i32 })
        }
        _ => None,
    }
}

/// Polylines a shape is drawn along (for write-on), in desktop px.
fn shape_polyline(e: &Element) -> Vec<(f32, f32)> {
    match e.kind {
        Kind::Line => vec![(e.x, e.y), (e.x2, e.y2)],
        Kind::Arrow => {
            let head = e.style.stroke.max(1.5) * 3.2 + 8.0;
            let len = ((e.x2 - e.x).powi(2) + (e.y2 - e.y).powi(2)).sqrt().max(1.0);
            let k = ((len - head * 0.8) / len).max(0.0);
            vec![(e.x, e.y), (e.x + (e.x2 - e.x) * k, e.y + (e.y2 - e.y) * k)]
        }
        Kind::Path => e.points.clone(),
        Kind::Circle => {
            let (cx, cy, rx, ry) = (e.x + e.w / 2.0, e.y + e.h / 2.0, e.w / 2.0, e.h / 2.0);
            (0..=72)
                .map(|i| {
                    let a = -std::f32::consts::FRAC_PI_2 + i as f32 / 72.0 * std::f32::consts::TAU;
                    (cx + rx * a.cos(), cy + ry * a.sin())
                })
                .collect()
        }
        Kind::Rect => {
            let rr = (e.w.min(e.h) * 0.12).min(24.0);
            let (x0, y0, x1, y1) = (e.x, e.y, e.x + e.w, e.y + e.h);
            let mut v = vec![];
            let corner = |v: &mut Vec<(f32, f32)>, cx: f32, cy: f32, a0: f32| {
                for i in 0..=6 {
                    let a = a0 + i as f32 / 6.0 * std::f32::consts::FRAC_PI_2;
                    v.push((cx + rr * a.cos(), cy + rr * a.sin()));
                }
            };
            use std::f32::consts::PI;
            corner(&mut v, x0 + rr, y0 + rr, PI);
            corner(&mut v, x1 - rr, y0 + rr, -PI / 2.0);
            corner(&mut v, x1 - rr, y1 - rr, 0.0);
            corner(&mut v, x0 + rr, y1 - rr, PI / 2.0);
            v.push((x0, y0 + rr));
            v
        }
        _ => vec![],
    }
}

/// Length of the stroke a shape is drawn along, desktop px.
pub fn stroke_len(e: &Element) -> f32 {
    if e.kind == Kind::Highlight {
        return e.w.max(1.0);
    }
    let p = shape_polyline(e);
    p.windows(2).map(|w| ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt()).sum()
}

fn render_shape(e: &Element, rv: &Reveal) -> Option<Rendered> {
    let prog = rv.progress.clamp(0.0, 1.0);
    let full = prog >= 1.0;
    let mut out = if full { render_shape_full(e)? } else { render_shape_partial(e, prog)? };
    // The pen rides the tip, then rests just past the end.
    if let Some(pen) = rv.pen.filter(|p| p.scale > 0.01 && e.kind != Kind::Highlight) {
        let pts = shape_polyline(e);
        if pts.len() >= 2 {
            let (tip, dir) = point_at(&pts, prog);
            let sw = e.style.stroke.max(1.5);
            let r = (sw * 1.5).max(5.0);
            let off = pen.rest * r * 1.6;
            let (x, y) = (tip.0 + dir.0 * off - out.x as f32, tip.1 + dir.1 * off - out.y as f32);
            draw_pen(&mut out.pm, x, y, r, pen, e.style.color, e.style.opacity);
        }
    }
    Some(out)
}

/// Point at fraction `t` of a polyline's length, and the unit direction there.
fn point_at(pts: &[(f32, f32)], t: f32) -> ((f32, f32), (f32, f32)) {
    let segs: Vec<f32> = pts.windows(2).map(|w| ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt()).collect();
    let total: f32 = segs.iter().sum::<f32>().max(1e-3);
    let mut want = total * t.clamp(0.0, 1.0);
    for (i, l) in segs.iter().enumerate() {
        let (a, b) = (pts[i], pts[i + 1]);
        let dir = if *l > 1e-3 { ((b.0 - a.0) / l, (b.1 - a.1) / l) } else { (1.0, 0.0) };
        if want <= *l || i == segs.len() - 1 {
            let k = (want / l.max(1e-3)).clamp(0.0, 1.0);
            return ((a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k), dir);
        }
        want -= l;
    }
    (pts[0], (1.0, 0.0))
}

/// The first `t` of a shape's stroke, in the same pixmap frame as the full
/// render (so the window never moves or resizes mid-animation).
fn render_shape_partial(e: &Element, t: f32) -> Option<Rendered> {
    // Use the full render's frame, then draw onto a clean pixmap of that size.
    let frame = render_shape_full(e)?;
    let (ox, oy) = (frame.x as f32, frame.y as f32);
    let mut pm = new_pm(frame.pm.width() as f32, frame.pm.height() as f32)?;
    let st = &e.style;
    let op = st.opacity;
    let tr = Transform::from_translate(-ox, -oy);
    if e.kind == Kind::Highlight {
        let w = (e.w * t).max(1.0);
        let p = squircle(e.x, e.y, w, e.h, (w.min(e.h) * 0.12).min(10.0));
        pm.fill_path(&p, &paint(st.color, 1.0).clone_with_alpha(op), FillRule::Winding, tr, None);
        return Some(Rendered { pm, x: frame.x, y: frame.y });
    }
    let sw = st.stroke.max(1.5);
    let pts = shape_polyline(e);
    if pts.len() < 2 {
        return Some(Rendered { pm, x: frame.x, y: frame.y });
    }
    let shaft_t = if e.kind == Kind::Arrow { (t / 0.85).min(1.0) } else { t };
    let (tip, _) = point_at(&pts, shaft_t);
    let segs: Vec<f32> = pts.windows(2).map(|w| ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt()).collect();
    let want = segs.iter().sum::<f32>() * shaft_t;
    let mut pb = PathBuilder::new();
    pb.move_to(pts[0].0, pts[0].1);
    let mut acc = 0.0;
    for (i, l) in segs.iter().enumerate() {
        if acc + l >= want {
            break;
        }
        pb.line_to(pts[i + 1].0, pts[i + 1].1);
        acc += l;
    }
    pb.line_to(tip.0, tip.1);
    let stroke = Stroke { width: sw, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
    let halo = Stroke { width: sw + 4.0, ..stroke.clone() };
    if let Some(p) = pb.finish() {
        pm.stroke_path(&p, &paint([0, 0, 0, 110], op), &halo, tr, None);
        pm.stroke_path(&p, &paint(st.color, op), &stroke, tr, None);
    }
    if e.kind == Kind::Arrow && t > 0.85 {
        // The head fades in over the last part of the stroke.
        let a = ((t - 0.85) / 0.15).clamp(0.0, 1.0);
        let head = sw * 3.2 + 8.0;
        let (x0, y0, x1, y1) = (e.x, e.y, e.x2, e.y2);
        let len = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt().max(1.0);
        let (ux, uy) = ((x1 - x0) / len, (y1 - y0) / len);
        let (px_, py_) = (-uy, ux);
        let mut hb = PathBuilder::new();
        hb.move_to(x1, y1);
        hb.line_to(x1 - ux * head + px_ * head * 0.55, y1 - uy * head + py_ * head * 0.55);
        hb.line_to(x1 - ux * head - px_ * head * 0.55, y1 - uy * head - py_ * head * 0.55);
        hb.close();
        if let Some(h) = hb.finish() {
            pm.fill_path(&h, &paint(st.color, op * a), FillRule::Winding, tr, None);
            pm.stroke_path(&h, &paint(st.color, op * a), &Stroke { width: sw * 0.6, line_join: LineJoin::Round, ..Stroke::default() }, tr, None);
        }
    }
    Some(Rendered { pm, x: frame.x, y: frame.y })
}

fn render_shape_full(e: &Element) -> Option<Rendered> {
    let st = &e.style;
    let sw = st.stroke.max(1.5);
    let op = st.opacity;
    let head = sw * 3.2 + 8.0;
    let pts: Vec<(f32, f32)> = match e.kind {
        Kind::Arrow | Kind::Line => vec![(e.x, e.y), (e.x2, e.y2)],
        Kind::Path => e.points.clone(),
        _ => vec![(e.x, e.y), (e.x + e.w, e.y + e.h)],
    };
    if pts.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
        return None;
    }
    let m = MARGIN + sw + if e.kind == Kind::Arrow { head } else { 0.0 };
    let minx = pts.iter().map(|p| p.0).fold(f32::MAX, f32::min) - m;
    let miny = pts.iter().map(|p| p.1).fold(f32::MAX, f32::min) - m;
    let maxx = pts.iter().map(|p| p.0).fold(f32::MIN, f32::max) + m;
    let maxy = pts.iter().map(|p| p.1).fold(f32::MIN, f32::max) + m;
    let mut pm = new_pm(maxx - minx, maxy - miny)?;
    let t = Transform::from_translate(-minx, -miny);
    let stroke = Stroke { width: sw, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
    let halo = Stroke { width: sw + 4.0, ..stroke.clone() };
    let color = paint(st.color, op);
    let dark = paint([0, 0, 0, 110], op);
    match e.kind {
        Kind::Highlight => {
            let p = squircle(e.x, e.y, e.w, e.h, (e.w.min(e.h) * 0.12).min(10.0));
            pm.fill_path(&p, &paint(st.color, 1.0).clone_with_alpha(st.opacity), FillRule::Winding, t, None);
        }
        Kind::Rect => {
            let p = squircle(e.x, e.y, e.w, e.h, (e.w.min(e.h) * 0.12).min(24.0));
            pm.stroke_path(&p, &dark, &halo, t, None);
            pm.stroke_path(&p, &color, &stroke, t, None);
        }
        Kind::Circle => {
            let p = PathBuilder::from_oval(SkRect::from_xywh(e.x, e.y, e.w, e.h)?)?;
            pm.stroke_path(&p, &dark, &halo, t, None);
            pm.stroke_path(&p, &color, &stroke, t, None);
        }
        Kind::Line | Kind::Path => {
            let mut pb = PathBuilder::new();
            pb.move_to(pts[0].0, pts[0].1);
            for p in &pts[1..] {
                pb.line_to(p.0, p.1);
            }
            let p = pb.finish()?;
            pm.stroke_path(&p, &dark, &halo, t, None);
            pm.stroke_path(&p, &color, &stroke, t, None);
        }
        Kind::Arrow => {
            let (x0, y0, x1, y1) = (e.x, e.y, e.x2, e.y2);
            let len = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt().max(1.0);
            let (ux, uy) = ((x1 - x0) / len, (y1 - y0) / len);
            let (bx, by) = (x1 - ux * head * 0.8, y1 - uy * head * 0.8);
            let mut pb = PathBuilder::new();
            pb.move_to(x0, y0);
            pb.line_to(bx, by);
            let shaft = pb.finish()?;
            let mut hb = PathBuilder::new();
            let (px_, py_) = (-uy, ux);
            hb.move_to(x1, y1);
            hb.line_to(x1 - ux * head + px_ * head * 0.55, y1 - uy * head + py_ * head * 0.55);
            hb.line_to(x1 - ux * head - px_ * head * 0.55, y1 - uy * head - py_ * head * 0.55);
            hb.close();
            let headp = hb.finish()?;
            pm.stroke_path(&shaft, &dark, &halo, t, None);
            pm.stroke_path(&headp, &dark, &Stroke { width: 4.0, line_join: LineJoin::Round, ..Stroke::default() }, t, None);
            pm.stroke_path(&shaft, &color, &stroke, t, None);
            pm.fill_path(&headp, &color, FillRule::Winding, t, None);
            pm.stroke_path(&headp, &color, &Stroke { width: sw * 0.6, line_join: LineJoin::Round, ..Stroke::default() }, t, None);
        }
        _ => return None,
    }
    Some(Rendered { pm, x: minx as i32, y: miny as i32 })
}

trait WithAlpha {
    fn clone_with_alpha(&self, a: f32) -> Paint<'static>;
}
impl WithAlpha for Paint<'_> {
    fn clone_with_alpha(&self, a: f32) -> Paint<'static> {
        let mut p = Paint::default();
        if let tiny_skia::Shader::SolidColor(c) = &self.shader {
            let mut c = *c;
            c.apply_opacity(a);
            p.set_color(c);
        }
        p.anti_alias = true;
        p
    }
}
