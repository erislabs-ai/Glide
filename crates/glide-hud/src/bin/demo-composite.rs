//! Composites Glide's real HUD, agent cursor, pen and on-screen replies over
//! a screen recording, following a timeline of events (see the demo driver).
//! Reads raw 1920x1080 RGBA frames on stdin, writes them on stdout, with an
//! intro card before and an outro card after.
//!
//! `ffmpeg -i raw.mp4 -f rawvideo -pix_fmt rgba - | demo-composite events.json | ffmpeg -f rawvideo -pix_fmt rgba -s 1920x1080 -r 30 -i - out.mp4`

use glide_core::canvas::{Canvas, CanvasOp};
use glide_core::geometry::{CoordMap, Rect};
use glide_hud::anim::{Animator, HudFrame};
use glide_hud::cursor::{cursor_canvas, render_cursor, DOT_X, DOT_Y};
use glide_hud::hud::{canvas_size, draw_mark, reply_top, HudRenderer};
use glide_hud::icons::{self, Icon};
use glide_hud::shapes::{circle, pill, shadow, solid};
use glide_hud::text::{Fonts, Weight};
use glide_hud::{HudModel, HudState};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{Read, Write};
use tiny_skia::{Color, FillRule, Paint, Pixmap, PixmapPaint, Transform};

const W: u32 = 1920;
const H: u32 = 1080;
const S: f32 = 1.25;
const FPS: f64 = 30.0;
const INTRO: f64 = 2.6;
const OUTRO: f64 = 3.2;

fn ease(t: f64) -> f32 {
    let t = t.clamp(0.0, 1.0);
    (if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }) as f32
}
fn rgba(r: u8, g: u8, b: u8, a: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(Color::from_rgba8(r, g, b, (a.clamp(0.0, 1.0) * 255.0) as u8));
    p.anti_alias = true;
    p
}
fn blit(frame: &mut Pixmap, pm: &Pixmap, x: f32, y: f32, a: f32) {
    if a > 0.003 {
        frame.draw_pixmap(x.round() as i32, y.round() as i32, pm.as_ref(), &PixmapPaint { opacity: a.min(1.0), ..Default::default() }, Transform::identity(), None);
    }
}
fn luma(frame: &Pixmap, r: Rect) -> Option<f32> {
    let (mut sum, mut n) = (0.0f64, 0u32);
    let d = frame.data();
    for y in (r.y.max(0)..(r.y + r.h).min(H as i32)).step_by(3) {
        for x in (r.x.max(0)..(r.x + r.w).min(W as i32)).step_by(3) {
            let i = (y as usize * W as usize + x as usize) * 4;
            sum += 0.2126 * d[i] as f64 + 0.7152 * d[i + 1] as f64 + 0.0722 * d[i + 2] as f64;
            n += 1;
        }
    }
    (n > 0).then(|| (sum / n as f64 / 255.0) as f32)
}
fn caption(fonts: &Fonts, text: &str) -> Pixmap {
    let px = 34.0;
    let tw = fonts.measure(text, Weight::Medium, px, -0.01);
    let m = 30.0;
    let (pw, ph) = (tw + 96.0, 72.0);
    let mut layer = Pixmap::new((pw + 2.0 * m) as u32, (ph + 2.0 * m) as u32).unwrap();
    let p = pill(m, m, pw, ph);
    shadow(&mut layer, &p, 8.0, 24.0, 80, Transform::identity());
    layer.fill_path(&p, &rgba(17, 17, 19, 0.9), FillRule::Winding, Transform::identity(), None);
    layer.fill_path(&circle(m + 36.0, m + ph / 2.0, 19.0), &rgba(250, 250, 250, 1.0), FillRule::Winding, Transform::identity(), None);
    icons::draw(&mut layer, Icon::Mic, m + 26.5, m + ph / 2.0 - 9.5, 19.0, &solid((17, 17, 19), 255), Transform::identity());
    fonts.draw(&mut layer, text, Weight::Medium, px, -0.01, m + 68.0, m + ph / 2.0 + 12.0, &rgba(250, 250, 250, 1.0), Transform::identity());
    layer
}
fn read_frame(input: &mut impl Read, buf: &mut [u8]) -> bool {
    input.read_exact(buf).is_ok()
}

/// Title card over a softly veiled backdrop. `k` 0..1 fades it in.
fn card(frame: &mut Pixmap, fonts: &Fonts, k: f32, mark_t: f32, foot: bool) {
    frame.fill_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, W as f32, H as f32).unwrap(), &rgba(247, 247, 248, 0.9 * k), Transform::identity(), None);
    draw_mark(frame, 960.0, 420.0, 170.0 * (0.92 + 0.08 * k), mark_t, 0.0, k, Transform::identity());
    let title = "Glide";
    let tw = fonts.measure(title, Weight::SemiBold, 120.0, -0.02);
    fonts.draw(frame, title, Weight::SemiBold, 120.0, -0.02, 960.0 - tw / 2.0, 650.0, &rgba(17, 17, 19, k), Transform::identity());
    let line = "Talk to your computer. It does the rest.";
    let lw = fonts.measure(line, Weight::Regular, 40.0, 0.0);
    fonts.draw(frame, line, Weight::Regular, 40.0, 0.0, 960.0 - lw / 2.0, 725.0, &rgba(58, 58, 63, k), Transform::identity());
    if foot {
        let f = "by Yune  \u{00B7}  for Windows";
        let fw = fonts.measure(f, Weight::Medium, 26.0, 0.0);
        fonts.draw(frame, f, Weight::Medium, 26.0, 0.0, 960.0 - fw / 2.0, 805.0, &rgba(120, 120, 128, k), Transform::identity());
    }
}

fn main() {
    let path = std::env::args().nth(1).expect("events.json");
    let events: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let fonts = Fonts::new();
    let mut hud = HudRenderer::new();
    let mut model = HudModel { idle_hint: String::new(), ..Default::default() };
    let mut canvas = Canvas::default();
    let mut anim = Animator::new();
    let map = CoordMap::new(Rect::new(0, 0, W as i32, H as i32), W, H);
    let (hw, hh) = canvas_size(S, false);
    let hud_x = (W as f32 / 2.0 - hw as f32 / 2.0) as i32;
    let mut hud_pm = Pixmap::new(hw, hh).unwrap();
    let (cw, ch) = cursor_canvas(S);
    let mut cur_pm = Pixmap::new(cw, ch).unwrap();
    let mut cur: Option<(f32, f32, String)> = None;
    let mut cur_alpha = 0.0f32;
    let mut layers: HashMap<String, (Pixmap, i32, i32, f32)> = HashMap::new();
    let mut say = String::new();
    let mut cap: Option<(String, Pixmap)> = None;
    let mut cap_a = 0.0f32;
    let mut next = 0;
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    let mut buf = vec![0u8; (W * H * 4) as usize];
    // First frame: the backdrop for the intro.
    if !read_frame(&mut input, &mut buf) {
        return;
    }
    let first = Pixmap::from_vec(buf.clone(), tiny_skia::IntSize::from_wh(W, H).unwrap()).unwrap();
    for i in 0..(INTRO * FPS) as usize {
        let t = i as f64 / FPS;
        let mut f = first.clone();
        let k = ease(t / 0.6).min(1.0 - ease((t - (INTRO - 0.6)) / 0.6));
        card(&mut f, &fonts, k, 0.0, false);
        out.write_all(f.data()).unwrap();
    }
    let mut frame_i = 0usize;
    let mut last = first.clone();
    let mut have = true;
    while have {
        let t = frame_i as f64 / FPS;
        let mut frame = Pixmap::from_vec(buf.clone(), tiny_skia::IntSize::from_wh(W, H).unwrap()).unwrap();
        while next < events.len() && events[next]["t"].as_f64().unwrap_or(0.0) <= t {
            let e = &events[next];
            let mut probe = |r: Rect| luma(&frame, r);
            match e["type"].as_str().unwrap_or("") {
                "hud" => {
                    model.state = match e["state"].as_str().unwrap_or("") {
                        "listening" => HudState::Listening,
                        "acting" => HudState::Acting,
                        "thinking" => HudState::Thinking,
                        _ => HudState::Idle,
                    };
                    model.chip.clear();
                }
                "say" => say = e["text"].as_str().unwrap_or("").to_string(),
                "reply" => {
                    let el = canvas.set_reply(e["text"].as_str().unwrap_or(""), true);
                    anim.apply(CanvasOp::Upsert(Box::new(el)), t, &fonts, &mut probe);
                }
                "draw" => {
                    if let Ok((el, _)) = canvas.apply_draw(&e["el"], &map, 0) {
                        anim.apply(CanvasOp::Upsert(Box::new(el)), t, &fonts, &mut probe);
                    }
                }
                "clear" => {
                    canvas.clear();
                    anim.apply(CanvasOp::Clear, t, &fonts, &mut probe);
                }
                "cursor" => cur = Some((e["x"].as_f64().unwrap_or(0.0) as f32, e["y"].as_f64().unwrap_or(0.0) as f32, e["label"].as_str().unwrap_or("").to_string())),
                "cursor_hide" => cur = cur.take().map(|c| (c.0, c.1, String::new())),
                _ => {}
            }
            next += 1;
        }
        // Glide's drawings.
        let caption_on = false;
        anim.set_hud_at(HudFrame { cx: W as f32 / 2.0, top: reply_top(caption_on) * S, scale: S }, t);
        for o in anim.frames(t, &fonts) {
            if o.gone {
                layers.remove(&o.id);
                continue;
            }
            let en = layers.entry(o.id.clone()).or_insert_with(|| (Pixmap::new(1, 1).unwrap(), 0, 0, 0.0));
            if let Some(pm) = o.pm {
                en.0 = pm;
            }
            en.1 = o.x;
            en.2 = o.y;
            en.3 = o.alpha;
        }
        let mut ids: Vec<_> = layers.keys().cloned().collect();
        ids.sort();
        for id in &ids {
            let (pm, x, y, a) = &layers[id];
            blit(&mut frame, pm, *x as f32, *y as f32, *a);
        }
        // HUD.
        model.t = t as f32;
        model.level = if model.state == HudState::Listening && !say.is_empty() { 0.45 + 0.4 * ((t * 9.0).sin() as f32).abs() } else { 0.05 };
        hud.render(&mut hud_pm, &model, S);
        blit(&mut frame, &hud_pm, hud_x as f32, 0.0, 1.0);
        // Agent cursor (dot + label) beside the real pointer.
        let visible = cur.as_ref().map(|c| !c.2.is_empty()).unwrap_or(false);
        cur_alpha += ((if visible { 1.0 } else { 0.0 }) - cur_alpha) * 0.3;
        if let Some((x, y, label)) = &cur {
            if cur_alpha > 0.02 {
                cur_pm.fill(Color::TRANSPARENT);
                render_cursor(&mut cur_pm, &fonts, if label.is_empty() { " " } else { label }, 1.0, S);
                blit(&mut frame, &cur_pm, x - DOT_X * S + 18.0, y - DOT_Y * S + 18.0, cur_alpha);
            }
        }
        // What the user says.
        cap_a += ((if say.is_empty() { 0.0 } else { 1.0 }) - cap_a) * 0.25;
        if !say.is_empty() && cap.as_ref().map(|c| c.0 != say).unwrap_or(true) {
            cap = Some((say.clone(), caption(&fonts, &say)));
        }
        if let Some((_, pm)) = &cap {
            if cap_a > 0.01 {
                blit(&mut frame, pm, W as f32 / 2.0 - pm.width() as f32 / 2.0, 900.0 + (1.0 - cap_a) * 10.0, cap_a);
            }
        }
        out.write_all(frame.data()).unwrap();
        last = frame;
        frame_i += 1;
        have = read_frame(&mut input, &mut buf);
    }
    for i in 0..(OUTRO * FPS) as usize {
        let t = i as f64 / FPS;
        let mut f = last.clone();
        card(&mut f, &fonts, ease(t / 0.7), 0.0, true);
        out.write_all(f.data()).unwrap();
    }
    out.flush().unwrap();
    eprintln!("{frame_i} recorded frames composited");
}
