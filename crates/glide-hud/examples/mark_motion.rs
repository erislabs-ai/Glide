//! Renders the HUD mark through idle, listening, thinking and acting as raw
//! RGBA frames (for checking motion):
//! `cargo run --release -p glide-hud --example mark_motion -- out.rgba`
use glide_hud::hud::{canvas_size, HudRenderer};
use glide_hud::{HudModel, HudState};
use std::io::Write;
use tiny_skia::{Color, Pixmap, PixmapPaint, Transform};

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "mark.rgba".into());
    let scale = 3.0;
    let (w, h) = canvas_size(scale, false);
    let mut hud = HudRenderer::new();
    let mut pm = Pixmap::new(w, h).unwrap();
    let mut f = std::io::BufWriter::new(std::fs::File::create(&out).unwrap());
    let mut model = HudModel::default();
    for i in 0..(30 * 10) {
        let t = i as f32 / 30.0;
        model.t = t;
        model.state = match t {
            x if x < 1.5 => HudState::Idle,
            x if x < 3.0 => HudState::Listening,
            x if x < 5.5 => HudState::Thinking,
            x if x < 7.3 => HudState::Acting,
            _ => HudState::Idle,
        };
        model.chip = if model.state == HudState::Acting { "Opening Notepad".into() } else { String::new() };
        model.level = if model.state == HudState::Listening { 0.4 + 0.4 * (t * 8.0).sin().abs() } else { 0.0 };
        hud.render(&mut pm, &model, scale);
        let mut frame = Pixmap::new(w, h).unwrap();
        frame.fill(Color::from_rgba8(160, 196, 222, 255));
        frame.draw_pixmap(0, 0, pm.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        f.write_all(frame.data()).unwrap();
    }
    eprintln!("{w}x{h}");
}
