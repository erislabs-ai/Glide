//! Landing-page demo: a scripted motion piece rendered with Glide's own HUD,
//! pen animation and cursor renderers over mock desktop apps (generic, no
//! real product UIs). Not a screen recording.
//!
//! `cargo run --release -p glide-hud --features preview --bin demo-video -- out/`
//! writes out/frames.rgba (1920x1080 RGBA, 30 fps) and stills.

use glide_core::canvas::{Canvas, CanvasOp};
use glide_core::geometry::{CoordMap, Rect};
use glide_hud::anim::{Animator, HudFrame};
use glide_hud::cursor::{cursor_canvas, render_cursor, DOT_X, DOT_Y};
use glide_hud::hud::{canvas_size, draw_mark, HudRenderer};
use glide_hud::icons::{self, Icon};
use glide_hud::shapes::{circle, pill, shadow, solid, squircle};
use glide_hud::text::{Fonts, Weight};
use glide_hud::{HudModel, HudState};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use tiny_skia::{Color, FillRule, GradientStop, LineCap, LinearGradient, Paint, PathBuilder, Pixmap, PixmapPaint, Point, SpreadMode, Stroke, Transform};

const W: u32 = 1920;
const H: u32 = 1080;
const S: f32 = 1.5; // HUD scale (a 1280x720 desktop at 150%)
const FPS: f64 = 30.0;
const END: f64 = 28.5;

fn ease(t: f64) -> f32 {
    let t = t.clamp(0.0, 1.0);
    (if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }) as f32
}
fn ease_out(t: f64) -> f32 {
    let t = t.clamp(0.0, 1.0);
    (1.0 - (1.0 - t).powi(3)) as f32
}
/// 0 -> 1 over [a, a+d], held, then 1 -> 0 over [b, b+d].
fn window(t: f64, a: f64, b: f64, d: f64) -> f32 {
    ease((t - a) / d).min(1.0 - ease((t - b) / d))
}
fn rgba(r: u8, g: u8, b: u8, a: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(Color::from_rgba8(r, g, b, (a.clamp(0.0, 1.0) * 255.0) as u8));
    p.anti_alias = true;
    p
}
fn fill(pm: &mut Pixmap, path: &tiny_skia::Path, p: &Paint, t: Transform) {
    pm.fill_path(path, p, FillRule::Winding, t, None);
}

fn wallpaper() -> Pixmap {
    let mut pm = Pixmap::new(W, H).unwrap();
    let mut p = Paint::default();
    p.shader = LinearGradient::new(
        Point::from_xy(0.0, 0.0),
        Point::from_xy(W as f32 * 0.35, H as f32),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(84, 150, 196, 255)),
            GradientStop::new(0.5, Color::from_rgba8(170, 202, 220, 255)),
            GradientStop::new(1.0, Color::from_rgba8(226, 214, 190, 255)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    pm.fill_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, W as f32, H as f32).unwrap(), &p, Transform::identity(), None);
    // Fine grain so the gradient does not band in video.
    let mut seed: u32 = 0x9e3779b9;
    for px in pm.data_mut().chunks_exact_mut(4) {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let n = (seed % 7) as i16 - 3;
        for c in px.iter_mut().take(3) {
            *c = (*c as i16 + n).clamp(0, 255) as u8;
        }
    }
    // A generic dock.
    let dock = squircle(760.0, 1010.0, 400.0, 56.0, 18.0);
    shadow(&mut pm, &dock, 4.0, 16.0, 50, Transform::identity());
    fill(&mut pm, &dock, &rgba(250, 250, 252, 0.72), Transform::identity());
    let cols = [(64, 120, 190), (230, 160, 60), (70, 160, 120), (40, 44, 52), (200, 90, 70)];
    for (i, c) in cols.iter().enumerate() {
        let x = 790.0 + i as f32 * 72.0;
        fill(&mut pm, &squircle(x, 1020.0, 36.0, 36.0, 10.0), &rgba(c.0, c.1, c.2, 1.0), Transform::identity());
    }
    pm
}

/// A window's chrome (shadow, body, title bar), rendered once.
struct Win {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    pm: Pixmap,
}
const M: f32 = 60.0;
fn make_win(fonts: &Fonts, x: f32, y: f32, w: f32, h: f32, title: &str, body: (u8, u8, u8), dark: bool) -> Win {
    let mut pm = Pixmap::new((w + 2.0 * M) as u32, (h + 2.0 * M) as u32).unwrap();
    let path = squircle(M, M, w, h, 22.0);
    shadow(&mut pm, &path, 18.0, 46.0, 90, Transform::identity());
    fill(&mut pm, &path, &rgba(body.0, body.1, body.2, 1.0), Transform::identity());
    let bar = if dark { (26, 30, 35) } else { (238, 238, 242) };
    let mut pb = PathBuilder::new();
    pb.push_rect(tiny_skia::Rect::from_xywh(M, M, w, 52.0).unwrap());
    let barp = pb.finish().unwrap();
    let mut clip = tiny_skia::Mask::new(pm.width(), pm.height()).unwrap();
    clip.fill_path(&path, FillRule::Winding, true, Transform::identity());
    pm.fill_path(&barp, &rgba(bar.0, bar.1, bar.2, 1.0), FillRule::Winding, Transform::identity(), Some(&clip));
    for i in 0..3 {
        fill(&mut pm, &circle(M + 26.0 + i as f32 * 22.0, M + 26.0, 6.5), &rgba(if dark { 80 } else { 196 }, if dark { 84 } else { 196 }, if dark { 92 } else { 204 }, 1.0), Transform::identity());
    }
    let tw = fonts.measure(title, Weight::Medium, 20.0, 0.0);
    let col = if dark { (200, 202, 210) } else { (70, 70, 78) };
    fonts.draw(&mut pm, title, Weight::Medium, 20.0, 0.0, M + (w - tw) / 2.0, M + 33.0, &rgba(col.0, col.1, col.2, 1.0), Transform::identity());
    Win { x, y, w, h, pm }
}
fn blit(frame: &mut Pixmap, pm: &Pixmap, x: f32, y: f32, a: f32) {
    if a > 0.003 {
        frame.draw_pixmap(x.round() as i32, y.round() as i32, pm.as_ref(), &PixmapPaint { opacity: a.min(1.0), ..Default::default() }, Transform::identity(), None);
    }
}
/// Window open/close: fade plus a small rise. Returns (alpha, dy).
fn win_anim(t: f64, open: f64, close: f64) -> (f32, f32) {
    let a = window(t, open, close, 0.35);
    let rise = (1.0 - ease_out((t - open) / 0.45)) * 18.0;
    (a, rise)
}

const THUMBS: [((u8, u8, u8), (u8, u8, u8)); 6] = [
    ((40, 120, 150), (120, 200, 190)),
    ((210, 140, 60), (240, 200, 120)),
    ((60, 80, 130), (120, 150, 210)),
    ((50, 130, 90), (150, 200, 140)),
    ((170, 130, 100), (230, 200, 160)),
    ((30, 90, 160), (90, 170, 230)),
];
fn thumb(frame: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, c: ((u8, u8, u8), (u8, u8, u8)), a: f32, r: f32) {
    let mut p = Paint::default();
    p.anti_alias = true;
    p.shader = LinearGradient::new(Point::from_xy(x, y), Point::from_xy(x + w, y + h), vec![GradientStop::new(0.0, Color::from_rgba8(c.0 .0, c.0 .1, c.0 .2, (a * 255.0) as u8)), GradientStop::new(1.0, Color::from_rgba8(c.1 .0, c.1 .1, c.1 .2, (a * 255.0) as u8))], SpreadMode::Pad, Transform::identity()).unwrap();
    fill(frame, &squircle(x, y, w, h, r), &p, Transform::identity());
    // Soft hills, so thumbnails read as pictures.
    let mut pb = PathBuilder::new();
    pb.move_to(x, y + h * 0.75);
    pb.quad_to(x + w * 0.3, y + h * 0.45, x + w * 0.55, y + h * 0.7);
    pb.quad_to(x + w * 0.8, y + h * 0.9, x + w, y + h * 0.6);
    pb.line_to(x + w, y + h - r);
    pb.line_to(x + r, y + h - 1.0);
    pb.close();
    fill(frame, &pb.finish().unwrap(), &rgba(255, 255, 255, 0.16 * a), Transform::identity());
}
fn play_glyph(frame: &mut Pixmap, cx: f32, cy: f32, s: f32, a: f32) {
    fill(frame, &circle(cx, cy, s), &rgba(0, 0, 0, 0.35 * a), Transform::identity());
    let mut pb = PathBuilder::new();
    pb.move_to(cx - s * 0.32, cy - s * 0.45);
    pb.line_to(cx + s * 0.5, cy);
    pb.line_to(cx - s * 0.32, cy + s * 0.45);
    pb.close();
    fill(frame, &pb.finish().unwrap(), &rgba(255, 255, 255, a), Transform::identity());
}

/// The videos app: search results, then the player.
fn videos_content(frame: &mut Pixmap, fonts: &Fonts, w: &Win, a: f32, dy: f32, query: &str, player: f32, progress: f32) {
    let (x, y) = (w.x, w.y + dy + 52.0);
    // Search field.
    let sx = x + 40.0;
    fill(frame, &pill(sx, y + 24.0, w.w - 80.0, 52.0), &rgba(242, 242, 245, a), Transform::identity());
    let mut st = Paint::default();
    st.set_color(Color::from_rgba8(120, 120, 128, (a * 255.0) as u8));
    let mut pb = PathBuilder::new();
    pb.push_circle(sx + 30.0, y + 48.0, 9.0);
    frame.stroke_path(&pb.finish().unwrap(), &st, &Stroke { width: 2.5, ..Default::default() }, Transform::identity(), None);
    let mut pb = PathBuilder::new();
    pb.move_to(sx + 37.0, y + 55.0);
    pb.line_to(sx + 44.0, y + 62.0);
    frame.stroke_path(&pb.finish().unwrap(), &st, &Stroke { width: 2.5, line_cap: LineCap::Round, ..Default::default() }, Transform::identity(), None);
    fonts.draw(frame, query, Weight::Regular, 22.0, 0.0, sx + 58.0, y + 57.0, &rgba(30, 30, 34, a), Transform::identity());
    let ra = a * (1.0 - player);
    if ra > 0.01 {
        let (tw, th, gap) = (352.0, 198.0, 32.0);
        for i in 0..6 {
            let (c, r) = ((i % 3) as f32, (i / 3) as f32);
            let tx = x + 40.0 + c * (tw + gap);
            let ty = y + 104.0 + r * (th + 92.0);
            thumb(frame, tx, ty, tw, th, THUMBS[i], ra, 14.0);
            play_glyph(frame, tx + tw / 2.0, ty + th / 2.0, 26.0, ra * 0.9);
            fill(frame, &pill(tx, ty + th + 16.0, tw * 0.82, 14.0), &rgba(40, 40, 46, 0.75 * ra), Transform::identity());
            fill(frame, &pill(tx, ty + th + 40.0, tw * 0.5, 12.0), &rgba(150, 150, 158, 0.6 * ra), Transform::identity());
        }
    }
    if player > 0.01 {
        let pa = a * player;
        let (px, py, pw, ph) = (x + 40.0, y + 104.0, w.w - 80.0, 470.0);
        thumb(frame, px, py, pw, ph, THUMBS[0], pa, 16.0);
        // Gentle motion in the "video".
        let wob = (progress * 40.0).sin() * 8.0;
        fill(frame, &circle(px + pw * 0.72 + wob, py + ph * 0.32, 54.0), &rgba(255, 236, 190, 0.55 * pa), Transform::identity());
        fill(frame, &pill(px + 24.0, py + ph - 26.0, pw - 48.0, 6.0), &rgba(255, 255, 255, 0.35 * pa), Transform::identity());
        fill(frame, &pill(px + 24.0, py + ph - 26.0, (pw - 48.0) * progress.max(0.01), 6.0), &rgba(255, 255, 255, 0.95 * pa), Transform::identity());
        fonts.draw(frame, "lo-fi beats to relax and study to", Weight::SemiBold, 26.0, 0.0, px, py + ph + 44.0, &rgba(28, 28, 32, pa), Transform::identity());
        fill(frame, &pill(px, py + ph + 62.0, 260.0, 12.0), &rgba(150, 150, 158, 0.6 * pa), Transform::identity());
    }
}

fn whiteboard_content(frame: &mut Pixmap, fonts: &Fonts, w: &Win, a: f32, dy: f32) -> [(f32, f32, f32, f32); 3] {
    let y0 = w.y + dy + 52.0;
    let boxes = [(w.x + 110.0, y0 + 290.0, "You speak"), (w.x + 540.0, y0 + 290.0, "Glide"), (w.x + 970.0, y0 + 290.0, "Your PC")];
    let mut out = [(0.0, 0.0, 0.0, 0.0); 3];
    for (i, (bx, by, label)) in boxes.iter().enumerate() {
        let (bw, bh) = (260.0, 120.0);
        let p = squircle(*bx, *by, bw, bh, 26.0);
        fill(frame, &p, &rgba(226, 236, 248, a), Transform::identity());
        let mut st = Paint::default();
        st.set_color(Color::from_rgba8(120, 150, 190, (a * 255.0) as u8));
        st.anti_alias = true;
        frame.stroke_path(&p, &st, &Stroke { width: 2.5, ..Default::default() }, Transform::identity(), None);
        let tw = fonts.measure(label, Weight::SemiBold, 30.0, 0.0);
        fonts.draw(frame, label, Weight::SemiBold, 30.0, 0.0, bx + (bw - tw) / 2.0, by + 70.0, &rgba(30, 48, 80, a), Transform::identity());
        out[i] = (*bx, *by, bw, bh);
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Hand {
    Rock,
    Paper,
    Scissors,
}
fn draw_hand(frame: &mut Pixmap, cx: f32, cy: f32, hand: Hand, a: f32, flip: bool) {
    let skin = rgba(232, 196, 166, a);
    let line = {
        let mut p = rgba(150, 110, 84, a);
        p.anti_alias = true;
        p
    };
    let sgn = if flip { -1.0 } else { 1.0 };
    match hand {
        Hand::Rock => {
            fill(frame, &squircle(cx - 44.0, cy - 40.0, 88.0, 80.0, 30.0), &skin, Transform::identity());
            for i in 0..3 {
                let x = cx - 22.0 + i as f32 * 22.0;
                let mut pb = PathBuilder::new();
                pb.move_to(x, cy - 34.0);
                pb.line_to(x, cy - 12.0);
                frame.stroke_path(&pb.finish().unwrap(), &line, &Stroke { width: 3.0, line_cap: LineCap::Round, ..Default::default() }, Transform::identity(), None);
            }
        }
        Hand::Paper => {
            fill(frame, &squircle(cx - 44.0, cy - 10.0, 88.0, 64.0, 24.0), &skin, Transform::identity());
            for i in 0..4 {
                let x = cx - 40.0 + i as f32 * 22.0;
                fill(frame, &pill(x, cy - 70.0 + (i as f32 - 1.5).abs() * 8.0, 18.0, 74.0), &skin, Transform::identity());
            }
            fill(frame, &pill(cx + sgn * 44.0 - 9.0, cy - 10.0, 18.0, 46.0), &skin, Transform::identity());
        }
        Hand::Scissors => {
            fill(frame, &squircle(cx - 40.0, cy - 10.0, 80.0, 62.0, 26.0), &skin, Transform::identity());
            for (dx, rot) in [(-14.0, -0.28), (14.0, 0.28)] {
                let t = Transform::from_rotate_at(rot * 57.3, cx + dx, cy);
                fill(frame, &pill(cx + dx - 9.0, cy - 86.0, 18.0, 84.0), &skin, t);
            }
        }
    }
}
fn person(frame: &mut Pixmap, cx: f32, top: f32, bottom: f32, col: (u8, u8, u8), a: f32) {
    fill(frame, &circle(cx, top + 70.0, 66.0), &rgba(col.0, col.1, col.2, a), Transform::identity());
    fill(frame, &squircle(cx - 150.0, top + 160.0, 300.0, bottom - top - 160.0 + 30.0, 90.0), &rgba(col.0.saturating_sub(20), col.1.saturating_sub(20), col.2.saturating_sub(20), a), Transform::identity());
}

/// Bottom-centre caption of what the user says (marketing overlay).
fn caption(fonts: &Fonts, text: &str) -> Option<Pixmap> {
    if text.is_empty() {
        return None;
    }
    let px = 36.0;
    let tw = fonts.measure(text, Weight::Medium, px, -0.01);
    let m = 30.0;
    let (pw, ph) = (tw + 100.0, 76.0);
    let mut layer = Pixmap::new((pw + 2.0 * m) as u32, (ph + 2.0 * m) as u32).unwrap();
    let p = pill(m, m, pw, ph);
    shadow(&mut layer, &p, 8.0, 24.0, 70, Transform::identity());
    fill(&mut layer, &p, &rgba(17, 17, 19, 0.9), Transform::identity());
    fill(&mut layer, &circle(m + 38.0, m + ph / 2.0, 20.0), &rgba(250, 250, 250, 1.0), Transform::identity());
    icons::draw(&mut layer, Icon::Mic, m + 28.0, m + ph / 2.0 - 10.0, 20.0, &solid((17, 17, 19), 255), Transform::identity());
    fonts.draw(&mut layer, text, Weight::Medium, px, -0.01, m + 72.0, m + ph / 2.0 + 13.0, &rgba(250, 250, 250, 1.0), Transform::identity());
    Some(layer)
}

enum Ev {
    Hud(HudState, &'static str),
    Watch(Option<&'static str>),
    Say(&'static str),
    Reply(&'static str),
    Draw(Value),
    Remove(&'static str),
    Clear,
}

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "demo-out".into());
    std::fs::create_dir_all(&out).unwrap();
    let fonts = Fonts::new();
    let bg = wallpaper();
    let videos = make_win(&fonts, 360.0, 200.0, 1200.0, 740.0, "Videos", (255, 255, 255), false);
    let board = make_win(&fonts, 300.0, 210.0, 1320.0, 740.0, "Whiteboard", (253, 253, 254), false);
    let camera = make_win(&fonts, 380.0, 200.0, 1160.0, 760.0, "Camera", (36, 42, 48), true);
    let map = CoordMap::new(Rect::new(0, 0, W as i32, H as i32), W, H);

    let bx = |i: usize| board.x + [110.0, 540.0, 970.0][i];
    let by = board.y + 52.0 + 290.0;
    let script: Vec<(f64, Ev)> = vec![
        // Scene 1: video.
        (3.05, Ev::Hud(HudState::Listening, "")),
        (3.2, Ev::Say("Play")),
        (3.45, Ev::Say("Play some")),
        (3.7, Ev::Say("Play some lo-fi")),
        (3.95, Ev::Say("Play some lo-fi beats")),
        (4.55, Ev::Hud(HudState::Acting, "Searching Videos for lo-fi beats")),
        (5.5, Ev::Say("")),
        (5.7, Ev::Hud(HudState::Acting, "Clicking the first video")),
        (6.75, Ev::Reply("Playing it.")),
        (7.0, Ev::Hud(HudState::Idle, "")),
        (9.0, Ev::Remove("reply")),
        // Scene 2: whiteboard.
        (9.9, Ev::Hud(HudState::Listening, "")),
        (10.05, Ev::Say("Explain")),
        (10.3, Ev::Say("Explain this")),
        (10.55, Ev::Say("Explain this diagram")),
        (11.1, Ev::Hud(HudState::Acting, "Drawing on your screen")),
        (11.3, Ev::Draw(json!({"id":"a1","kind":"arrow","x":bx(0)+270.0,"y":by+60.0,"to_x":bx(1)-14.0,"to_y":by+60.0,"style":{"color":"#1f4fa0","stroke_width":5}}))),
        (11.75, Ev::Draw(json!({"id":"l1","kind":"text","text":"you talk","x":(bx(0)+270.0+bx(1))/2.0,"y":by-56.0,"style":{"font_size":30,"color":"#1f4fa0","weight":"semibold"}}))),
        (12.3, Ev::Draw(json!({"id":"a2","kind":"arrow","x":bx(1)+270.0,"y":by+60.0,"to_x":bx(2)-14.0,"to_y":by+60.0,"style":{"color":"#1f4fa0","stroke_width":5}}))),
        (12.75, Ev::Draw(json!({"id":"l2","kind":"text","text":"it clicks and types","x":(bx(1)+270.0+bx(2))/2.0,"y":by-56.0,"style":{"font_size":30,"color":"#1f4fa0","weight":"semibold"}}))),
        (13.4, Ev::Draw(json!({"id":"c1","kind":"circle","x":bx(1)-34.0,"y":by-30.0,"w":328.0,"h":180.0,"style":{"color":"#e07a1f","stroke_width":5}}))),
        (13.9, Ev::Draw(json!({"id":"l3","kind":"text","text":"sees your screen","x":bx(1)+130.0,"y":by+176.0,"style":{"font_size":30,"color":"#c4620f","weight":"semibold"}}))),
        (13.6, Ev::Say("")),
        (14.6, Ev::Reply("That's the whole loop.")),
        (14.8, Ev::Hud(HudState::Idle, "")),
        (16.2, Ev::Clear),
        // Scene 3: game.
        (17.0, Ev::Hud(HudState::Listening, "")),
        (17.15, Ev::Say("Keep")),
        (17.4, Ev::Say("Keep score")),
        (17.65, Ev::Say("Keep score of rock")),
        (17.9, Ev::Say("Keep score of rock paper scissors")),
        (18.6, Ev::Hud(HudState::Listening, "")),
        (18.6, Ev::Watch(Some("rock-paper-scissors score"))),
        (18.9, Ev::Draw(json!({"id":"luke","kind":"label","text":"Luke","x":camera.x+330.0,"y":camera.y+150.0,"style":{"font_size":38,"weight":"semibold"}}))),
        (19.3, Ev::Draw(json!({"id":"ryan","kind":"label","text":"Ryan","x":camera.x+830.0,"y":camera.y+150.0,"style":{"font_size":38,"weight":"semibold"}}))),
        (19.4, Ev::Say("")),
        (19.7, Ev::Draw(json!({"id":"score","kind":"scoreboard","title":"Rock paper scissors","scores":[{"name":"Luke","score":0},{"name":"Ryan","score":0}],"x":camera.x+camera.w+40.0,"y":camera.y+90.0,"style":{"font_size":22}}))),
        (21.55, Ev::Draw(json!({"id":"win1","kind":"text","text":"Rock wins","x":camera.x+330.0,"y":camera.y+560.0,"style":{"font_size":34,"weight":"bold"},"duration_s":2}))),
        (21.7, Ev::Draw(json!({"id":"score","scores":[{"name":"Luke","score":1},{"name":"Ryan","score":0}]}))),
        (21.9, Ev::Reply("Luke takes round one.")),
        (24.25, Ev::Draw(json!({"id":"win2","kind":"text","text":"Scissors win","x":camera.x+830.0,"y":camera.y+560.0,"style":{"font_size":34,"weight":"bold"},"duration_s":2}))),
        (24.4, Ev::Draw(json!({"id":"score","scores":[{"name":"Luke","score":1},{"name":"Ryan","score":1}]}))),
        (24.6, Ev::Reply("Tied, one each.")),
        (25.9, Ev::Watch(None)),
        (25.9, Ev::Hud(HudState::Idle, "")),
        (25.9, Ev::Clear),
    ];

    let mut hud = HudRenderer::new();
    let mut model = HudModel { idle_hint: String::new(), ..Default::default() };
    let mut canvas = Canvas::default();
    let mut anim = Animator::new();
    let (hw, hh) = canvas_size(S, false);
    let hud_x = (W as f32 / 2.0 - hw as f32 / 2.0) as i32;
    anim.set_hud(HudFrame { cx: W as f32 / 2.0, top: 88.0 * S, scale: S });
    let mut hud_pm = Pixmap::new(hw, hh).unwrap();
    let (cw, ch) = cursor_canvas(S);
    let mut cur_pm = Pixmap::new(cw, ch).unwrap();
    let mut layers: HashMap<String, (Pixmap, i32, i32, f32)> = HashMap::new();
    let mut expiries: Vec<(f64, String)> = vec![];
    let mut say = String::new();
    let mut cap_cache: Option<(String, Pixmap)> = None;
    let mut cap_alpha = 0.0f32;
    let mut raw = std::io::BufWriter::new(std::fs::File::create(format!("{out}/frames.rgba")).unwrap());
    let stills = [1.6, 6.3, 8.2, 14.9, 22.4, 27.5];
    let mut next = 0;
    let frames = (END * FPS) as usize;
    for f in 0..frames {
        let t = f as f64 / FPS;
        while next < script.len() && script[next].0 <= t {
            let mut probe = |r: Rect| {
                // Ink adapts to what is behind it: white windows here.
                let _ = r;
                Some(0.95f32)
            };
            match &script[next].1 {
                Ev::Hud(s, chip) => {
                    model.state = *s;
                    model.chip = chip.to_string();
                }
                Ev::Watch(w) => model.watching = w.map(str::to_string),
                Ev::Say(s) => say = s.to_string(),
                Ev::Reply(s) => {
                    let e = canvas.set_reply(s, true);
                    anim.apply(CanvasOp::Upsert(Box::new(e)), t, &fonts, &mut probe);
                }
                Ev::Draw(v) => {
                    let mut v = v.clone();
                    let dur = v.get("duration_s").and_then(Value::as_f64);
                    if let Some(o) = v.as_object_mut() {
                        o.remove("duration_s");
                    }
                    let (e, _) = canvas.apply_draw(&v, &map, 0).unwrap();
                    if let Some(d) = dur {
                        expiries.push((t + d, e.id.clone()));
                    }
                    // The camera is dark: white ink there.
                    let dark_bg = t > 16.5;
                    let mut probe2 = |_r: Rect| Some(if dark_bg { 0.15f32 } else { 0.95 });
                    anim.apply(CanvasOp::Upsert(Box::new(e)), t, &fonts, &mut probe2);
                }
                Ev::Remove(id) => {
                    canvas.remove(id);
                    anim.apply(CanvasOp::Remove(id.to_string()), t, &fonts, &mut probe);
                }
                Ev::Clear => {
                    canvas.clear();
                    anim.apply(CanvasOp::Clear, t, &fonts, &mut probe);
                }
            }
            next += 1;
        }
        expiries.retain(|(at, id)| {
            if t >= *at {
                canvas.remove(id);
                anim.apply(CanvasOp::Remove(id.clone()), t, &fonts, &mut |_r| None);
                false
            } else {
                true
            }
        });

        let mut frame = bg.clone();
        // ---- windows ----
        let (va, vdy) = win_anim(t, 4.6, 8.9);
        if va > 0.0 {
            blit(&mut frame, &videos.pm, videos.x - M, videos.y - M + vdy, va);
            let q = "lo-fi beats";
            let typed = ((t - 4.65) / 0.35 * q.len() as f64).clamp(0.0, q.len() as f64) as usize;
            let player = ease((t - 6.35) / 0.3);
            let progress = ((t - 6.4) / 30.0).clamp(0.0, 1.0) as f32;
            videos_content(&mut frame, &fonts, &videos, va, vdy, &q[..typed], player, progress);
        }
        let (ba, bdy) = win_anim(t, 9.5, 16.1);
        if ba > 0.0 {
            blit(&mut frame, &board.pm, board.x - M, board.y - M + bdy, ba);
            whiteboard_content(&mut frame, &fonts, &board, ba, bdy);
        }
        let (ca, cdy) = win_anim(t, 16.6, 25.8);
        if ca > 0.0 {
            blit(&mut frame, &camera.pm, camera.x - M, camera.y - M + cdy, ca);
            let top = camera.y + cdy + 200.0;
            let bottom = camera.y + cdy + camera.h - 30.0;
            person(&mut frame, camera.x + 330.0, top, bottom, (150, 118, 96), ca);
            person(&mut frame, camera.x + 830.0, top, bottom, (98, 116, 140), ca);
            // Rounds: three pumps, then the throw.
            let hy = camera.y + cdy + 600.0;
            for (start, (l, r)) in [(20.3, (Hand::Rock, Hand::Scissors)), (23.0, (Hand::Paper, Hand::Scissors))] {
                let k = t - start;
                if (0.0..1.9).contains(&k) {
                    let pumping = k < 1.0;
                    let bob = if pumping { ((k * 3.0 * std::f64::consts::TAU).sin().abs() * 26.0) as f32 } else { 0.0 };
                    let a = ca * window(t, start, start + 1.6, 0.15);
                    let (hl, hr) = if pumping { (Hand::Rock, Hand::Rock) } else { (l, r) };
                    draw_hand(&mut frame, camera.x + 520.0, hy - bob, hl, a, false);
                    draw_hand(&mut frame, camera.x + 640.0, hy - bob, hr, a, true);
                }
            }
            if t > 16.8 && t < 25.7 {
                // Recording light.
                fill(&mut frame, &circle(camera.x + camera.w - 36.0, camera.y + cdy + 26.0, 7.0), &rgba(235, 64, 52, ca), Transform::identity());
            }
        }

        // ---- canvas (Glide's drawings) ----
        for o in anim.frames(t, &fonts) {
            if o.gone {
                layers.remove(&o.id);
                continue;
            }
            let e = layers.entry(o.id.clone()).or_insert_with(|| (Pixmap::new(1, 1).unwrap(), 0, 0, 0.0));
            if let Some(pm) = o.pm {
                e.0 = pm;
            }
            e.1 = o.x;
            e.2 = o.y;
            e.3 = o.alpha;
        }
        let mut ids: Vec<_> = layers.keys().cloned().collect();
        ids.sort();
        for id in &ids {
            let (pm, x, y, a) = &layers[id];
            blit(&mut frame, pm, *x as f32, *y as f32, *a);
        }

        // ---- HUD ----
        let hud_on = t >= 3.0 && t < 26.6;
        if hud_on {
            model.t = t as f32;
            model.level = if model.state == HudState::Listening && !say.is_empty() { 0.45 + 0.35 * ((t * 9.0).sin() as f32).abs() } else { 0.08 };
            hud.render(&mut hud_pm, &model, S);
            let fade = 1.0 - ease((t - 26.2) / 0.4);
            blit(&mut frame, &hud_pm, hud_x as f32, 0.0, fade);
        }

        // ---- agent cursor (scene 1) ----
        if (5.6..7.4).contains(&t) {
            let from = (1500.0, 760.0);
            let to = (videos.x + 40.0 + 176.0, videos.y + 52.0 + 104.0 + 99.0);
            let k = ease((t - 5.65) / 0.45);
            let (x, y) = (from.0 + (to.0 - from.0) * k, from.1 + (to.1 - from.1) * k);
            let a = window(t, 5.6, 7.1, 0.2);
            cur_pm.fill(Color::TRANSPARENT);
            render_cursor(&mut cur_pm, &fonts, if t < 6.35 { "Clicking the first video" } else { "Playing" }, 1.0, S);
            blit(&mut frame, &cur_pm, x - DOT_X * S, y - DOT_Y * S, a);
            // Click ripple.
            let rk = (t - 6.15) / 0.45;
            if (0.0..1.0).contains(&rk) {
                let mut p = rgba(255, 255, 255, (1.0 - rk as f32) * 0.9);
                p.anti_alias = true;
                let mut pb = PathBuilder::new();
                pb.push_circle(x, y, 10.0 + rk as f32 * 46.0);
                frame.stroke_path(&pb.finish().unwrap(), &p, &Stroke { width: 4.0, ..Default::default() }, Transform::identity(), None);
            }
        }

        // ---- what the user says ----
        let target = if say.is_empty() { 0.0 } else { 1.0 };
        cap_alpha += (target - cap_alpha) * 0.25;
        if !say.is_empty() && cap_cache.as_ref().map(|c| c.0 != say).unwrap_or(true) {
            cap_cache = caption(&fonts, &say).map(|p| (say.clone(), p));
        }
        if let Some((_, pm)) = &cap_cache {
            if cap_alpha > 0.01 {
                blit(&mut frame, pm, W as f32 / 2.0 - pm.width() as f32 / 2.0, 862.0 + (1.0 - cap_alpha) * 10.0, cap_alpha);
            }
        }

        // ---- intro / outro ----
        let intro = t < 3.0;
        let outro = t > 26.4;
        if intro || outro {
            let (cx, cy, size, ta) = if intro {
                let k = ease((t - 2.15) / 0.85);
                let size = 150.0 + (46.0 * S - 150.0) * k;
                let cy = 430.0 + (35.0 * S - 430.0) * k;
                let pop = ease_out(t / 0.7);
                (960.0, cy, size * (0.85 + 0.15 * pop), (window(t, 0.25, 1.95, 0.45)))
            } else {
                let k = ease((t - 26.4) / 0.6);
                (960.0, 430.0, 150.0 * (0.9 + 0.1 * k), k)
            };
            let veil = if intro { 1.0 - ease((t - 2.2) / 0.8) } else { ease((t - 26.4) / 0.6) };
            if veil > 0.0 {
                frame.fill_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, W as f32, H as f32).unwrap(), &rgba(247, 247, 248, veil * 0.86), Transform::identity(), None);
            }
            let ma = if intro { ease(t / 0.5) } else { ease((t - 26.5) / 0.5) };
            let rot = (t as f32) * 0.4;
            draw_mark(&mut frame, cx, cy, size, rot, 0.0, ma, Transform::identity());
            if ta > 0.0 {
                let title = "Glide";
                let tw = fonts.measure(title, Weight::SemiBold, 120.0, -0.02);
                fonts.draw(&mut frame, title, Weight::SemiBold, 120.0, -0.02, 960.0 - tw / 2.0, 640.0, &rgba(17, 17, 19, ta), Transform::identity());
                let line = if intro { "Talk to your computer. It does the rest." } else { "Talk to your computer. It does the rest." };
                let lw = fonts.measure(line, Weight::Regular, 40.0, 0.0);
                fonts.draw(&mut frame, line, Weight::Regular, 40.0, 0.0, 960.0 - lw / 2.0, 715.0, &rgba(58, 58, 63, ta), Transform::identity());
                if outro {
                    let foot = "by Yune  \u{00B7}  Native Windows app  \u{00B7}  No GPU needed";
                    let fw = fonts.measure(foot, Weight::Medium, 26.0, 0.0);
                    fonts.draw(&mut frame, foot, Weight::Medium, 26.0, 0.0, 960.0 - fw / 2.0, 800.0, &rgba(120, 120, 128, ta), Transform::identity());
                }
            }
        }

        raw.write_all(frame.data()).unwrap();
        if stills.iter().any(|s| (s * FPS).round() as usize == f) {
            frame.save_png(format!("{out}/still-{:04.1}.png", t)).unwrap();
        }
    }
    raw.flush().unwrap();
    println!("{frames} frames written");
}
