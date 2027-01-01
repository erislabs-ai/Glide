//! Micro-benchmarks of the portable pipeline stages.
//! `cargo run --release -p glide-core --example bench`
//! (On the target PC, `glide.exe --selftest` measures the Windows-specific
//! stages such as GDI/DXGI capture and UI Automation.)

use glide_core::claude::{build_request, image_block_jpeg, tool_result, RequestOpts};
use glide_core::context::Context;
use glide_core::imaging::{downscale_to_rgb, encode_jpeg_adaptive, gray_thumb, Frame};
use glide_core::metrics::percentile;
use glide_core::perception::{diff, THUMB_W};
use glide_core::vad::{EnergyVad, Vad};
use serde_json::json;
use std::time::Instant;

/// A synthetic "desktop": window chrome, text-like strokes, a photo-ish area.
fn desktop(w: u32, h: u32) -> Frame {
    let mut f = Frame::new_solid(w, h, [243, 243, 243, 255]);
    let mut seed = 12345u32;
    let mut rnd = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for y in 0..h {
        for x in 0..w {
            let i = y as usize * f.stride + x as usize * 4;
            let px = &mut f.data[i..i + 4];
            if y < 40 {
                px.copy_from_slice(&[32, 32, 36, 255]);
            } else if x > w * 2 / 3 && y > h / 3 {
                let v = ((x * 7 + y * 3) % 255) as u8;
                px.copy_from_slice(&[v, v / 2 + 60, 200 - v / 3, 255]);
            } else if (y / 18) % 2 == 0 && x % 9 < 6 && rnd() % 3 == 0 {
                px.copy_from_slice(&[30, 30, 30, 255]);
            }
        }
    }
    f
}

fn time<F: FnMut()>(n: usize, mut f: F) -> (f64, f64) {
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        let t = Instant::now();
        f();
        v.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (percentile(&v, 50.0), percentile(&v, 95.0))
}

fn main() {
    println!("{:<52} {:>9} {:>9}", "stage", "p50 ms", "p95 ms");
    let row = |name: &str, (a, b): (f64, f64)| println!("{name:<52} {a:>9.3} {b:>9.3}");
    for (w, h) in [(1366u32, 768u32), (1920, 1080)] {
        let f = desktop(w, h);
        let (tw, th) = glide_core::geometry::fit_within(w, h, 1280, 720);
        let mut bytes = 0;
        row(&format!("downscale {w}x{h} -> {tw}x{th}"), time(20, || {
            std::hint::black_box(downscale_to_rgb(&f, tw, th));
        }));
        let rgb = downscale_to_rgb(&f, tw, th);
        row(&format!("JPEG encode {tw}x{th} (adaptive quality)"), time(20, || {
            bytes = encode_jpeg_adaptive(&rgb, tw, th, 72, 40, 220_000).0.len();
        }));
        println!("    -> {} KB, {} visual tokens", bytes / 1024, glide_core::geometry::visual_tokens(tw, th));
        row(&format!("160x90 luma thumbnail from {w}x{h} frame"), time(50, || {
            std::hint::black_box(gray_thumb(&f, 160, 90));
        }));
    }
    let a = vec![100u8; 14400];
    let b = vec![110u8; 14400];
    row("thumbnail diff (160x90)", time(1000, || {
        std::hint::black_box(diff(&a, &b, THUMB_W));
    }));
    let mut vad = EnergyVad::default();
    let fr: Vec<i16> = (0..320).map(|i| ((i as f32 * 0.21).sin() * 4000.0) as i16).collect();
    row("energy VAD, one 20 ms frame", time(5000, || {
        std::hint::black_box(vad.process(&fr));
    }));
    // A 10-turn task with 3 screenshots retained: build + serialize request.
    let mut ctx = Context::default();
    let jpg = "A".repeat(140_000);
    ctx.begin("fill in the form", Some((jpg.clone(), "1280x720".into())));
    for i in 0..10 {
        let id = format!("t{i}");
        ctx.push_assistant(json!({"role":"assistant","content":[{"type":"tool_use","id":id,"name":"left_click","toolset_name":"computer","input":{"coordinate":[10,10]}}]}), "");
        ctx.push_results(vec![tool_result(&id, Some("computer"), json!([image_block_jpeg(jpg.clone())]), false)]);
    }
    let mut size = 0;
    row("build + serialize request (10 turns, 3 screenshots kept)", time(50, || {
        let body = build_request(&RequestOpts::default(), glide_core::prompts::SYSTEM, &ctx.request_messages());
        size = serde_json::to_vec(&body).unwrap().len();
    }));
    println!("    -> request body {} KB, images in request: {}", size / 1024, ctx.count_images());
}
