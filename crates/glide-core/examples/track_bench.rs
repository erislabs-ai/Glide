//! SIMULATED cost of local object tracking (per tracked label, per step).
//! `cargo run --release -p glide-core --example track_bench`
use glide_core::tracker::{adapt, crop, find};
use std::time::Instant;

fn main() {
    // A person ~110x310 desktop px tracked at factor 4 -> template ~28x78,
    // search region object + 2x(margin 179 px)/4 -> ~117x167 gray pixels.
    for (label, tw, th, rw, rh, radius) in [("person in camera feed (factor 4)", 28u32, 78u32, 117u32, 167u32, 44i32), ("small object (factor 2)", 24, 24, 72, 72, 24)] {
        let gray: Vec<u8> = (0..rw * rh).map(|i| ((i * 2654435761u32) >> 24) as u8).collect();
        let mut t = crop(&gray, rw, (rw - tw) / 2, (rh - th) / 2, tw, th);
        let n = 500;
        let t0 = Instant::now();
        for _ in 0..n {
            let r = find(&gray, rw, rh, &t, ((rw - tw) / 2) as i32 - 3, ((rh - th) / 2) as i32 + 2, radius).unwrap();
            adapt(&mut t, &gray, rw, r.0 as u32, r.1 as u32, 0.12);
        }
        println!("{label}: {:.3} ms per tracking step (match + template update), this machine", t0.elapsed().as_secs_f64() * 1000.0 / n as f64);
    }
}
