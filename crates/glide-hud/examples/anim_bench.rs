//! Per-frame cost of the write-on renderer for each element kind:
//! `cargo run --release -p glide-hud --example anim_bench`
use glide_core::canvas::Canvas;
use glide_core::geometry::{CoordMap, Rect};
use glide_hud::canvas::{render_element_ex, Pen, Reveal};
use serde_json::json;
use std::time::Instant;

fn main() {
    let fonts = glide_hud::text::Fonts::new();
    let map = CoordMap::new(Rect::new(0, 0, 1920, 1080), 1280, 720);
    let mut c = Canvas::default();
    let cases = vec![
        ("reply pill (15px @1.5x)", {
            let mut e = c.set_reply("Yes, I can hear you", true);
            e.style.font_size *= 1.5;
            e.x = 900.0;
            e.y = 130.0;
            e
        }),
        ("label 34px", c.apply_draw(&json!({"kind":"label","text":"Luke 0","x":420,"y":330,"style":{"font_size":34}}), &map, 0).unwrap().0),
        ("text 26px", c.apply_draw(&json!({"kind":"text","text":"Scissors","x":560,"y":580,"style":{"font_size":26,"color":"navy"}}), &map, 0).unwrap().0),
        ("arrow", c.apply_draw(&json!({"kind":"arrow","x":560,"y":560,"to_x":700,"to_y":470}), &map, 0).unwrap().0),
        ("circle 180x90", c.apply_draw(&json!({"kind":"circle","x":330,"y":300,"w":180,"h":90}), &map, 0).unwrap().0),
    ];
    for (name, e) in cases {
        let rv = Reveal { chars: Some(4.5), progress: 0.5, pen: Some(Pen { scale: 1.0, rest: 0.0 }), backdrop: Some(0.9), left: None, fade: None, pill_alpha: None };
        let n = 200;
        let t = Instant::now();
        let mut px = 0;
        for _ in 0..n {
            let r = render_element_ex(&e, &fonts, &rv).unwrap();
            px = r.pm.width() * r.pm.height();
        }
        let full = Instant::now();
        for _ in 0..n {
            let _ = render_element_ex(&e, &fonts, &Reveal::default()).unwrap();
        }
        println!(
            "{name:26} mid-write {:.2} ms  static {:.2} ms  ({px} px)",
            t.elapsed().as_secs_f64() * 1000.0 / n as f64 - full.elapsed().as_secs_f64() * 1000.0 / n as f64 * 0.0 - 0.0,
            full.elapsed().as_secs_f64() * 1000.0 / n as f64
        );
    }
}
