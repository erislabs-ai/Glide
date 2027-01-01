//! Glide's heads-up display, rendered in software.
//!
//! Why software: the target machines have no dedicated GPU (sometimes not
//! even a WDDM 1.2 driver), and the HUD is tiny (a few hundred pixels). A
//! frame takes about a millisecond on the CPU, frames are only produced while
//! something is animating, and the same code renders preview PNGs on Linux.
//!
//! Visual language: a white rosette with a dark pointer, a glass state chip with a live waveform and a round stop button,
//! a near-black caption pill, squircle corners for every box that is not a
//! pill or circle, Hanken Grotesk upright only, no status dots.

pub mod anim;
pub mod canvas;
pub mod cursor;
pub mod hud;
pub mod icons;
pub mod shapes;
pub mod text;
pub mod theme;

pub use hud::{render_hud, HitTarget, HudLayout, HudModel, HudRenderer, HudState, Role};
pub use tiny_skia::Pixmap;

/// Convert a tiny-skia pixmap (premultiplied RGBA) into premultiplied BGRA,
/// the format `UpdateLayeredWindow` expects.
pub fn to_bgra_premul(p: &Pixmap, out: &mut Vec<u8>) {
    out.clear();
    out.reserve(p.data().len());
    for px in p.data().chunks_exact(4) {
        out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
}
