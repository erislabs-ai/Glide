//! Geometry helpers: squircles (continuous superellipse corners), pills,
//! circles, and cheap soft shadows (box-blurred alpha masks).

use tiny_skia::{Color, FillRule, Mask, Paint, Path, PathBuilder, Pixmap, Transform};

/// Rounded rectangle with continuous (superellipse, n=5) corners. `r` is the
/// visual radius; the curve starts ~1.3r from the corner like iOS squircles.
pub fn squircle(x: f32, y: f32, w: f32, h: f32, r: f32) -> Path {
    let r = r.min(w / 2.0).min(h / 2.0);
    let e = (r * 1.3).min(w / 2.0).min(h / 2.0);
    let n = 5.0f32;
    let steps = 14;
    let mut pb = PathBuilder::new();
    // corner centres in order TL, TR, BR, BL; (sx, sy) = direction to the corner
    let corners = [(x + e, y + e, -1.0, -1.0), (x + w - e, y + e, 1.0, -1.0), (x + w - e, y + h - e, 1.0, 1.0), (x + e, y + h - e, -1.0, 1.0)];
    let start_angles = [std::f32::consts::PI, 1.5 * std::f32::consts::PI, 0.0, 0.5 * std::f32::consts::PI];
    let mut first = true;
    for (i, &(cx, cy, _, _)) in corners.iter().enumerate() {
        let a0 = start_angles[i];
        for s in 0..=steps {
            let t = a0 + (s as f32 / steps as f32) * std::f32::consts::FRAC_PI_2;
            let (c, sn) = (t.cos(), t.sin());
            let px = cx + e * c.signum() * c.abs().powf(2.0 / n);
            let py = cy + e * sn.signum() * sn.abs().powf(2.0 / n);
            if first {
                pb.move_to(px, py);
                first = false;
            } else {
                pb.line_to(px, py);
            }
        }
    }
    pb.close();
    pb.finish().unwrap()
}

/// Capsule with fully round ends (horizontal or vertical).
pub fn pill(x: f32, y: f32, w: f32, h: f32) -> Path {
    let r = w.min(h) / 2.0;
    let k = 0.552_284_8 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish().unwrap()
}

pub fn circle(cx: f32, cy: f32, r: f32) -> Path {
    PathBuilder::from_circle(cx, cy, r).unwrap()
}

pub fn solid(c: (u8, u8, u8), a: u8) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(Color::from_rgba8(c.0, c.1, c.2, a));
    p.anti_alias = true;
    p
}

/// Soft drop shadow: rasterize the shape into a small alpha mask covering
/// only its bounding box (+ blur margin), blur it with three box passes
/// (~Gaussian), and composite flat black through it. Cost scales with the
/// shape, not the canvas.
pub fn shadow(pm: &mut Pixmap, path: &Path, dy: f32, blur: f32, alpha: u8, base: Transform) {
    let Some(b) = path.clone().transform(base).map(|p| p.bounds()) else {
        return;
    };
    let sc = base.sy.abs().max(0.01);
    let margin = (blur * sc * 1.6 + 2.0).ceil();
    let ox = (b.left() - margin).floor();
    let oy = (b.top() + dy * sc - margin).floor();
    let w = (b.width() + 2.0 * margin).ceil() as u32 + 1;
    let h = (b.height() + 2.0 * margin).ceil() as u32 + 1;
    let (Some(mut mask), Some(mut layer)) = (Mask::new(w, h), Pixmap::new(w, h)) else {
        return;
    };
    mask.fill_path(path, FillRule::Winding, true, base.post_translate(-ox, dy * sc - oy));
    let r = ((blur * sc) / 2.0).round().max(1.0) as usize;
    let data = mask.data_mut();
    let mut tmp = vec![0u8; data.len()];
    for _ in 0..3 {
        box_blur_h(data, &mut tmp, w as usize, h as usize, r);
        box_blur_v(&tmp, data, w as usize, h as usize, r);
    }
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(0, 0, 0, alpha));
    layer.fill_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, w as f32, h as f32).unwrap(), &paint, Transform::identity(), Some(&mask));
    pm.draw_pixmap(ox as i32, oy as i32, layer.as_ref(), &tiny_skia::PixmapPaint::default(), Transform::identity(), None);
}

pub fn box_blur_h(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let d = (2 * r + 1) as u32;
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let out = &mut dst[y * w..(y + 1) * w];
        let mut acc: u32 = 0;
        for i in 0..=r.min(w - 1) {
            acc += row[i] as u32;
        }
        for x in 0..w {
            out[x] = (acc / d) as u8;
            if x + r + 1 < w {
                acc += row[x + r + 1] as u32;
            }
            if x >= r {
                acc -= row[x - r] as u32;
            }
        }
    }
}

pub fn box_blur_v(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let d = (2 * r + 1) as u32;
    for x in 0..w {
        let mut acc: u32 = 0;
        for i in 0..=r.min(h - 1) {
            acc += src[i * w + x] as u32;
        }
        for y in 0..h {
            dst[y * w + x] = (acc / d) as u8;
            if y + r + 1 < h {
                acc += src[(y + r + 1) * w + x] as u32;
            }
            if y >= r {
                acc -= src[(y - r) * w + x] as u32;
            }
        }
    }
}

/// Soft dark halo behind arbitrary drawn content (text, strokes) so it stays
/// legible on any background: blur the layer's alpha and composite it under.
pub fn halo_under(layer: &Pixmap, radius_px: f32, strength: u8) -> Pixmap {
    halo_under_rgb(layer, radius_px, strength, [0, 0, 0])
}

/// [`halo_under`] with a halo colour (light halos under dark ink).
pub fn halo_under_rgb(layer: &Pixmap, radius_px: f32, strength: u8, rgb: [u8; 3]) -> Pixmap {
    let (w, h) = (layer.width() as usize, layer.height() as usize);
    let mut a: Vec<u8> = layer.data().chunks_exact(4).map(|p| p[3]).collect();
    let mut tmp = vec![0u8; a.len()];
    let r = (radius_px / 2.0).round().max(1.0) as usize;
    for _ in 0..2 {
        box_blur_h(&a, &mut tmp, w, h, r);
        box_blur_v(&tmp, &mut a, w, h, r);
    }
    let mut out = Pixmap::new(w as u32, h as u32).unwrap();
    for (d, &al) in out.data_mut().chunks_exact_mut(4).zip(a.iter()) {
        let v = ((al as u32 * strength as u32 * 2 / 255).min(255)) as u8;
        d[3] = v;
        for c in 0..3 {
            d[c] = (rgb[c] as u32 * v as u32 / 255) as u8; // premultiplied
        }
    }
    out.draw_pixmap(0, 0, layer.as_ref(), &tiny_skia::PixmapPaint::default(), Transform::identity(), None);
    out
}

/// Yune's ghost silhouette, centred at
/// (cx, cy) with height `s`.
pub fn ghost(cx: f32, cy: f32, s: f32) -> Path {
    ghost_phase(cx, cy, s, 0.0)
}

/// The ghost with its hem rippling: `phase` (radians) moves the waves along
/// the bottom edge, so advancing it makes the ghost look like it is gliding.
pub fn ghost_phase(cx: f32, cy: f32, s: f32, phase: f32) -> Path {
    let k = s / 190.0;
    let (ox, oy) = (cx - 100.0 * k, cy - 100.0 * k);
    let p = |x: f32, y: f32| (ox + x * k, oy + y * k);
    let mut pb = PathBuilder::new();
    let (x, y) = p(23.0, 89.0);
    pb.move_to(x, y);
    let c = |pb: &mut PathBuilder, a: (f32, f32), b: (f32, f32), e: (f32, f32)| {
        let (a, b, e) = (p(a.0, a.1), p(b.0, b.1), p(e.0, e.1));
        pb.cubic_to(a.0, a.1, b.0, b.1, e.0, e.1)
    };
    c(&mut pb, (23.0, 46.5), (57.5, 12.0), (100.0, 12.0));
    c(&mut pb, (142.5, 12.0), (177.0, 46.5), (177.0, 89.0));
    // Hem: a wave about y=184, ~2 waves across, amplitude 7.5 (the site's
    // scallops), sampled right to left.
    let amp = 9.0;
    let hem = |x: f32| 184.0 + amp * (phase + std::f32::consts::TAU * (177.0 - x) / 72.0 + std::f32::consts::FRAC_PI_2).sin() - 2.0;
    let (x, y) = p(177.0, hem(177.0).min(186.0));
    pb.line_to(x, y);
    let n = 28;
    for i in 1..=n {
        let xu = 177.0 - 154.0 * i as f32 / n as f32;
        let (x, y) = p(xu, hem(xu));
        pb.line_to(x, y);
    }
    pb.close();
    pb.finish().unwrap()
}
