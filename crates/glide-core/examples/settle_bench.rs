//! Settle benchmark (0.5.5): each optimisation on its own and all together,
//! against 0.5.4, on 11 scripted desktop scenarios. SIMULATED: a fake
//! desktop on a virtual clock draws 160x90 thumbnails the way each scenario
//! reacts to actions; Glide's real agent loop (`run_task`, including its
//! chaining, pre-action probe, motion mask and OS-signal handling) runs
//! against it. No real Windows apps are involved.
//!
//!   cargo run --release -p glide-core --example settle_bench
//!
//! Accuracy: the screen Claude is shown after the batch must be the final
//! state (captured at or after the moment the UI finished reacting), and no
//! keystroke may be sent before the field it is meant for has focus.
//! Latency: time blocked waiting for the screen to settle.
//! CPU: thumbnails taken and OS-signal polls, with the per-sample processing
//! cost measured here and an assumed 3 ms per GDI thumbnail capture.

use glide_core::actions::Action;
use glide_core::agent::{run_task, AgentConfig, Confirmation, Desktop, Llm, LlmError, Phase, Shot, Sink};
use glide_core::cancel::{CancelToken, Generation};
use glide_core::context::Context;
use glide_core::geometry::{CoordMap, Rect};
use glide_core::metrics::stage;
use glide_core::perception::{THUMB_H, THUMB_W};
use glide_core::settle::{classify, AdaptiveSettler, MotionMask, SettleOpts, UiSignals};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const W: usize = THUMB_W as usize;
const H: usize = THUMB_H as usize;
const THUMB_COST_MS: u64 = 3; // assumed GDI HALFTONE capture time (and CPU)

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Click,
    Type,
    Key,
    Scroll,
    Open,
}

#[derive(Clone, Copy, Debug)]
struct Act {
    kind: Kind,
    start: u64,
    end: u64,
}

struct Scenario {
    name: &'static str,
    batch: fn() -> Vec<Value>,
    thumb: fn(u64, &[Act]) -> Vec<u8>,
    sig: fn(u64, &[Act]) -> UiSignals,
    /// When the UI has finished reacting (absolute ms).
    ready: fn(&[Act]) -> u64,
    /// Typing before this is lost (absolute ms), if focus moves.
    focus_ready: fn(&[Act]) -> u64,
}

// ---------------------------------------------------------------- drawing --

fn page() -> Vec<u8> {
    let mut s = vec![235u8; W * H];
    fill(&mut s, 0, 0, W, 8, 60); // top bar
    for (i, y) in [20usize, 34, 48, 62, 76].iter().enumerate() {
        fill(&mut s, 108, *y, 40 - i * 4, 3, 90); // text lines on the right
    }
    s
}
fn fill(s: &mut [u8], x: usize, y: usize, w: usize, h: usize, v: u8) {
    for yy in y..(y + h).min(H) {
        for xx in x..(x + w).min(W) {
            s[yy * W + xx] = v;
        }
    }
}
fn video(s: &mut [u8], x: usize, y: usize, w: usize, h: usize, t: u64) {
    let f = (t / 33) as usize;
    for yy in y..(y + h).min(H) {
        for xx in x..(x + w).min(W) {
            s[yy * W + xx] = ((((xx * 3 + yy * 5 + f * 11) % 37) * 6) + 15) as u8;
        }
    }
}
fn last(acts: &[Act], k: Kind) -> Option<Act> {
    acts.iter().rev().find(|a| a.kind == k).copied()
}
fn idle(_t: u64, _a: &[Act]) -> UiSignals {
    UiSignals { foreground: 1, focus: 10, ..Default::default() }
}
fn no_focus(_a: &[Act]) -> u64 {
    0
}
fn tu(id: &str, name: &str, input: Value) -> Value {
    json!({"type":"tool_use","id":id,"name":name,"toolset_name":"computer","input":input})
}

fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            name: "click a button (static page)",
            batch: || vec![tu("a", "left_click", json!({"coordinate":[640,360]}))],
            thumb: |t, a| {
                let mut s = page();
                if let Some(c) = last(a, Kind::Click) {
                    if t >= c.end + 40 {
                        fill(&mut s, 30, 40, 14 + ((t - c.end - 40).min(50) / 10) as usize, 6, 120);
                    }
                }
                s
            },
            sig: idle,
            ready: |a| last(a, Kind::Click).unwrap().end + 90,
            focus_ready: no_focus,
        },
        Scenario {
            name: "open a menu (160 ms animation)",
            batch: || vec![tu("a", "left_click", json!({"coordinate":[100,40]}))],
            thumb: |t, a| {
                let mut s = page();
                if let Some(c) = last(a, Kind::Click) {
                    if t >= c.end + 60 {
                        let h = (((t - c.end - 60).min(160)) * 40 / 160) as usize;
                        fill(&mut s, 10, 10, 34, h, 250);
                    }
                }
                s
            },
            sig: idle,
            ready: |a| last(a, Kind::Click).unwrap().end + 220,
            focus_ready: no_focus,
        },
        Scenario {
            name: "click search box, type, Enter (two-wave results)",
            batch: || vec![tu("a", "left_click", json!({"coordinate":[640,40]})), tu("b", "type", json!({"text":"weather paris"})), tu("c", "key", json!({"text":"Return"}))],
            thumb: |t, a| {
                let mut s = page();
                if let Some(k) = last(a, Kind::Type) {
                    let n = ((t.min(k.end + 20).saturating_sub(k.start)) / 8) as usize;
                    fill(&mut s, 40, 2, n.min(60), 4, 20); // typed text
                }
                if let Some(e) = last(a, Kind::Key) {
                    if t >= e.end + 150 {
                        s = vec![250; W * H];
                        fill(&mut s, 0, 0, W, 8, 60);
                    }
                    if t >= e.end + 400 {
                        fill(&mut s, 10, 14, 90, 20, 120);
                    }
                    if t >= e.end + 600 {
                        fill(&mut s, 10, 40, 90, 30, 100);
                    }
                }
                s
            },
            sig: idle,
            ready: |a| last(a, Kind::Key).unwrap().end + 600,
            focus_ready: |a| last(a, Kind::Click).map(|c| c.end).unwrap_or(0),
        },
        Scenario {
            name: "click Compose, then type (field focused after 250 ms)",
            batch: || vec![tu("a", "left_click", json!({"coordinate":[60,120]})), tu("b", "type", json!({"text":"hi sam"}))],
            thumb: |t, a| {
                let mut s = page();
                if let Some(c) = last(a, Kind::Click) {
                    if t >= c.end + 250 {
                        let h = (((t - c.end - 250).min(80)) * 50 / 80) as usize;
                        fill(&mut s, 90, 30, 66, h, 250);
                    }
                }
                if let Some(k) = last(a, Kind::Type) {
                    if t >= k.start {
                        let n = ((t.min(k.end + 20) - k.start) / 8) as usize;
                        fill(&mut s, 94, 36, n.min(50), 3, 30);
                    }
                }
                s
            },
            sig: |t, a| UiSignals { foreground: 1, focus: if last(a, Kind::Click).map(|c| t >= c.end + 250).unwrap_or(false) { 11 } else { 10 }, ..Default::default() },
            ready: |a| last(a, Kind::Type).map(|k| k.end + 20).unwrap_or(u64::MAX),
            focus_ready: |a| last(a, Kind::Click).map(|c| c.end + 250).unwrap_or(0),
        },
        Scenario {
            name: "click Like while a video plays",
            batch: || vec![tu("a", "left_click", json!({"coordinate":[300,600]}))],
            thumb: |t, a| {
                let mut s = page();
                video(&mut s, 10, 12, 90, 50, t);
                if let Some(c) = last(a, Kind::Click) {
                    if t >= c.end + 40 {
                        fill(&mut s, 12, 70, 10 + ((t - c.end - 40).min(40) / 8) as usize, 8, 30);
                    }
                }
                s
            },
            sig: idle,
            ready: |a| last(a, Kind::Click).unwrap().end + 80,
            focus_ready: no_focus,
        },
        Scenario {
            name: "click a link on a video page (navigates at 350 ms)",
            batch: || vec![tu("a", "left_click", json!({"coordinate":[900,300]}))],
            thumb: |t, a| {
                let c = last(a, Kind::Click);
                if let Some(c) = c.filter(|c| t >= c.end + 350) {
                    let mut s = vec![250u8; W * H];
                    fill(&mut s, 0, 0, W, 8, 60);
                    let h = (((t - c.end - 350).min(70)) * 60 / 70) as usize;
                    fill(&mut s, 10, 14, 120, h, 140);
                    return s;
                }
                let mut s = page();
                video(&mut s, 10, 12, 90, 50, t);
                s
            },
            sig: idle,
            ready: |a| last(a, Kind::Click).unwrap().end + 420,
            focus_ready: no_focus,
        },
        Scenario {
            name: "click play (the video starts)",
            batch: || vec![tu("a", "left_click", json!({"coordinate":[300,200]}))],
            thumb: |t, a| {
                let mut s = page();
                fill(&mut s, 10, 12, 90, 50, 40);
                if let Some(c) = last(a, Kind::Click).filter(|c| t >= c.end + 80) {
                    let _ = c;
                    video(&mut s, 10, 12, 90, 50, t);
                }
                s
            },
            sig: idle,
            ready: |a| last(a, Kind::Click).unwrap().end + 80,
            focus_ready: no_focus,
        },
        Scenario {
            name: "open Notepad (app takes 1.8 s to show)",
            batch: || vec![json!({"type":"tool_use","id":"a","name":"open","input":{"target":"notepad"}})],
            thumb: |t, a| {
                let mut s = page();
                if let Some(o) = last(a, Kind::Open).filter(|o| t >= o.end + 1800) {
                    let h = (((t - o.end - 1800).min(100)) * 70 / 100) as usize;
                    fill(&mut s, 20, 10, 120, h, 250);
                }
                s
            },
            sig: |t, a| {
                let up = last(a, Kind::Open).map(|o| t >= o.end + 1800);
                UiSignals { busy: up == Some(false), foreground: if up == Some(true) { 2 } else { 1 }, focus: 10, hung: false }
            },
            ready: |a| last(a, Kind::Open).unwrap().end + 1900,
            focus_ready: no_focus,
        },
        Scenario {
            name: "fullscreen video, press k (pauses)",
            batch: || vec![tu("a", "key", json!({"text":"k"}))],
            thumb: |t, a| {
                let mut s = vec![0u8; W * H];
                let paused_at = last(a, Kind::Key).map(|k| k.end + 60);
                video(&mut s, 0, 0, W, H, paused_at.map(|p| t.min(p)).unwrap_or(t));
                s
            },
            sig: idle,
            ready: |a| last(a, Kind::Key).unwrap().end + 60,
            focus_ready: no_focus,
        },
        Scenario {
            name: "fullscreen video plays on, click shows controls",
            batch: || vec![tu("a", "left_click", json!({"coordinate":[640,600]}))],
            thumb: |t, a| {
                let mut s = vec![0u8; W * H];
                video(&mut s, 0, 0, W, H, t);
                if last(a, Kind::Click).map(|c| t >= c.end + 50).unwrap_or(false) {
                    fill(&mut s, 0, 78, W, 12, 200);
                }
                s
            },
            sig: idle,
            ready: |a| last(a, Kind::Click).unwrap().end + 50,
            focus_ready: no_focus,
        },
        Scenario {
            name: "scroll a page (250 ms smooth scroll)",
            batch: || vec![tu("a", "scroll", json!({"coordinate":[640,360],"scroll_direction":"down","scroll_amount":5}))],
            thumb: |t, a| {
                let off = last(a, Kind::Scroll).map(|sc| (t.saturating_sub(sc.end)).min(250) as usize * 30 / 250).unwrap_or(0);
                let mut s = vec![235u8; W * H];
                for i in 0..12 {
                    let y = (i * 9 + 100usize).saturating_sub(off) % 120;
                    if y < H {
                        fill(&mut s, 10, y, 120 - (i % 4) * 15, 3, 70);
                    }
                }
                s
            },
            sig: idle,
            ready: |a| last(a, Kind::Scroll).unwrap().end + 250,
            focus_ready: no_focus,
        },
    ]
}

// ------------------------------------------------------------ simulation --

struct Sim<'a> {
    sc: &'a Scenario,
    clock: Rc<Cell<u64>>,
    acts: Vec<Act>,
    captures: Vec<u64>,
    thumbs: u32,
    sigs: u32,
    lost_input: bool,
}

impl Desktop for Sim<'_> {
    fn capture(&mut self) -> Result<Shot, String> {
        let t = self.clock.get();
        self.captures.push(t);
        Ok(Shot { b64: "S".into(), map: CoordMap::new(Rect::new(0, 0, 1280, 720), 1280, 720), thumb: (self.sc.thumb)(t, &self.acts), note: String::new(), bytes: 1, capture_ms: 0.0, encode_ms: 0.0, taken_ms: t, raw: None })
    }
    fn capture_region(&mut self, _r: Rect) -> Result<String, String> {
        Ok("Z".into())
    }
    fn thumbnail(&mut self) -> Result<Vec<u8>, String> {
        self.thumbs += 1;
        self.clock.set(self.clock.get() + THUMB_COST_MS);
        Ok((self.sc.thumb)(self.clock.get(), &self.acts))
    }
    fn perform(&mut self, a: &Action, _m: &CoordMap, _c: &CancelToken) -> Result<(), String> {
        let start = self.clock.get();
        let (kind, dur) = match a {
            Action::Type { text } => (Kind::Type, 8 * text.chars().count() as u64),
            Action::Key { .. } => (Kind::Key, 10),
            Action::Scroll { .. } => (Kind::Scroll, 15),
            _ => (Kind::Click, 15),
        };
        if kind == Kind::Type && start < (self.sc.focus_ready)(&self.acts) {
            self.lost_input = true;
        }
        self.clock.set(start + dur);
        self.acts.push(Act { kind, start, end: start + dur });
        Ok(())
    }
    fn cursor_pos(&mut self) -> (i32, i32) {
        (0, 0)
    }
    fn open(&mut self, _t: &str) -> Result<String, String> {
        let start = self.clock.get();
        self.clock.set(start + 30);
        self.acts.push(Act { kind: Kind::Open, start, end: start + 30 });
        Ok("Opened".into())
    }
    fn switch_window(&mut self, _t: &str) -> Result<String, String> {
        Ok(String::new())
    }
    fn list_windows(&mut self) -> Result<String, String> {
        Ok(String::new())
    }
    fn ui_signals(&mut self) -> Option<UiSignals> {
        self.sigs += 1;
        Some((self.sc.sig)(self.clock.get(), &self.acts))
    }
    fn now_ms(&self) -> u64 {
        self.clock.get()
    }
    fn sleep_ms(&self, ms: u64) {
        self.clock.set(self.clock.get() + ms);
    }
}

struct Script {
    turns: RefCell<Vec<String>>,
    clock: Rc<Cell<u64>>,
    calls: RefCell<Vec<u64>>,
}
impl Llm for Script {
    fn stream(&self, _b: &Value, _c: &CancelToken, on_chunk: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), LlmError> {
        // The model takes a while before answering (time to first token).
        self.clock.set(self.clock.get() + 800);
        self.calls.borrow_mut().push(self.clock.get());
        let t = self.turns.borrow_mut().remove(0);
        on_chunk(t.as_bytes());
        Ok(())
    }
}

fn sse(blocks: &[Value], stop: &str) -> String {
    let mut s = String::new();
    s += &format!("data: {}\n\n", json!({"type":"message_start","message":{"usage":{"input_tokens":1}}}));
    for (i, b) in blocks.iter().enumerate() {
        if b["type"] == "text" {
            s += &format!("data: {}\n\n", json!({"type":"content_block_start","index":i,"content_block":{"type":"text","text":""}}));
            s += &format!("data: {}\n\n", json!({"type":"content_block_delta","index":i,"delta":{"type":"text_delta","text":b["text"]}}));
        } else {
            let mut st = b.clone();
            st["input"] = json!({});
            s += &format!("data: {}\n\n", json!({"type":"content_block_start","index":i,"content_block":st}));
            s += &format!("data: {}\n\n", json!({"type":"content_block_delta","index":i,"delta":{"type":"input_json_delta","partial_json":b["input"].to_string()}}));
        }
        s += &format!("data: {}\n\n", json!({"type":"content_block_stop","index":i}));
    }
    s += &format!("data: {}\n\n", json!({"type":"message_delta","delta":{"stop_reason":stop},"usage":{"output_tokens":5}}));
    s += "data: {\"type\":\"message_stop\"}\n\n";
    s
}

#[derive(Default)]
struct Rec(RefCell<Vec<(String, f64)>>);
impl Sink for Rec {
    fn phase(&self, _p: Phase) {}
    fn text(&self, _d: &str) {}
    fn action(&self, _l: &str, _at: Option<(i32, i32)>) {}
    fn confirm(&self, _q: &str, _c: &CancelToken) -> Confirmation {
        Confirmation::Approved
    }
    fn metric(&self, s: &str, ms: f64) {
        self.0.borrow_mut().push((s.to_string(), ms));
    }
}

struct Run {
    correct: bool,
    lost_input: bool,
    blocked_ms: f64,
    after_last_ms: u64,
    thumbs: u32,
    sigs: u32,
}

fn run(sc: &Scenario, opts: SettleOpts, chain: bool) -> Run {
    let clock = Rc::new(Cell::new(10_000));
    let mut d = Sim { sc, clock: clock.clone(), acts: vec![], captures: vec![], thumbs: 0, sigs: 0, lost_input: false };
    let llm = Script { turns: RefCell::new(vec![sse(&(sc.batch)(), "tool_use"), sse(&[json!({"type":"text","text":"Done."})], "end_turn")]), clock: clock.clone(), calls: RefCell::new(vec![]) };
    let sink = Rec::default();
    let cfg = AgentConfig { settle: opts, chain_settle: chain, confirm_risky: false, ..Default::default() };
    run_task(&cfg, &mut Context::default(), &mut d, &llm, &sink, "go", None, &Generation::new().advance());
    // What Claude was shown after the batch: the last capture before the
    // second request (or, if the screen looked unchanged, the moment of that
    // check).
    let second = llm.calls.borrow().get(1).copied().unwrap_or(u64::MAX);
    let seen_at = d.captures.iter().copied().filter(|c| *c <= second).last().filter(|c| *c > d.acts.first().map(|a| a.start).unwrap_or(0)).unwrap_or(second);
    let ready = (sc.ready)(&d.acts);
    let blocked: f64 = sink.0.borrow().iter().filter(|(s, _)| s == stage::SETTLE_BLOCKING).map(|m| m.1).sum();
    let last_end = d.acts.last().map(|a| a.end).unwrap_or(0);
    let first_start = d.acts.first().map(|a| a.start).unwrap_or(0);
    let _ = last_end;
    Run { correct: seen_at >= ready && !d.lost_input, lost_input: d.lost_input, blocked_ms: blocked, after_last_ms: seen_at.saturating_sub(first_start), thumbs: d.thumbs, sigs: d.sigs }
}

/// Real CPU time of one settle sample's processing (diff + state machine).
fn per_sample_us(opts: SettleOpts) -> f64 {
    let mut a = page();
    video(&mut a, 10, 12, 90, 50, 0);
    let frames: Vec<Vec<u8>> = (0..200)
        .map(|i| {
            let mut s = a.clone();
            video(&mut s, 10, 12, 90, 50, i * 33);
            s
        })
        .collect();
    let mask = MotionMask::from_frames(&[&frames[0][..], &frames[1][..]]);
    let t0 = std::time::Instant::now();
    let n = 20_000u64;
    for i in 0..n {
        let mut s = AdaptiveSettler::new(glide_core::perception::SettleConfig::FAST, opts, 0, Some(frames[0].clone()), Some(mask.clone()), None);
        std::hint::black_box(s.feed(25, &frames[(i % 199 + 1) as usize], Some(UiSignals::default())));
    }
    let total = t0.elapsed().as_secs_f64() * 1e6 / n as f64;
    // The settler construction is included; classify alone for reference:
    let t1 = std::time::Instant::now();
    for i in 0..n {
        std::hint::black_box(classify(&frames[(i % 199) as usize], &frames[(i % 199 + 1) as usize], Some(&mask)));
    }
    let _ = t1;
    total
}

fn main() {
    let arms: [(&str, SettleOpts, bool); 6] = [
        ("0.5.4", SettleOpts::NONE, false),
        ("+ motion mask", SettleOpts { motion_mask: true, ..SettleOpts::NONE }, false),
        ("+ chained keys", SettleOpts::NONE, true),
        ("+ OS signals", SettleOpts { os_signals: true, ..SettleOpts::NONE }, false),
        ("+ 25 ms sampling", SettleOpts { fast_sampling: true, ..SettleOpts::NONE }, false),
        ("0.5.5 (all)", SettleOpts::ALL, true),
    ];
    let scs = scenarios();
    println!("SIMULATED: Glide's real agent loop on a scripted desktop ({} scenarios).", scs.len());
    println!("Per-sample processing measured here; thumbnail capture assumed {THUMB_COST_MS} ms CPU each.\n");
    let mut table: Vec<Vec<Run>> = vec![];
    for (_, o, c) in &arms {
        table.push(scs.iter().map(|sc| run(sc, *o, *c)).collect());
    }
    // Per scenario: wait after the last action until Claude's screen, by arm.
    print!("{:<55}", "first action -> screen Claude sees (ms)");
    for (n, ..) in &arms {
        print!("{n:>17}");
    }
    println!();
    for (i, sc) in scs.iter().enumerate() {
        print!("{:<55}", sc.name);
        for r in &table {
            let x = &r[i];
            print!("{:>17}", format!("{}{}", x.after_last_ms, if x.correct { "" } else if x.lost_input { " LOST" } else { " WRONG" }));
        }
        println!();
    }
    println!("\nsummary per arm (over the scenarios)");
    println!("{:<18} {:>9} {:>14} {:>14} {:>12} {:>10} {:>14}", "arm", "accurate", "wait p50 (ms)", "wait p95 (ms)", "blocked sum", "thumbs", "est. CPU (ms)");
    for ((name, o, _), r) in arms.iter().zip(&table) {
        let mut waits: Vec<u64> = r.iter().map(|x| x.after_last_ms).collect();
        waits.sort();
        let p = |q: f64| waits[((waits.len() - 1) as f64 * q).round() as usize];
        let ok = r.iter().filter(|x| x.correct).count();
        let thumbs: u32 = r.iter().map(|x| x.thumbs).sum();
        let sigs: u32 = r.iter().map(|x| x.sigs).sum();
        let blocked: f64 = r.iter().map(|x| x.blocked_ms).sum();
        let cpu = thumbs as f64 * (THUMB_COST_MS as f64 + per_sample_us(*o) / 1000.0) + sigs as f64 * 0.01;
        println!("{:<18} {:>6}/{:<2} {:>14} {:>14} {:>12.0} {:>10} {:>14.0}", name, ok, r.len(), p(0.5), p(0.95), blocked, thumbs, cpu);
    }
    println!("\nper-sample processing (measured): 0.5.4 {:.1} us, 0.5.5 {:.1} us", per_sample_us(SettleOpts::NONE), per_sample_us(SettleOpts::ALL));
}
