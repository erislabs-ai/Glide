use tiny_skia::{Color, Pixmap, Transform};
fn main() {
    let rots: Vec<f32> = (0..10).map(|i| i as f32 * 0.12).collect();
    let mut out = Pixmap::new(90 * rots.len() as u32, 90).unwrap();
    out.fill(Color::from_rgba8(170, 200, 222, 255));
    for (i, r) in rots.iter().enumerate() {
        glide_hud::hud::draw_mark(&mut out, 45.0 + 90.0 * i as f32, 45.0, 60.0, *r, 0.0, 1.0, Transform::identity());
    }
    out.save_png(std::env::args().nth(1).unwrap()).unwrap();
}
