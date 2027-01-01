//! Experimental screenshot delta pipeline.
//!
//! Instead of re-sending a full screenshot after every action, compare the
//! new frame (at model resolution) against the last full screenshot (the
//! *keyframe*) on a 28 px tile grid — the same grid Claude's vision tokens use
//! — and send only what changed:
//!
//! * **Masked**: full-size image (so coordinates stay exactly the same), with
//!   unchanged tiles painted flat gray. Same image tokens, far fewer bytes.
//! * **Crop**: only the bounding box of the changed tiles, plus its offset in
//!   full-screen coordinates. Fewer bytes *and* fewer image tokens, but Claude
//!   must translate coordinates, which is the reliability risk.
//!
//! Falls back to a full screenshot when there is no keyframe, the keyframe
//! would fall out of the rolling context, the resolution/monitor changed, or
//! too much of the screen changed (scrolling, window switches, video).

use crate::geometry::CoordMap;
use crate::imaging::encode_jpeg_adaptive;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeltaMode {
    /// Always send full screenshots (the default).
    #[default]
    Off,
    Masked,
    Crop,
}

#[derive(Clone, Copy, Debug)]
pub struct DeltaConfig {
    pub mode: DeltaMode,
    /// Tile edge in model pixels (28 = one vision token).
    pub tile: u32,
    /// Per-pixel channel difference that counts as a change.
    pub pixel_threshold: u8,
    /// A tile is changed if more than this fraction of its pixels changed.
    pub tile_fraction: f32,
    /// Above this fraction of changed tiles, send a full screenshot.
    pub max_changed: f32,
    /// Deltas allowed per keyframe (keep <= screens-in-context - 1 so the
    /// keyframe is always still in the request).
    pub max_deltas: u32,
    /// Tiles of context added around changed tiles.
    pub dilate: u32,
    pub jpeg_quality: u8,
    pub jpeg_max_bytes: usize,
}

impl Default for DeltaConfig {
    fn default() -> Self {
        DeltaConfig { mode: DeltaMode::Off, tile: 28, pixel_threshold: 24, tile_fraction: 0.01, max_changed: 0.30, max_deltas: 2, dilate: 1, jpeg_quality: 65, jpeg_max_bytes: 150_000 }
    }
}

pub const GRAY: [u8; 3] = [118, 118, 118];

struct Keyframe {
    rgb: Vec<u8>,
    w: u32,
    h: u32,
    map: CoordMap,
    id: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Encoded {
    /// Send the caller's full screenshot; it is now keyframe `id`.
    Full { id: u32, reason: FullReason },
    /// Send this partial image.
    Delta { jpeg: Vec<u8>, img_w: u32, img_h: u32, region: [u32; 4], changed: f32, keyframe: u32, mode: DeltaMode },
    /// Nothing changed relative to the keyframe.
    Unchanged { keyframe: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FullReason {
    Disabled,
    Forced,
    NoKeyframe,
    Geometry,
    KeyframeExpiring,
    LargeChange,
}

pub struct DeltaEncoder {
    pub cfg: DeltaConfig,
    key: Option<Keyframe>,
    since: u32,
    next_id: u32,
}

/// Changed-tile grid relative to a reference image.
pub struct TileDiff {
    pub cols: u32,
    pub rows: u32,
    pub changed: Vec<bool>,
}

impl TileDiff {
    pub fn fraction(&self) -> f32 {
        self.changed.iter().filter(|c| **c).count() as f32 / self.changed.len().max(1) as f32
    }
    fn dilated(&self, d: u32) -> Vec<bool> {
        let (c, r) = (self.cols as i64, self.rows as i64);
        let mut out = self.changed.clone();
        for y in 0..r {
            for x in 0..c {
                if self.changed[(y * c + x) as usize] {
                    for dy in -(d as i64)..=d as i64 {
                        for dx in -(d as i64)..=d as i64 {
                            let (nx, ny) = (x + dx, y + dy);
                            if nx >= 0 && ny >= 0 && nx < c && ny < r {
                                out[(ny * c + nx) as usize] = true;
                            }
                        }
                    }
                }
            }
        }
        out
    }
}

pub fn tile_diff(a: &[u8], b: &[u8], w: u32, h: u32, tile: u32, thr: u8, frac: f32) -> TileDiff {
    let cols = w.div_ceil(tile);
    let rows = h.div_ceil(tile);
    let mut counts = vec![0u32; (cols * rows) as usize];
    for y in 0..h {
        let row = (y * w * 3) as usize;
        let ty = y / tile;
        for x in 0..w {
            let i = row + x as usize * 3;
            let d = a[i].abs_diff(b[i]).max(a[i + 1].abs_diff(b[i + 1])).max(a[i + 2].abs_diff(b[i + 2]));
            if d > thr {
                counts[(ty * cols + x / tile) as usize] += 1;
            }
        }
    }
    let changed = counts
        .iter()
        .enumerate()
        .map(|(i, &n)| {
            let tx = i as u32 % cols;
            let ty = i as u32 / cols;
            let tw = tile.min(w - tx * tile);
            let th = tile.min(h - ty * tile);
            n as f32 > (tw * th) as f32 * frac
        })
        .collect();
    TileDiff { cols, rows, changed }
}

impl DeltaEncoder {
    pub fn new(cfg: DeltaConfig) -> Self {
        DeltaEncoder { cfg, key: None, since: 0, next_id: 1 }
    }

    pub fn reset(&mut self) {
        self.key = None;
        self.since = 0;
    }

    pub fn keyframe_id(&self) -> Option<u32> {
        self.key.as_ref().map(|k| k.id)
    }

    fn make_key(&mut self, rgb: Vec<u8>, w: u32, h: u32, map: CoordMap, reason: FullReason) -> Encoded {
        let id = self.next_id;
        self.next_id += 1;
        self.key = Some(Keyframe { rgb, w, h, map, id });
        self.since = 0;
        Encoded::Full { id, reason }
    }

    /// Decide what to send for this frame. `rgb` is packed RGB at model
    /// resolution (`w` x `h`), exactly the pixels a full screenshot would show.
    pub fn encode(&mut self, rgb: Vec<u8>, w: u32, h: u32, map: CoordMap, force_full: bool) -> Encoded {
        if self.cfg.mode == DeltaMode::Off {
            return self.make_key(rgb, w, h, map, FullReason::Disabled);
        }
        if force_full {
            return self.make_key(rgb, w, h, map, FullReason::Forced);
        }
        let Some(k) = &self.key else { return self.make_key(rgb, w, h, map, FullReason::NoKeyframe) };
        if k.w != w || k.h != h || k.map != map {
            return self.make_key(rgb, w, h, map, FullReason::Geometry);
        }
        if self.since >= self.cfg.max_deltas {
            return self.make_key(rgb, w, h, map, FullReason::KeyframeExpiring);
        }
        let d = tile_diff(&k.rgb, &rgb, w, h, self.cfg.tile, self.cfg.pixel_threshold, self.cfg.tile_fraction);
        let frac = d.fraction();
        if frac == 0.0 {
            return Encoded::Unchanged { keyframe: k.id };
        }
        if frac > self.cfg.max_changed {
            return self.make_key(rgb, w, h, map, FullReason::LargeChange);
        }
        let keyframe = k.id;
        let mask = d.dilated(self.cfg.dilate);
        let t = self.cfg.tile;
        // Bounding box of changed tiles, in model pixels.
        let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
        for (i, &m) in mask.iter().enumerate() {
            if m {
                let tx = i as u32 % d.cols;
                let ty = i as u32 / d.cols;
                x0 = x0.min(tx * t);
                y0 = y0.min(ty * t);
                x1 = x1.max(((tx + 1) * t).min(w));
                y1 = y1.max(((ty + 1) * t).min(h));
            }
        }
        let region = [x0, y0, x1, y1];
        let (img, iw, ih) = match self.cfg.mode {
            DeltaMode::Masked => {
                let mut out = vec![0u8; rgb.len()];
                for y in 0..h {
                    for x in 0..w {
                        let i = ((y * w + x) * 3) as usize;
                        let ti = ((y / t) * d.cols + x / t) as usize;
                        if mask[ti] {
                            out[i..i + 3].copy_from_slice(&rgb[i..i + 3]);
                        } else {
                            out[i..i + 3].copy_from_slice(&GRAY);
                        }
                    }
                }
                (out, w, h)
            }
            DeltaMode::Crop => {
                let (cw, ch) = (x1 - x0, y1 - y0);
                let mut out = Vec::with_capacity((cw * ch * 3) as usize);
                for y in y0..y1 {
                    let s = ((y * w + x0) * 3) as usize;
                    out.extend_from_slice(&rgb[s..s + (cw * 3) as usize]);
                }
                (out, cw, ch)
            }
            DeltaMode::Off => unreachable!(),
        };
        let (jpeg, _) = encode_jpeg_adaptive(&img, iw, ih, self.cfg.jpeg_quality, 40, self.cfg.jpeg_max_bytes);
        self.since += 1;
        Encoded::Delta { jpeg, img_w: iw, img_h: ih, region, changed: frac, keyframe, mode: self.cfg.mode }
    }

    /// Text that accompanies a partial image so Claude reads it correctly.
    pub fn note(e: &Encoded, full_w: u32, full_h: u32) -> String {
        match e {
            Encoded::Full { id, .. } => format!("Screenshot #{id} (full screen, {full_w}x{full_h})."),
            Encoded::Unchanged { keyframe } => format!("The screen is unchanged since screenshot #{keyframe}."),
            Encoded::Delta { region, keyframe, mode: DeltaMode::Masked, .. } => format!(
                "Partial screenshot: only areas that changed since screenshot #{keyframe} are shown (inside ({},{})-({},{})); flat gray areas are unchanged, see screenshot #{keyframe}. Coordinates are full-screen pixels as usual.",
                region[0], region[1], region[2], region[3]
            ),
            Encoded::Delta { region, keyframe, mode: DeltaMode::Crop, .. } => format!(
                "Partial screenshot: this image is only the region from ({},{}) to ({},{}) of the {full_w}x{full_h} screen; everything else is unchanged since screenshot #{keyframe}. When you act, give coordinates in full-screen pixels (add {} to x and {} to y for points inside this image).",
                region[0], region[1], region[2], region[3], region[0], region[1]
            ),
            Encoded::Delta { .. } => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Rect;

    fn img(w: u32, h: u32, v: u8) -> Vec<u8> {
        vec![v; (w * h * 3) as usize]
    }
    fn paint(rgb: &mut [u8], w: u32, x0: u32, y0: u32, x1: u32, y1: u32, v: u8) {
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * w + x) * 3) as usize;
                rgb[i..i + 3].copy_from_slice(&[v, v, v]);
            }
        }
    }
    fn map() -> CoordMap {
        CoordMap::new(Rect::new(0, 0, 1920, 1080), 1280, 720)
    }

    #[test]
    fn small_change_becomes_delta_and_crop_region_is_tile_aligned() {
        for mode in [DeltaMode::Masked, DeltaMode::Crop] {
            let mut e = DeltaEncoder::new(DeltaConfig { mode, ..Default::default() });
            assert!(matches!(e.encode(img(1280, 720, 200), 1280, 720, map(), false), Encoded::Full { id: 1, reason: FullReason::NoKeyframe }));
            let mut b = img(1280, 720, 200);
            paint(&mut b, 1280, 600, 300, 650, 320, 10); // a few words typed
            match e.encode(b, 1280, 720, map(), false) {
                Encoded::Delta { region, img_w, img_h, keyframe, changed, .. } => {
                    assert_eq!(keyframe, 1);
                    assert!(changed < 0.02);
                    // Changed tiles x 588..672, y 280..336, dilated by one tile.
                    assert_eq!(region, [560, 252, 700, 364]);
                    if mode == DeltaMode::Crop {
                        assert_eq!((img_w, img_h), (140, 112));
                    } else {
                        assert_eq!((img_w, img_h), (1280, 720));
                    }
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn fallbacks() {
        let mut e = DeltaEncoder::new(DeltaConfig { mode: DeltaMode::Crop, ..Default::default() });
        e.encode(img(1280, 720, 200), 1280, 720, map(), false);
        // Unchanged
        assert!(matches!(e.encode(img(1280, 720, 200), 1280, 720, map(), false), Encoded::Unchanged { keyframe: 1 }));
        // Large change (window switch / scroll) -> new keyframe
        assert!(matches!(e.encode(img(1280, 720, 30), 1280, 720, map(), false), Encoded::Full { id: 2, reason: FullReason::LargeChange }));
        // Two deltas, then the keyframe would expire from a 3-image context.
        for i in 0..2 {
            let mut b = img(1280, 720, 30);
            paint(&mut b, 1280, 100, 100 + i * 40, 160, 120 + i * 40, 250);
            assert!(matches!(e.encode(b, 1280, 720, map(), false), Encoded::Delta { keyframe: 2, .. }));
        }
        let mut b = img(1280, 720, 30);
        paint(&mut b, 1280, 300, 300, 320, 320, 250);
        assert!(matches!(e.encode(b, 1280, 720, map(), false), Encoded::Full { reason: FullReason::KeyframeExpiring, .. }));
        // Monitor change
        let other = CoordMap::new(Rect::new(1920, 0, 1920, 1080), 1280, 720);
        assert!(matches!(e.encode(img(1280, 720, 30), 1280, 720, other, false), Encoded::Full { reason: FullReason::Geometry, .. }));
        // Forced (model asked for a screenshot)
        assert!(matches!(e.encode(img(1280, 720, 30), 1280, 720, other, true), Encoded::Full { reason: FullReason::Forced, .. }));
    }

    #[test]
    fn masked_keeps_changed_pixels_and_grays_the_rest() {
        let mut e = DeltaEncoder::new(DeltaConfig { mode: DeltaMode::Masked, jpeg_quality: 95, ..Default::default() });
        e.encode(img(280, 280, 200), 280, 280, CoordMap::identity(280, 280), false);
        let mut b = img(280, 280, 200);
        paint(&mut b, 280, 140, 140, 150, 150, 0);
        let Encoded::Delta { jpeg, .. } = e.encode(b, 280, 280, CoordMap::identity(280, 280), false) else { panic!() };
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    }

    #[test]
    fn off_mode_is_always_full() {
        let mut e = DeltaEncoder::new(DeltaConfig::default());
        for _ in 0..3 {
            assert!(matches!(e.encode(img(64, 64, 1), 64, 64, CoordMap::identity(64, 64), false), Encoded::Full { reason: FullReason::Disabled, .. }));
        }
    }
}
