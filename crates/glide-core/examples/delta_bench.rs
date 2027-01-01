//! SIMULATED comparison of the full-screenshot pipeline vs the experimental
//! delta pipelines (masked, crop). Synthetic 1280x720 screens, no network, no
//! model: measures bytes, image tokens, simulated upload time, encode CPU,
//! memory, fallbacks and fidelity (changed pixels a delta failed to send).
//! `cargo run --release -p glide-core --example delta_bench`

use glide_core::delta::{DeltaConfig, DeltaEncoder, DeltaMode, Encoded};
use glide_core::geometry::{visual_tokens, CoordMap};
use glide_core::imaging::encode_jpeg_adaptive;
use std::time::Instant;

const W: u32 = 1280;
const H: u32 = 720;

struct Canvas {
    px: Vec<u8>,
    seed: u32,
}

impl Canvas {
    fn new(bg: [u8; 3]) -> Self {
        let mut px = Vec::with_capacity((W * H * 3) as usize);
        for _ in 0..W * H {
            px.extend_from_slice(&bg);
        }
        Canvas { px, seed: 7 }
    }
    fn rnd(&mut self) -> u32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        self.seed
    }
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: [u8; 3]) {
        for yy in y.max(0)..(y + h).min(H as i32) {
            for xx in x.max(0)..(x + w).min(W as i32) {
                let i = ((yy as u32 * W + xx as u32) * 3) as usize;
                self.px[i..i + 3].copy_from_slice(&c);
            }
        }
    }
    /// Text-like strokes: rows of short dark dashes.
    fn text(&mut self, x: i32, y: i32, w: i32, lines: i32, seed: u32) {
        self.seed = seed.max(1);
        for l in 0..lines {
            let mut cx = x;
            let ly = y + l * 22;
            while cx < x + w {
                let word = 12 + (self.rnd() % 50) as i32;
                if cx + word > x + w {
                    break;
                }
                for k in 0..word / 6 {
                    let gh = 9 + (self.rnd() % 4) as i32;
                    self.rect(cx + k * 6, ly + 13 - gh, 4, gh, [40, 40, 44]);
                }
                cx += word + 7;
            }
        }
    }
    fn photo(&mut self, x: i32, y: i32, w: i32, h: i32, phase: u32) {
        for yy in y.max(0)..(y + h).min(H as i32) {
            for xx in x.max(0)..(x + w).min(W as i32) {
                let n = (self.rnd() % 24) as i32;
                let r = ((xx as u32 * 3 + phase * 11) % 256) as i32;
                let g = ((yy as u32 * 2 + phase * 7) % 256) as i32;
                let b = (((xx + yy) as u32 + phase * 5) % 256) as i32;
                let i = ((yy as u32 * W + xx as u32) * 3) as usize;
                self.px[i..i + 3].copy_from_slice(&[(r / 2 + n) as u8, (g / 2 + 60 + n) as u8, (180 - b / 3 + n).clamp(0, 255) as u8]);
            }
        }
    }
}

/// A browser-like page: tab bar, toolbar, sidebar, article text, an image.
fn page(scroll: i32, variant: u32) -> Canvas {
    let mut c = Canvas::new([246, 246, 247]);
    c.rect(0, 0, W as i32, 34, [222, 224, 228]);
    c.rect(0, 34, W as i32, 40, [250, 250, 251]);
    c.rect(120, 42, 700, 24, [236, 237, 240]);
    c.text(130, 46, 300, 1, 99 + variant);
    c.rect(0, 74, 230, H as i32 - 74, [240, 241, 244]);
    c.text(20, 96, 180, 18, 5 + variant);
    // Article content scrolls inside y >= 74.
    let mut art = Canvas::new([246, 246, 247]);
    art.text(270, 90 - scroll, 640, 40, 1234 + variant);
    art.photo(960, 110 - scroll, 280, 180, variant);
    for yy in 74..H {
        let s = ((yy * W + 230) * 3) as usize;
        let e = ((yy * W + W) * 3) as usize;
        c.px[s..e].copy_from_slice(&art.px[s..e]);
    }
    c
}

fn scenarios() -> Vec<(&'static str, Vec<Canvas>)> {
    let mut out = vec![];
    // 1. Typing into a search field, a few characters per step.
    out.push(("small change: typing", (0..8).map(|i| {
        let mut c = page(0, 0);
        c.rect(300, 300, 420, 34, [255, 255, 255]);
        c.text(310, 308, 30 + i * 40, 1, 777);
        c
    }).collect()));
    // 2. Hover tooltips appearing on different toolbar buttons.
    out.push(("small change: hover tooltip", (0..8).map(|i| {
        let mut c = page(0, 0);
        c.rect(860 + (i % 4) * 70, 76, 150, 28, [32, 32, 36]);
        c
    }).collect()));
    // 3. Scrolling an article.
    out.push(("scrolling", (0..8).map(|i| page(i * 90, 0)).collect()));
    // 4. Switching between different apps.
    out.push(("window switching", (0..8).map(|i| page(0, i % 3 * 17 + 1)).collect()));
    // 5. Video playing in a 640x360 player, rest static.
    out.push(("video playback", (0..8).map(|i| {
        let mut c = page(0, 0);
        c.photo(320, 200, 640, 360, i * 13 + 1);
        c
    }).collect()));
    // 6. Multi-step task: menu, dialog, typing, close, toast.
    let mut steps = vec![];
    steps.push(page(0, 0));
    let mut m = page(0, 0);
    m.rect(1040, 74, 220, 300, [252, 252, 252]);
    m.text(1056, 90, 190, 12, 31);
    steps.push(m);
    let mut d = page(0, 0);
    d.rect(390, 200, 500, 300, [255, 255, 255]);
    d.text(410, 220, 460, 4, 41);
    d.rect(410, 330, 460, 34, [244, 244, 246]);
    steps.push(d);
    for k in 1..4 {
        let mut d = page(0, 0);
        d.rect(390, 200, 500, 300, [255, 255, 255]);
        d.text(410, 220, 460, 4, 41);
        d.rect(410, 330, 460, 34, [244, 244, 246]);
        d.text(420, 338, k * 120, 1, 51);
        steps.push(d);
    }
    let mut t = page(0, 0);
    t.rect(980, 640, 280, 56, [32, 32, 36]);
    steps.push(t);
    out.push(("multi-step task", steps));
    out
}

struct Sent {
    b64_bytes: usize,
    tokens: u32,
}

fn b64len(n: usize) -> usize {
    n.div_ceil(3) * 4
}

fn main() {
    let map = CoordMap::identity(W, H);
    // Text part of every request (system prompt, tool schemas, conversation
    // text): approximated from the real request builder without images.
    let text_overhead = {
        let msgs = vec![serde_json::json!({"role":"user","content":[{"type":"text","text":"The user just said: \u{201C}open the settings and turn on dark mode\u{201D}"}]})];
        serde_json::to_vec(&glide_core::claude::build_request(&Default::default(), glide_core::prompts::SYSTEM, &msgs)).unwrap().len() + 1500
    };
    println!("SIMULATED benchmark (synthetic 1280x720 screens, no network, no model).");
    println!("Per-request upload = retained screenshots (max 3) + ~{} KB of text/tools JSON.\n", text_overhead / 1024);
    println!(
        "{:<28} {:<7} {:>6} {:>6} {:>9} {:>10} {:>10} {:>9} {:>8} {:>8} {:>8} {:>9}",
        "scenario", "mode", "full", "delta", "sent KB", "req KB avg", "img tok/rq", "enc ms", "1Mbps s", "5Mbps s", "20Mbps s", "missed %"
    );
    let mut totals: std::collections::BTreeMap<&str, (f64, f64, f64)> = Default::default();
    for (name, frames) in scenarios() {
        for mode in [DeltaMode::Off, DeltaMode::Masked, DeltaMode::Crop] {
            let mut enc = DeltaEncoder::new(DeltaConfig { mode, ..Default::default() });
            let mut ctx: Vec<Sent> = vec![];
            let (mut fulls, mut deltas, mut sent, mut req_bytes, mut req_tokens, mut enc_ms, mut max_missed) = (0, 0, 0usize, 0usize, 0u32, vec![], 0.0f64);
            let mut key: Option<Vec<u8>> = None;
            for (step, f) in frames.iter().enumerate() {
                let t0 = Instant::now();
                let e = enc.encode(f.px.clone(), W, H, map, step == 0);
                let new = match &e {
                    Encoded::Full { .. } => {
                        let (j, _) = encode_jpeg_adaptive(&f.px, W, H, 65, 40, 150_000);
                        fulls += 1;
                        key = Some(f.px.clone());
                        Some(Sent { b64_bytes: b64len(j.len()), tokens: visual_tokens(W, H) })
                    }
                    Encoded::Delta { jpeg, img_w, img_h, region, .. } => {
                        deltas += 1;
                        // Fidelity: pixels that differ from the keyframe but lie
                        // outside the sent region (masked: outside sent tiles is
                        // approximated by the region box).
                        if let Some(k) = &key {
                            let mut missed = 0u64;
                            let mut total = 0u64;
                            for y in 0..H {
                                for x in 0..W {
                                    let i = ((y * W + x) * 3) as usize;
                                    if k[i].abs_diff(f.px[i]) > 8 || k[i + 1].abs_diff(f.px[i + 1]) > 8 {
                                        total += 1;
                                        if x < region[0] || x >= region[2] || y < region[1] || y >= region[3] {
                                            missed += 1;
                                        }
                                    }
                                }
                            }
                            if total > 0 {
                                max_missed = max_missed.max(missed as f64 / total as f64 * 100.0);
                            }
                        }
                        Some(Sent { b64_bytes: b64len(jpeg.len()), tokens: visual_tokens(*img_w, *img_h) })
                    }
                    Encoded::Unchanged { .. } => None,
                };
                enc_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                if let Some(s) = new {
                    sent += s.b64_bytes;
                    ctx.push(s);
                    if ctx.len() > 3 {
                        ctx.remove(0);
                    }
                }
                if step > 0 {
                    req_bytes += text_overhead + ctx.iter().map(|s| s.b64_bytes).sum::<usize>();
                    req_tokens += ctx.iter().map(|s| s.tokens).sum::<u32>();
                }
            }
            let n = (frames.len() - 1) as f64;
            enc_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let avg_req = req_bytes as f64 / n;
            let up = |mbps: f64| avg_req * 8.0 / (mbps * 1e6);
            let label = match mode {
                DeltaMode::Off => "full",
                DeltaMode::Masked => "masked",
                DeltaMode::Crop => "crop",
            };
            println!(
                "{:<28} {:<7} {:>6} {:>6} {:>9.0} {:>10.0} {:>10.0} {:>9.1} {:>8.2} {:>8.2} {:>8.3} {:>9.2}",
                name,
                label,
                fulls,
                deltas,
                sent as f64 / 1024.0,
                avg_req / 1024.0,
                req_tokens as f64 / n,
                enc_ms[enc_ms.len() / 2],
                up(1.0),
                up(5.0),
                up(20.0),
                max_missed
            );
            let t = totals.entry(label).or_default();
            t.0 += avg_req;
            t.1 += req_tokens as f64 / n;
            t.2 += up(1.0);
        }
        println!();
    }
    println!("Averages across scenarios (per request):");
    let base = totals["full"];
    for (k, (b, tok, s1)) in &totals {
        println!(
            "  {k:<7} upload {:>6.0} KB ({:+.0}%)  image tokens {:>6.0} ({:+.0}%)  image cost ${:.6}  upload @1Mbps {:.2}s",
            b / 6.0 / 1024.0,
            (b / base.0 - 1.0) * 100.0,
            tok / 6.0,
            (tok / base.1 - 1.0) * 100.0,
            tok / 6.0 * 0.10 / 1e6,
            s1 / 6.0
        );
    }
    println!("\nMemory: delta mode keeps one keyframe at model resolution ({:.1} MB) plus a work buffer of the same size while encoding.", (W * H * 3) as f64 / 1048576.0);
}
