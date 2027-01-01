//! The agent cursor: a small dark dot with a white ring and a caption pill,
//! shown where Glide is about to act ("Clicking Send"). Lives in its own
//! click-through window so it can sit anywhere on the desktop.

use crate::shapes::{circle, pill, shadow, solid};
use crate::text::{Fonts, Weight};
use crate::theme::*;
use tiny_skia::{Color, FillRule, Pixmap, Transform};

/// Pixel offset of the dot centre inside the cursor canvas.
pub const DOT_X: f32 = 14.0;
pub const DOT_Y: f32 = 14.0;

pub fn cursor_canvas(scale: f32) -> (u32, u32) {
    ((320.0 * scale).ceil() as u32, (64.0 * scale).ceil() as u32)
}

/// Render the dot at (DOT_X, DOT_Y) and the label pill to its right.
pub fn render_cursor(pm: &mut Pixmap, fonts: &Fonts, label: &str, alpha: f32, scale: f32) {
    pm.fill(Color::TRANSPARENT);
    let base = Transform::from_scale(scale, scale);
    let a = alpha.clamp(0.0, 1.0);
    let dot = circle(DOT_X, DOT_Y, 6.5);
    shadow(pm, &dot, 1.5, 5.0, (70.0 * a) as u8, base);
    pm.fill_path(&circle(DOT_X, DOT_Y, 7.5), &solid((255, 255, 255), (255.0 * a) as u8), FillRule::Winding, base, None);
    pm.fill_path(&dot, &solid(INK, (255.0 * a) as u8), FillRule::Winding, base, None);
    if label.is_empty() {
        return;
    }
    let max_w = pm.width() as f32 / scale - DOT_X - 30.0;
    let line = fonts.wrap(label, Weight::Regular, 14.0, max_w - 28.0, 1, false).pop().unwrap_or_default();
    let tw = fonts.measure(&line, Weight::Regular, 14.0, 0.0);
    let (h, pad) = (34.0, 14.0);
    let x = DOT_X + 14.0;
    let y = DOT_Y + 6.0;
    let p = pill(x, y, tw + pad * 2.0, h);
    shadow(pm, &p, 4.0, 12.0, (60.0 * a) as u8, base);
    pm.fill_path(&p, &solid(INK, (247.0 * a) as u8), FillRule::Winding, base, None);
    let cap = fonts.cap_height(Weight::Regular, 14.0);
    fonts.draw(pm, &line, Weight::Regular, 14.0, 0.0, x + pad, y + (h + cap) / 2.0, &solid(ON_INK, (255.0 * a) as u8), base);
}
