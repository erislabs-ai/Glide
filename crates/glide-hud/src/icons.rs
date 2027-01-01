//! A handful of Lucide-style stroke icons (24-unit grid, stroke 1.5), drawn as
//! paths so there is one icon language and zero emoji.

use tiny_skia::{LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

/// Draw `icon` in a `size`-pixel box at (x, y) (logical px; `base` applies DPI).
pub fn draw(pm: &mut Pixmap, icon: Icon, x: f32, y: f32, size: f32, paint: &Paint, base: Transform) {
    let s = size / 24.0;
    let t = base.pre_translate(x, y).pre_scale(s, s);
    // Lucide uses stroke 2 at 24px; 1.75 reads closer to 1.5 at small sizes.
    let st = Stroke { width: 1.75, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
    let mut pb = PathBuilder::new();
    match icon {
        Icon::Mic | Icon::MicOff => {
            // capsule
            pb.move_to(9.0, 5.0);
            pb.cubic_to(9.0, 3.3, 10.3, 2.0, 12.0, 2.0);
            pb.cubic_to(13.7, 2.0, 15.0, 3.3, 15.0, 5.0);
            pb.line_to(15.0, 12.0);
            pb.cubic_to(15.0, 13.7, 13.7, 15.0, 12.0, 15.0);
            pb.cubic_to(10.3, 15.0, 9.0, 13.7, 9.0, 12.0);
            pb.close();
            // cradle
            pb.move_to(19.0, 10.0);
            pb.line_to(19.0, 12.0);
            pb.cubic_to(19.0, 15.9, 15.9, 19.0, 12.0, 19.0);
            pb.cubic_to(8.1, 19.0, 5.0, 15.9, 5.0, 12.0);
            pb.line_to(5.0, 10.0);
            pb.move_to(12.0, 19.0);
            pb.line_to(12.0, 22.0);
            if icon == Icon::MicOff {
                pb.move_to(2.0, 2.0);
                pb.line_to(22.0, 22.0);
            }
        }
        Icon::Eye => {
            pb.move_to(2.0, 12.0);
            pb.cubic_to(4.5, 7.0, 8.0, 5.0, 12.0, 5.0);
            pb.cubic_to(16.0, 5.0, 19.5, 7.0, 22.0, 12.0);
            pb.cubic_to(19.5, 17.0, 16.0, 19.0, 12.0, 19.0);
            pb.cubic_to(8.0, 19.0, 4.5, 17.0, 2.0, 12.0);
            pb.close();
            pb.push_circle(12.0, 12.0, 3.0);
        }
        Icon::X => {
            pb.move_to(18.0, 6.0);
            pb.line_to(6.0, 18.0);
            pb.move_to(6.0, 6.0);
            pb.line_to(18.0, 18.0);
        }
        Icon::Check => {
            pb.move_to(20.0, 6.0);
            pb.line_to(9.0, 17.0);
            pb.line_to(4.0, 12.0);
        }
        Icon::ChevronUp => {
            pb.move_to(18.0, 15.0);
            pb.line_to(12.0, 9.0);
            pb.line_to(6.0, 15.0);
        }
        Icon::ChevronDown => {
            pb.move_to(6.0, 9.0);
            pb.line_to(12.0, 15.0);
            pb.line_to(18.0, 9.0);
        }
    }
    if let Some(p) = pb.finish() {
        pm.stroke_path(&p, paint, &st, t, None);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Mic,
    MicOff,
    Eye,
    X,
    Check,
    ChevronUp,
    ChevronDown,
}
