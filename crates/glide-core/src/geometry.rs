//! Coordinate spaces.
//!
//! * **Desktop space**: physical pixels of the Windows virtual desktop (the
//!   process is per-monitor DPI aware, so no logical/physical confusion).
//!   Monitors can have negative origins.
//! * **Model space**: pixels of the (downscaled) screenshot Claude saw.
//!
//! A [`CoordMap`] is created for every screenshot and travels with it, so a
//! coordinate from Claude is always mapped with the exact scale of the image it
//! was looking at, even if the user moved the HUD to another monitor since.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }
    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = self.right().min(o.right());
        let y1 = self.bottom().min(o.bottom());
        (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
    }
    pub fn area(&self) -> i64 {
        self.w.max(0) as i64 * self.h.max(0) as i64
    }
}

/// Largest size that fits inside `max_w` x `max_h` (and the model's visual
/// token budget) while preserving aspect ratio. Never upscales.
pub fn fit_within(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (0, 0);
    }
    // Compare in the orientation of the source: a portrait monitor gets the
    // same pixel budget rotated.
    let (mw, mh) = if h > w { (max_h, max_w) } else { (max_w, max_h) };
    let s = (mw as f64 / w as f64).min(mh as f64 / h as f64).min(1.0);
    let mut ow = ((w as f64 * s).round() as u32).max(1);
    let mut oh = ((h as f64 * s).round() as u32).max(1);
    // Respect the high-resolution tier limits (2576 px long edge, 4784 visual
    // tokens of 28x28) even if a user configures a huge max size.
    while ow.max(oh) > 2576 || visual_tokens(ow, oh) > 4784 {
        ow = (ow as f64 * 0.95) as u32;
        oh = (oh as f64 * 0.95) as u32;
    }
    (ow, oh)
}

/// Visual tokens consumed by an image of this size on current Claude models.
pub fn visual_tokens(w: u32, h: u32) -> u32 {
    w.div_ceil(28) * h.div_ceil(28)
}

/// Mapping between a screenshot (model space) and the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CoordMap {
    /// Area of the desktop the screenshot covers (desktop pixels).
    pub source: Rect,
    /// Size of the image sent to the model.
    pub image_w: u32,
    pub image_h: u32,
}

impl CoordMap {
    pub fn new(source: Rect, image_w: u32, image_h: u32) -> Self {
        CoordMap { source, image_w, image_h }
    }
    pub fn identity(w: u32, h: u32) -> Self {
        Self::new(Rect::new(0, 0, w as i32, h as i32), w, h)
    }
    pub fn sx(&self) -> f64 {
        self.source.w as f64 / self.image_w.max(1) as f64
    }
    pub fn sy(&self) -> f64 {
        self.source.h as f64 / self.image_h.max(1) as f64
    }
    /// Model pixel -> desktop pixel. The centre of the model pixel is used so
    /// that heavy downscaling does not bias clicks up-left. Out-of-range input
    /// is an error (Claude occasionally guesses beyond the image edge).
    pub fn to_desktop(&self, x: f64, y: f64) -> Result<(i32, i32), String> {
        let tol = 2.0;
        if x < -tol || y < -tol || x > self.image_w as f64 + tol || y > self.image_h as f64 + tol {
            return Err(format!(
                "coordinate ({x},{y}) is outside the {}x{} screenshot",
                self.image_w, self.image_h
            ));
        }
        let x = x.clamp(0.0, self.image_w as f64 - 1.0);
        let y = y.clamp(0.0, self.image_h as f64 - 1.0);
        let dx = self.source.x as f64 + (x + 0.5) * self.sx();
        let dy = self.source.y as f64 + (y + 0.5) * self.sy();
        let dx = (dx.floor() as i32).clamp(self.source.x, self.source.right() - 1);
        let dy = (dy.floor() as i32).clamp(self.source.y, self.source.bottom() - 1);
        Ok((dx, dy))
    }
    /// Desktop pixel -> model pixel (for reporting the cursor position).
    pub fn to_model(&self, x: i32, y: i32) -> (i32, i32) {
        let mx = ((x - self.source.x) as f64 / self.sx()).floor() as i32;
        let my = ((y - self.source.y) as f64 / self.sy()).floor() as i32;
        (mx, my)
    }
    /// A model-space region -> desktop rectangle (zoom).
    pub fn region_to_desktop(&self, r: [f64; 4]) -> Result<Rect, String> {
        let (x0, y0) = self.to_desktop(r[0].min(r[2]), r[1].min(r[3]))?;
        let (x1, y1) = self.to_desktop(r[0].max(r[2]), r[1].max(r[3]))?;
        let w = (x1 - x0).max(8);
        let h = (y1 - y0).max(8);
        Ok(Rect::new(x0, y0, w, h))
    }
}

/// Convert a desktop point to the 0..=65535 normalised coordinates SendInput
/// expects with `MOUSEEVENTF_VIRTUALDESK`.
pub fn to_sendinput_absolute(x: i32, y: i32, virtual_desktop: Rect) -> (i32, i32) {
    let nx = ((x - virtual_desktop.x) as f64 * 65535.0 / (virtual_desktop.w - 1).max(1) as f64).round();
    let ny = ((y - virtual_desktop.y) as f64 * 65535.0 / (virtual_desktop.h - 1).max(1) as f64).round();
    (nx.clamp(0.0, 65535.0) as i32, ny.clamp(0.0, 65535.0) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_preserves_aspect() {
        assert_eq!(fit_within(1920, 1080, 1280, 720), (1280, 720));
        assert_eq!(fit_within(1366, 768, 1280, 720), (1280, 720));
        assert_eq!(fit_within(1280, 1024, 1280, 720), (900, 720));
        assert_eq!(fit_within(1024, 768, 1280, 720), (960, 720));
        assert_eq!(fit_within(800, 600, 1280, 720), (800, 600)); // no upscale
        assert_eq!(fit_within(1080, 1920, 1280, 720), (720, 1280)); // portrait
    }

    #[test]
    fn roundtrip_mapping_with_negative_origin() {
        // Second monitor to the left of the primary, 150% DPI 2560x1440 panel.
        let m = CoordMap::new(Rect::new(-2560, 0, 2560, 1440), 1280, 720);
        let (x, y) = m.to_desktop(640.0, 360.0).unwrap();
        assert_eq!((x, y), (-1279, 721));
        let (mx, my) = m.to_model(x, y);
        assert_eq!((mx, my), (640, 360));
        assert!(m.to_desktop(1400.0, 10.0).is_err());
        // Edge pixels stay on the monitor.
        let (x, y) = m.to_desktop(1279.0, 719.0).unwrap();
        assert!(x <= -1 && y <= 1439);
    }

    #[test]
    fn sendinput_normalisation() {
        let vd = Rect::new(-1920, 0, 3840, 1080);
        assert_eq!(to_sendinput_absolute(-1920, 0, vd), (0, 0));
        assert_eq!(to_sendinput_absolute(1919, 1079, vd), (65535, 65535));
    }

    #[test]
    fn token_budget() {
        assert_eq!(visual_tokens(1280, 720), 46 * 26);
        let (w, h) = fit_within(5000, 3000, 5000, 3000);
        assert!(visual_tokens(w, h) <= 4784 && w.max(h) <= 2576);
    }
}
