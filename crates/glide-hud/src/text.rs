//! Text: Hanken Grotesk (OFL) outlines -> tiny-skia paths, cached per glyph.
//! Upright styles only (Design 101 rule 5).

use ab_glyph::{Font, FontRef, GlyphId, OutlineCurve, PxScale, PxScaleFont, ScaleFont};
use std::cell::RefCell;
use std::collections::HashMap;
use tiny_skia::{FillRule, Paint, Path, PathBuilder, Pixmap, Transform};

static REGULAR: &[u8] = include_bytes!("../assets/fonts/HankenGrotesk-Regular.ttf");
static MEDIUM: &[u8] = include_bytes!("../assets/fonts/HankenGrotesk-Medium.ttf");
static SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/HankenGrotesk-SemiBold.ttf");
static BOLD: &[u8] = include_bytes!("../assets/fonts/HankenGrotesk-Bold.ttf");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Weight {
    Regular,
    Medium,
    SemiBold,
    Bold,
}

pub struct Fonts {
    faces: [FontRef<'static>; 4],
    cache: RefCell<HashMap<(Weight, GlyphId), Option<Path>>>,
}

impl Default for Fonts {
    fn default() -> Self {
        Self::new()
    }
}

impl Fonts {
    pub fn new() -> Self {
        Fonts {
            faces: [
                FontRef::try_from_slice(REGULAR).expect("bundled font"),
                FontRef::try_from_slice(MEDIUM).expect("bundled font"),
                FontRef::try_from_slice(SEMIBOLD).expect("bundled font"),
                FontRef::try_from_slice(BOLD).expect("bundled font"),
            ],
            cache: RefCell::new(HashMap::new()),
        }
    }

    fn face(&self, w: Weight) -> &FontRef<'static> {
        &self.faces[w as usize]
    }

    /// ab_glyph's PxScale is "line height in px"; Glide (like CSS) sizes text
    /// by the em. Convert so advances match the em-scaled outlines.
    fn scaled(&self, w: Weight, px: f32) -> PxScaleFont<&FontRef<'static>> {
        let f = self.face(w);
        let upem = f.units_per_em().unwrap_or(1000.0);
        f.as_scaled(PxScale::from(px * f.height_unscaled() / upem))
    }

    /// Glyph outline in font units (y up), cached.
    fn glyph_path(&self, w: Weight, id: GlyphId) -> Option<Path> {
        if let Some(p) = self.cache.borrow().get(&(w, id)) {
            return p.clone();
        }
        let path = self.face(w).outline(id).and_then(|o| {
            let mut pb = PathBuilder::new();
            let mut last: Option<ab_glyph::Point> = None;
            for c in &o.curves {
                let (start, end) = match c {
                    OutlineCurve::Line(a, b) => (*a, *b),
                    OutlineCurve::Quad(a, _, b) => (*a, *b),
                    OutlineCurve::Cubic(a, _, _, b) => (*a, *b),
                };
                if last.map(|l| (l.x - start.x).abs() > 0.01 || (l.y - start.y).abs() > 0.01).unwrap_or(true) {
                    if last.is_some() {
                        pb.close();
                    }
                    pb.move_to(start.x, -start.y);
                }
                match c {
                    OutlineCurve::Line(_, b) => pb.line_to(b.x, -b.y),
                    OutlineCurve::Quad(_, c1, b) => pb.quad_to(c1.x, -c1.y, b.x, -b.y),
                    OutlineCurve::Cubic(_, c1, c2, b) => pb.cubic_to(c1.x, -c1.y, c2.x, -c2.y, b.x, -b.y),
                }
                last = Some(end);
            }
            pb.close();
            pb.finish()
        });
        self.cache.borrow_mut().insert((w, id), path.clone());
        path
    }

    /// Advance width of a string at `px` size, with kerning and tracking (em).
    pub fn measure(&self, s: &str, w: Weight, px: f32, tracking: f32) -> f32 {
        let f = self.scaled(w, px);
        let mut x = 0.0;
        let mut prev: Option<GlyphId> = None;
        for ch in s.chars() {
            let id = f.glyph_id(ch);
            if let Some(p) = prev {
                x += f.kern(p, id);
            }
            x += f.h_advance(id) + tracking * px;
            prev = Some(id);
        }
        x
    }

    pub fn ascent(&self, w: Weight, px: f32) -> f32 {
        self.scaled(w, px).ascent()
    }
    pub fn descent(&self, w: Weight, px: f32) -> f32 {
        self.scaled(w, px).descent()
    }
    /// Cap height approximation for optical vertical centering.
    pub fn cap_height(&self, w: Weight, px: f32) -> f32 {
        let f = self.face(w);
        let id = f.glyph_id('H');
        f.outline(id).map(|o| (o.bounds.max.y - o.bounds.min.y).abs() / f.units_per_em().unwrap_or(1000.0) * px).unwrap_or(px * 0.7)
    }

    /// Draw text with its baseline at (x, y).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&self, pm: &mut Pixmap, s: &str, w: Weight, px: f32, tracking: f32, x: f32, y: f32, paint: &Paint, base: Transform) {
        let face = self.face(w);
        let upem = face.units_per_em().unwrap_or(1000.0);
        let scale = px / upem;
        let f = self.scaled(w, px);
        let mut pen = x;
        let mut prev: Option<GlyphId> = None;
        for ch in s.chars() {
            let id = f.glyph_id(ch);
            if let Some(p) = prev {
                pen += f.kern(p, id);
            }
            if let Some(path) = self.glyph_path(w, id) {
                let t = base.pre_translate(pen, y).pre_scale(scale, scale);
                pm.fill_path(&path, paint, FillRule::Winding, t, None);
            }
            pen += f.h_advance(id) + tracking * px;
            prev = Some(id);
        }
    }

    /// Greedy word wrap into at most `max_lines`; the last line is ellipsized.
    /// With `keep_tail` the *end* of the text is kept (live transcripts).
    pub fn wrap(&self, s: &str, w: Weight, px: f32, max_w: f32, max_lines: usize, keep_tail: bool) -> Vec<String> {
        let words: Vec<&str> = s.split_whitespace().collect();
        if words.is_empty() {
            return vec![];
        }
        let fits = |t: &str| self.measure(t, w, px, 0.0) <= max_w;
        let mut lines: Vec<String> = vec![];
        let mut cur = String::new();
        let order: Vec<&str> = if keep_tail { words.iter().rev().cloned().collect() } else { words.clone() };
        let mut overflow = false;
        for word in order {
            let cand = if cur.is_empty() {
                word.to_string()
            } else if keep_tail {
                format!("{word} {cur}")
            } else {
                format!("{cur} {word}")
            };
            if fits(&cand) {
                cur = cand;
            } else {
                if !cur.is_empty() {
                    lines.push(std::mem::take(&mut cur));
                }
                if lines.len() == max_lines {
                    overflow = true;
                    break;
                }
                cur = word.to_string();
            }
        }
        if !overflow && !cur.is_empty() {
            if lines.len() < max_lines {
                lines.push(cur);
            } else {
                overflow = true;
            }
        }
        if keep_tail {
            lines.reverse();
        }
        if overflow {
            let ell = '\u{2026}';
            if keep_tail {
                let first = &mut lines[0];
                let mut t = format!("{ell}{first}");
                while !fits(&t) && t.chars().count() > 2 {
                    let mut c: Vec<char> = t.chars().collect();
                    c.remove(1);
                    t = c.into_iter().collect();
                }
                *first = t;
            } else {
                let last = lines.last_mut().unwrap();
                let mut t = format!("{last}{ell}");
                while !fits(&t) && t.chars().count() > 2 {
                    let mut c: Vec<char> = t.chars().collect();
                    c.remove(c.len() - 2);
                    t = c.into_iter().collect();
                }
                *last = t;
            }
        }
        // Single words longer than the line get hard-ellipsized.
        for l in lines.iter_mut() {
            while !fits(l) && l.chars().count() > 2 {
                let mut c: Vec<char> = l.chars().collect();
                c.truncate(c.len() - 2);
                c.push('\u{2026}');
                *l = c.into_iter().collect();
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wraps_and_ellipsizes() {
        let f = Fonts::new();
        let s = "Yes, I can hear you. What would you like me to do on your computer today?";
        let l = f.wrap(s, Weight::Regular, 15.0, 200.0, 2, false);
        assert_eq!(l.len(), 2);
        assert!(l[1].ends_with('\u{2026}'));
        let t = f.wrap(s, Weight::Regular, 15.0, 200.0, 1, true);
        assert_eq!(t.len(), 1);
        assert!(t[0].starts_with('\u{2026}') && t[0].ends_with("today?"));
        assert!(f.measure("Listening", Weight::Medium, 12.0, 0.0) > 40.0);
    }
}
