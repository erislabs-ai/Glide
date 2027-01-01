//! Renders the on-screen reply and canvas animations to a video, using the
//! same renderer and animator as the Windows overlay:
//! `cargo run -p glide-hud --features preview --bin anim-preview -- out/`
//! writes out/frames.rgba (raw 1920x1080 RGBA at 30 fps) for ffmpeg, plus
//! a few PNG stills.

use glide_core::canvas::{Canvas, CanvasOp};
use glide_core::geometry::{CoordMap, Rect};
use glide_hud::anim::{Animator, HudFrame};
use glide_hud::hud::{canvas_size, HudRenderer};
use glide_hud::{HudModel, HudState, Role};
use serde_json::json;
use std::io::Write;
use tiny_skia::{Color, GradientStop, LinearGradient, Paint, Pixmap, PixmapPaint, Point, SpreadMode, Transform};

const W: u32 = 1920;
const H: u32 = 1080;
const SCALE: f32 = 1.5;
const FPS: f64 = 30.0;

fn wallpaper() -> Pixmap {
    let mut pm = Pixmap::new(W, H).unwrap();
    let mut p = Paint::default();
    p.shader = LinearGradient::new(
        Point::from_xy(0.0, 0.0),
        Point::from_xy(W as f32 * 0.3, H as f32),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(92, 160, 205, 255)),
            GradientStop::new(0.45, Color::from_rgba8(176, 206, 222, 255)),
            GradientStop::new(1.0, Color::from_rgba8(222, 210, 186, 255)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    pm.fill_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, W as f32, H as f32).unwrap(), &p, Transform::identity(), None);
    pm
}

/// A white drawing-app window (where the labels go, so the ink turns dark).
fn app_window(bg: &mut Pixmap, a: f32) {
    let mut p = Paint::default();
    p.anti_alias = true;
    let path = glide_hud::shapes::squircle(180.0, 300.0, 1560.0, 720.0, 18.0);
    glide_hud::shapes::shadow(bg, &path, 10.0, 30.0, (60.0 * a) as u8, Transform::identity());
    p.set_color(Color::from_rgba8(252, 252, 253, (255.0 * a) as u8));
    bg.fill_path(&path, &p, tiny_skia::FillRule::Winding, Transform::identity(), None);
    p.set_color(Color::from_rgba8(236, 236, 240, (255.0 * a) as u8));
    bg.fill_rect(tiny_skia::Rect::from_xywh(186.0, 306.0, 1548.0, 44.0).unwrap(), &p, Transform::identity(), None);
}

fn luma_of(bg: &Pixmap, r: Rect) -> Option<f32> {
    let (mut sum, mut n) = (0.0f64, 0u32);
    let data = bg.data();
    for y in (r.y.max(0)..(r.y + r.h).min(H as i32)).step_by(3) {
        for x in (r.x.max(0)..(r.x + r.w).min(W as i32)).step_by(3) {
            let i = (y as usize * W as usize + x as usize) * 4;
            sum += 0.2126 * data[i] as f64 + 0.7152 * data[i + 1] as f64 + 0.0722 * data[i + 2] as f64;
            n += 1;
        }
    }
    (n > 0).then(|| (sum / n as f64 / 255.0) as f32)
}

enum Ev {
    Listen(&'static str),
    Hear(&'static str),
    Work(&'static str),
    Reply(&'static str, bool),
    Draw(serde_json::Value),
    App,
    Clear,
}

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "anim-out".into());
    std::fs::create_dir_all(&out).unwrap();
    let map = CoordMap::new(Rect::new(0, 0, W as i32, H as i32), 1280, 720);
    let script: Vec<(f64, Ev)> = vec![
        (0.0, Ev::Listen("")),
        (0.25, Ev::Hear("hey")),
        (0.55, Ev::Hear("hey can you")),
        (0.85, Ev::Hear("hey can you hear me")),
        (1.35, Ev::Work("")),
        (1.65, Ev::Reply("Yes, I can", true)),
        (1.80, Ev::Reply("Yes, I can hear you", false)),
        (3.70, Ev::Listen("")),
        (3.85, Ev::Hear("make it")),
        (4.15, Ev::Hear("make it red")),
        (4.55, Ev::Work("")),
        (4.80, Ev::Draw(json!({"id":"reply","style":{"color":"red"}}))),
        (6.60, Ev::Listen("")),
        (6.75, Ev::Hear("open a whiteboard")),
        (7.10, Ev::Hear("open a whiteboard and keep score")),
        (7.55, Ev::Work("Opening Whiteboard")),
        (7.75, Ev::Reply("Opening the whiteboard.", true)),
        (8.30, Ev::App),
        (8.70, Ev::Work("Rock-paper-scissors score")),
        (8.90, Ev::Draw(json!({"id":"luke","kind":"label","text":"Luke 0","x":420,"y":330,"style":{"font_size":34,"weight":"semibold"}}))),
        (9.40, Ev::Draw(json!({"id":"ryan","kind":"label","text":"Ryan 0","x":860,"y":330,"style":{"font_size":34,"weight":"semibold"}}))),
        (11.00, Ev::Work("Next round")),
        (11.20, Ev::Draw(json!({"id":"luke","text":"Luke 1"}))),
        (11.60, Ev::Draw(json!({"id":"arrow","kind":"arrow","x":560,"y":560,"to_x":700,"to_y":470,"style":{"color":"navy","stroke_width":3}}))),
        (12.20, Ev::Draw(json!({"id":"why","kind":"text","text":"Scissors","x":560,"y":580,"style":{"font_size":26,"color":"navy","weight":"medium"}}))),
        (12.40, Ev::Reply("Luke wins this round.", true)),
        (13.20, Ev::Draw(json!({"id":"ring","kind":"circle","x":330,"y":300,"w":180,"h":90,"style":{"color":"red","stroke_width":3}}))),
        (15.60, Ev::Clear),
    ];
    let end = 16.4;

    let mut bg = wallpaper();
    let mut app_t: Option<f64> = None;
    let mut hud = HudRenderer::new();
    let fonts = glide_hud::text::Fonts::new();
    let mut model = HudModel { idle_hint: String::new(), ..Default::default() };
    let mut canvas = Canvas::default();
    let mut anim = Animator::new();
    let (hw, hh) = canvas_size(SCALE, false);
    let hud_x = (W as f32 / 2.0 - hw as f32 / 2.0) as i32;
    let hud_y = 0;
    anim.set_hud(HudFrame { cx: W as f32 / 2.0, top: hud_y as f32 + 88.0 * SCALE, scale: SCALE });
    let mut hud_pm = Pixmap::new(hw, hh).unwrap();
    let mut layers: std::collections::HashMap<String, (Pixmap, i32, i32, f32)> = Default::default();
    let mut raw = std::io::BufWriter::new(std::fs::File::create(format!("{out}/frames.rgba")).unwrap());
    let mut next = 0;
    let frames = (end * FPS) as usize;
    let stills = [2.6, 5.9, 10.0, 12.0, 14.5];
    let mut frame_ms = vec![];
    for f in 0..frames {
        let t = f as f64 / FPS;
        while next < script.len() && script[next].0 <= t {
            let mut probe = |r: Rect| luma_of(&bg, r);
            match &script[next].1 {
                Ev::Listen(s) => {
                    model.state = HudState::Listening;
                    model.chip.clear();
                    model.caption = s.to_string();
                    model.caption_role = Role::User;
                }
                Ev::Hear(s) => model.caption = s.to_string(),
                Ev::Work(s) => {
                    model.state = if s.is_empty() { HudState::Thinking } else { HudState::Acting };
                    model.chip = s.to_string();
                }
                Ev::Reply(s, fresh) => {
                    model.caption.clear();
                    let e = canvas.set_reply(s, *fresh);
                    anim.apply(CanvasOp::Upsert(Box::new(e)), t, &fonts, &mut probe);
                }
                Ev::Draw(v) => {
                    if v.get("id").and_then(|i| i.as_str()) == Some("reply") {
                        model.caption.clear(); // as the app does when Claude edits the reply
                    }
                    let (e, _) = canvas.apply_draw(v, &map, 0).unwrap();
                    anim.apply(CanvasOp::Upsert(Box::new(e)), t, &fonts, &mut probe);
                }
                Ev::App => app_t = Some(t),
                Ev::Clear => {
                    canvas.clear();
                    model.state = HudState::Idle;
                    model.chip.clear();
                    anim.apply(CanvasOp::Clear, t, &fonts, &mut probe);
                }
            }
            next += 1;
        }
        // Backdrop (the app window fades in when "opened").
        let mut frame = wallpaper();
        if let Some(at) = app_t {
            let a = ((t - at) / 0.25).clamp(0.0, 1.0) as f32;
            app_window(&mut frame, a);
            if a >= 1.0 && f % 15 == 0 {
                bg = frame.clone();
            }
        }
        // The reply sits under the transcript caption while one is shown.
        let caption_on = !model.caption.is_empty();
        anim.set_hud_at(HudFrame { cx: W as f32 / 2.0, top: hud_y as f32 + glide_hud::hud::reply_top(caption_on) * SCALE, scale: SCALE }, t);
        let t0 = std::time::Instant::now();
        let outs = anim.frames(t, &fonts);
        if std::env::var("GLIDE_TRACE").is_ok() {
            eprintln!("{t:.2} {:.2}ms {}", t0.elapsed().as_secs_f64() * 1000.0, outs.iter().map(|o| format!("{}{}", o.id, if o.pm.is_some() { "*" } else { "" })).collect::<Vec<_>>().join(" "));
        }
        for o in outs {
            if o.gone {
                layers.remove(&o.id);
                continue;
            }
            let entry = layers.entry(o.id.clone()).or_insert_with(|| (Pixmap::new(1, 1).unwrap(), 0, 0, 0.0));
            if let Some(pm) = o.pm {
                entry.0 = pm;
            }
            entry.1 = o.x;
            entry.2 = o.y;
            entry.3 = o.alpha;
        }
        let ms_canvas = t0.elapsed().as_secs_f64() * 1000.0;
        model.t = t as f32;
        model.level = if model.state == HudState::Listening { 0.35 + 0.3 * ((t * 7.0).sin() as f32).abs() } else { 0.0 };
        let t1 = std::time::Instant::now();
        hud.render(&mut hud_pm, &model, SCALE);
        let ms_hud = t1.elapsed().as_secs_f64() * 1000.0;
        frame_ms.push((ms_canvas, ms_hud));
        frame.draw_pixmap(hud_x, hud_y, hud_pm.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        let mut ids: Vec<_> = layers.keys().cloned().collect();
        ids.sort();
        for id in ids {
            let (pm, x, y, a) = &layers[&id];
            frame.draw_pixmap(*x, *y, pm.as_ref(), &PixmapPaint { opacity: *a, ..Default::default() }, Transform::identity(), None);
        }
        raw.write_all(frame.data()).unwrap();
        if stills.iter().any(|s| (s * FPS).round() as usize == f) {
            frame.save_png(format!("{out}/still-{:04.1}.png", t)).unwrap();
        }
    }
    raw.flush().unwrap();
    let n = frame_ms.len() as f64;
    let mut c: Vec<f64> = frame_ms.iter().map(|x| x.0).collect();
    c.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mut h: Vec<f64> = frame_ms.iter().map(|x| x.1).collect();
    h.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pct = |v: &Vec<f64>, p: f64| v[((v.len() as f64 - 1.0) * p) as usize];
    println!(
        "{frames} frames; canvas animator per frame p50 {:.2} ms p95 {:.2} ms max {:.2} ms; HUD p50 {:.2} ms p95 {:.2} ms (this machine, {n} samples)",
        pct(&c, 0.5),
        pct(&c, 0.95),
        c[c.len() - 1],
        pct(&h, 0.5),
        pct(&h, 0.95)
    );
}
