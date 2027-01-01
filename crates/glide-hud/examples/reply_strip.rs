//! Frames of the reply's life (write, dot, hold, erase) as raw RGBA.
use glide_core::canvas::{Canvas, CanvasOp};
use glide_hud::anim::{Animator, HudFrame};
use std::io::Write;
use tiny_skia::{Color, Pixmap, PixmapPaint, Transform};
fn main() {
    let fonts = glide_hud::text::Fonts::new();
    let mut c = Canvas::default();
    let mut a = Animator::new();
    a.set_hud(HudFrame { cx: 300.0, top: 30.0, scale: 2.0 });
    let r = c.set_reply("Playing again.", true);
    a.apply(CanvasOp::Upsert(Box::new(r)), 0.0, &fonts, &mut |_r| None);
    let mut layers: std::collections::HashMap<String, (Pixmap, i32, i32, f32)> = Default::default();
    let mut f = std::io::BufWriter::new(std::fs::File::create(std::env::args().nth(1).unwrap()).unwrap());
    for i in 0..(30 * 5) {
        let t = i as f64 / 30.0;
        for o in a.frames(t, &fonts) {
            if o.gone { layers.remove(&o.id); continue; }
            let e = layers.entry(o.id.clone()).or_insert_with(|| (Pixmap::new(1, 1).unwrap(), 0, 0, 0.0));
            if let Some(pm) = o.pm { e.0 = pm; }
            e.1 = o.x; e.2 = o.y; e.3 = o.alpha;
        }
        let mut fr = Pixmap::new(600, 160).unwrap();
        fr.fill(Color::from_rgba8(170, 200, 222, 255));
        for (pm, x, y, al) in layers.values() {
            fr.draw_pixmap(*x, *y, pm.as_ref(), &PixmapPaint { opacity: *al, ..Default::default() }, Transform::identity(), None);
        }
        f.write_all(fr.data()).unwrap();
    }
}
