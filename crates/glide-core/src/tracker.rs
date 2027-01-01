//! Cheap local object tracking for labels that follow things on screen
//! (people in a camera feed, a moving window). Grayscale template matching
//! (sum of absolute differences) in a small search window at reduced
//! resolution: a few hundred microseconds per object, no model calls. Claude
//! re-identifies objects on observation ticks; this keeps labels glued to
//! them in between.

#[derive(Clone, Debug)]
pub struct Template {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

/// Grayscale crop from a packed gray image.
pub fn crop(gray: &[u8], gw: u32, x: u32, y: u32, w: u32, h: u32) -> Template {
    let mut px = Vec::with_capacity((w * h) as usize);
    for yy in y..y + h {
        let s = (yy * gw + x) as usize;
        px.extend_from_slice(&gray[s..s + w as usize]);
    }
    Template { w, h, px }
}

/// BGRA frame -> gray, downscaled by an integer factor (box average).
pub fn gray_from_bgra(bgra: &[u8], w: u32, h: u32, stride: usize, factor: u32) -> (Vec<u8>, u32, u32) {
    let f = factor.max(1);
    let (ow, oh) = (w / f, h / f);
    let mut out = vec![0u8; (ow * oh) as usize];
    for oy in 0..oh {
        for ox in 0..ow {
            let mut sum = 0u32;
            for dy in 0..f {
                let row = ((oy * f + dy) as usize) * stride;
                for dx in 0..f {
                    let i = row + ((ox * f + dx) as usize) * 4;
                    sum += (bgra[i + 2] as u32 * 77 + bgra[i + 1] as u32 * 150 + bgra[i] as u32 * 29) >> 8;
                }
            }
            out[(oy * ow + ox) as usize] = (sum / (f * f)) as u8;
        }
    }
    (out, ow, oh)
}

/// Best match of `t` in `gray` near (px, py) (template top-left), searching
/// +-`radius`. Returns (x, y, mean abs diff per pixel).
pub fn find(gray: &[u8], gw: u32, gh: u32, t: &Template, px: i32, py: i32, radius: i32) -> Option<(i32, i32, f32)> {
    let mut best: Option<(i32, i32, u64)> = None;
    let max_x = gw as i32 - t.w as i32;
    let max_y = gh as i32 - t.h as i32;
    if max_x < 0 || max_y < 0 {
        return None;
    }
    // Subsample the template rows/cols by 2 for speed; refine at full res.
    for pass in 0..2 {
        let (cx, cy, r, step) = match (pass, best) {
            (0, _) => (px, py, radius, 2),
            (_, Some((bx, by, _))) => (bx, by, 2, 1),
            _ => return None,
        };
        let mut pass_best: Option<(i32, i32, u64)> = None;
        let mut y = (cy - r).max(0);
        while y <= (cy + r).min(max_y) {
            let mut x = (cx - r).max(0);
            while x <= (cx + r).min(max_x) {
                let limit = pass_best.map(|b| b.2).unwrap_or(u64::MAX);
                let mut sad = 0u64;
                let mut ty = 0;
                'rows: while ty < t.h {
                    let row = ((y as u32 + ty) * gw + x as u32) as usize;
                    let trow = (ty * t.w) as usize;
                    let mut tx = 0;
                    while tx < t.w {
                        sad += gray[row + tx as usize].abs_diff(t.px[trow + tx as usize]) as u64;
                        tx += step;
                    }
                    if sad > limit {
                        break 'rows;
                    }
                    ty += step;
                }
                if sad < limit {
                    pass_best = Some((x, y, sad));
                }
                x += step as i32;
            }
            y += step as i32;
        }
        best = pass_best.map(|(x, y, sad)| (x, y, sad * (step * step) as u64));
    }
    best.map(|(x, y, sad)| (x, y, sad as f32 / (t.w * t.h) as f32))
}

/// Blend the template toward the current appearance (people turn, light
/// changes) when the match is confident.
pub fn adapt(t: &mut Template, gray: &[u8], gw: u32, x: u32, y: u32, alpha: f32) {
    for ty in 0..t.h {
        for tx in 0..t.w {
            let g = gray[((y + ty) * gw + x + tx) as usize] as f32;
            let i = (ty * t.w + tx) as usize;
            t.px[i] = (t.px[i] as f32 * (1.0 - alpha) + g * alpha) as u8;
        }
    }
}

/// A match is trusted below this mean absolute difference.
pub const GOOD_MATCH: f32 = 22.0;

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(w: u32, h: u32, bx: u32, by: u32) -> Vec<u8> {
        let mut g: Vec<u8> = (0..w * h).map(|i| ((i % w) / 8 % 2 * 30 + 90) as u8).collect();
        for y in by..by + 20 {
            for x in bx..bx + 14 {
                g[(y * w + x) as usize] = if ((x - bx) + (y - by)) % 5 == 0 { 250 } else { 20 };
            }
        }
        g
    }

    #[test]
    fn follows_a_moving_object() {
        let (w, h) = (320, 180);
        let f0 = scene(w, h, 100, 60);
        let mut t = crop(&f0, w, 100, 60, 14, 20);
        let (mut x, mut y) = (100, 60);
        for step in 1..10 {
            let f = scene(w, h, 100 + step * 6, 60 + step * 2);
            let (nx, ny, score) = find(&f, w, h, &t, x, y, 16).unwrap();
            assert!(score < GOOD_MATCH, "score {score}");
            assert_eq!((nx, ny), (100 + step as i32 * 6, 60 + step as i32 * 2));
            adapt(&mut t, &f, w, nx as u32, ny as u32, 0.15);
            (x, y) = (nx, ny);
        }
    }

    #[test]
    fn reports_poor_match_when_object_leaves() {
        let (w, h) = (320, 180);
        let f0 = scene(w, h, 100, 60);
        let t = crop(&f0, w, 100, 60, 14, 20);
        let empty: Vec<u8> = (0..w * h).map(|i| ((i % w) / 8 % 2 * 30 + 90) as u8).collect();
        let (_, _, score) = find(&empty, w, h, &t, 100, 60, 16).unwrap();
        assert!(score > GOOD_MATCH);
    }

    #[test]
    fn gray_downscale() {
        let bgra = vec![255u8; 8 * 8 * 4];
        let (g, w, h) = gray_from_bgra(&bgra, 8, 8, 32, 2);
        assert_eq!((w, h), (4, 4));
        assert!(g.iter().all(|&v| v >= 254));
    }
}
