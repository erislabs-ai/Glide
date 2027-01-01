//! Pixel work: downscaling, grayscale thumbnails, redaction and JPEG.
//!
//! Everything here is scalar Rust (SSE2 auto-vectorisation at most), so it runs
//! on CPUs without AVX. Screenshots arrive as top-down BGRA, which is what both
//! GDI DIB sections and DXGI desktop duplication produce.

use crate::geometry::Rect;

/// A captured frame in BGRA (top-down).
#[derive(Clone)]
pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub stride: usize,
    pub data: Vec<u8>,
}

impl Frame {
    pub fn new_solid(w: u32, h: u32, bgra: [u8; 4]) -> Self {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..w * h {
            data.extend_from_slice(&bgra);
        }
        Frame { w, h, stride: w as usize * 4, data }
    }
    #[inline]
    pub fn px(&self, x: u32, y: u32) -> [u8; 4] {
        let i = y as usize * self.stride + x as usize * 4;
        [self.data[i], self.data[i + 1], self.data[i + 2], self.data[i + 3]]
    }
    /// Crop to a sub-rectangle (frame-local coordinates).
    pub fn crop(&self, r: Rect) -> Frame {
        let r = r.intersect(&Rect::new(0, 0, self.w as i32, self.h as i32)).unwrap_or(Rect::new(0, 0, 1, 1));
        let mut data = Vec::with_capacity((r.w * r.h * 4) as usize);
        for y in r.y..r.bottom() {
            let s = y as usize * self.stride + r.x as usize * 4;
            data.extend_from_slice(&self.data[s..s + r.w as usize * 4]);
        }
        Frame { w: r.w as u32, h: r.h as u32, stride: r.w as usize * 4, data }
    }
    /// Fill a rectangle (frame-local) with an opaque colour: used to blank
    /// password fields before anything leaves the machine.
    pub fn redact(&mut self, r: Rect) {
        let Some(r) = r.intersect(&Rect::new(0, 0, self.w as i32, self.h as i32)) else { return };
        for y in r.y..r.bottom() {
            let row = y as usize * self.stride;
            for x in r.x..r.right() {
                let i = row + x as usize * 4;
                self.data[i..i + 4].copy_from_slice(&[40, 40, 40, 255]);
            }
        }
    }
}

/// Precompute the source span [start, end) for every destination column/row.
fn spans(src: u32, dst: u32) -> Vec<(u32, u32)> {
    (0..dst)
        .map(|d| {
            let a = (d as u64 * src as u64 / dst as u64) as u32;
            let b = (((d as u64 + 1) * src as u64).div_ceil(dst as u64) as u32).max(a + 1).min(src);
            (a, b)
        })
        .collect()
}

/// Area-average downscale BGRA -> packed RGB. Upscaling is not supported (the
/// caller never asks for it); equal sizes are a straight copy.
pub fn downscale_to_rgb(f: &Frame, dw: u32, dh: u32) -> Vec<u8> {
    let dw = dw.min(f.w).max(1);
    let dh = dh.min(f.h).max(1);
    let mut out = vec![0u8; (dw * dh * 3) as usize];
    let xs = spans(f.w, dw);
    let ys = spans(f.h, dh);
    // Row accumulator: sum of each source column over the current y-span.
    let mut acc = vec![0u32; f.w as usize * 3];
    for (dy, &(y0, y1)) in ys.iter().enumerate() {
        acc.iter_mut().for_each(|v| *v = 0);
        for y in y0..y1 {
            let row = &f.data[y as usize * f.stride..y as usize * f.stride + f.w as usize * 4];
            for (x, px) in row.chunks_exact(4).enumerate() {
                acc[x * 3] += px[2] as u32; // R
                acc[x * 3 + 1] += px[1] as u32; // G
                acc[x * 3 + 2] += px[0] as u32; // B
            }
        }
        let rows = y1 - y0;
        let orow = dy * dw as usize * 3;
        for (dx, &(x0, x1)) in xs.iter().enumerate() {
            let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
            for x in x0..x1 {
                r += acc[x as usize * 3];
                g += acc[x as usize * 3 + 1];
                b += acc[x as usize * 3 + 2];
            }
            let n = (x1 - x0) * rows;
            let o = orow + dx * 3;
            out[o] = ((r + n / 2) / n) as u8;
            out[o + 1] = ((g + n / 2) / n) as u8;
            out[o + 2] = ((b + n / 2) / n) as u8;
        }
    }
    out
}

/// Luma thumbnail (default 160x90) used for local change detection. Uses a
/// sparse sample grid (at most 4x4 samples per cell) so it stays cheap even on
/// a 4K frame.
pub fn gray_thumb(f: &Frame, tw: u32, th: u32) -> Vec<u8> {
    let mut out = vec![0u8; (tw * th) as usize];
    let xs = spans(f.w, tw);
    let ys = spans(f.h, th);
    for (ty, &(y0, y1)) in ys.iter().enumerate() {
        let ystep = ((y1 - y0) / 4).max(1);
        for (tx, &(x0, x1)) in xs.iter().enumerate() {
            let xstep = ((x1 - x0) / 4).max(1);
            let mut sum = 0u32;
            let mut n = 0u32;
            let mut y = y0;
            while y < y1 {
                let row = y as usize * f.stride;
                let mut x = x0;
                while x < x1 {
                    let i = row + x as usize * 4;
                    // BT.601 integer luma
                    sum += (f.data[i + 2] as u32 * 77 + f.data[i + 1] as u32 * 150 + f.data[i] as u32 * 29) >> 8;
                    n += 1;
                    x += xstep;
                }
                y += ystep;
            }
            out[ty * tw as usize + tx] = (sum / n.max(1)) as u8;
        }
    }
    out
}

/// Encode packed RGB as baseline JPEG (4:2:0).
pub fn encode_jpeg(rgb: &[u8], w: u32, h: u32, quality: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len() / 8);
    let mut enc = jpeg_encoder::Encoder::new(&mut out, quality.clamp(10, 95));
    enc.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
    enc.encode(rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
        .expect("in-memory JPEG encoding cannot fail for valid dimensions");
    out
}

/// Adaptive quality: start at `q` and step down until the image fits the byte
/// budget (busy screens compress worse). Returns (bytes, quality used).
pub fn encode_jpeg_adaptive(rgb: &[u8], w: u32, h: u32, q: u8, q_min: u8, max_bytes: usize) -> (Vec<u8>, u8) {
    let mut q = q;
    loop {
        let b = encode_jpeg(rgb, w, h, q);
        if b.len() <= max_bytes || q <= q_min {
            return (b, q);
        }
        q = q.saturating_sub(12).max(q_min);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker(w: u32, h: u32) -> Frame {
        let mut f = Frame::new_solid(w, h, [0, 0, 0, 255]);
        for y in 0..h {
            for x in 0..w {
                if (x / 8 + y / 8) % 2 == 0 {
                    let i = y as usize * f.stride + x as usize * 4;
                    f.data[i..i + 3].copy_from_slice(&[255, 255, 255]);
                }
            }
        }
        f
    }

    #[test]
    fn downscale_averages() {
        let f = Frame::new_solid(4, 4, [10, 20, 30, 255]);
        let out = downscale_to_rgb(&f, 2, 2);
        assert_eq!(&out[0..3], &[30, 20, 10]); // BGRA -> RGB
        let c = checker(64, 64);
        let out = downscale_to_rgb(&c, 4, 4);
        assert!(out.iter().all(|&v| (120..=136).contains(&v)), "{out:?}");
    }

    #[test]
    fn thumb_and_jpeg() {
        let c = checker(1366, 768);
        let t = gray_thumb(&c, 160, 90);
        assert_eq!(t.len(), 160 * 90);
        let rgb = downscale_to_rgb(&c, 1280, 720);
        let (jpg, q) = encode_jpeg_adaptive(&rgb, 1280, 720, 75, 40, 400_000);
        assert_eq!(&jpg[0..2], &[0xFF, 0xD8]);
        assert!(q <= 75);
    }

    #[test]
    fn redact_blanks_area() {
        let mut f = Frame::new_solid(10, 10, [255, 255, 255, 255]);
        f.redact(Rect::new(2, 2, 3, 3));
        assert_eq!(f.px(3, 3), [40, 40, 40, 255]);
        assert_eq!(f.px(6, 6), [255, 255, 255, 255]);
    }
}
