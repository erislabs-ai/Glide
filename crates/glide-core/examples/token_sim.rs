//! Offline token and cost simulation for optimisations #3 (cache-stable
//! screenshot trimming) and #5 (compact history). SIMULATED, not measured:
//! no API calls are made. Requests are built by Glide's real `Context`
//! (the code that trims screenshots and writes history), and a model of the
//! prompt cache prices them:
//!
//! * a cache entry is written at each breakpoint Glide sets (end of the
//!   tools+system prefix, end of the newest user turn) and lives 5 minutes
//!   from its last use;
//! * a request reads the longest earlier entry that is an exact prefix of
//!   it, looking back at most 20 blocks from its breakpoint (the documented
//!   lookback), else the system-prefix entry;
//! * everything between the read point and the last breakpoint is written.
//!
//! Assumptions (same for every arm, so they shift absolute numbers, not the
//! comparison): tools+system prefix 5,800 tokens; a 1024x576 screenshot 786
//! tokens (w*h/750); text 4 characters per token; 80 output tokens per
//! request; steps per interaction and gaps between interactions drawn from
//! the distributions below.
//!
//!   cargo run --release -p glide-core --example token_sim

use glide_core::claude::{image_block_jpeg, tool_result, Usage};
use glide_core::context::{Context, Exchange};
use glide_core::cost::Pricing;
use serde_json::{json, Value};
use std::collections::HashMap;

const PREFIX_TOKENS: u64 = 5_800;
const IMAGE_TOKENS: u64 = 786;
const OUTPUT_TOKENS: u64 = 80;
const TTL_S: f64 = 300.0;
const LOOKBACK: usize = 20;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn pick(&mut self, weights: &[(u32, f64)]) -> u32 {
        let r = self.next() * weights.iter().map(|w| w.1).sum::<f64>();
        let mut acc = 0.0;
        for (v, w) in weights {
            acc += w;
            if r < acc {
                return *v;
            }
        }
        weights.last().unwrap().0
    }
}

/// Flatten a request into blocks: (identity hash so far, tokens).
fn blocks(messages: &[Value]) -> Vec<(u64, u64)> {
    use std::hash::{Hash, Hasher};
    let mut out = vec![];
    let mut h = std::collections::hash_map::DefaultHasher::new();
    "PREFIX".hash(&mut h);
    out.push((h.finish(), PREFIX_TOKENS));
    for m in messages {
        m["role"].as_str().unwrap_or("").hash(&mut h);
        for b in m["content"].as_array().cloned().unwrap_or_default() {
            let mut b = b.clone();
            if let Some(o) = b.as_object_mut() {
                o.remove("cache_control");
            }
            let s = b.to_string();
            s.hash(&mut h);
            out.push((h.finish(), tokens(&b)));
        }
    }
    out
}

fn tokens(b: &Value) -> u64 {
    match b["type"].as_str() {
        Some("image") => IMAGE_TOKENS,
        Some("tool_result") => b["content"].as_array().map(|c| c.iter().map(tokens).sum::<u64>()).unwrap_or(0) + 10,
        Some("text") => (b["text"].as_str().unwrap_or("").len() as u64).div_ceil(4),
        _ => (b.to_string().len() as u64).div_ceil(4),
    }
}

#[derive(Default)]
struct Cache {
    entries: HashMap<u64, f64>, // prefix identity -> last used (s)
}

impl Cache {
    fn request(&mut self, now: f64, bl: &[(u64, u64)]) -> Usage {
        self.entries.retain(|_, t| now - *t < TTL_S);
        let end = bl.len();
        // Longest cached prefix: positions within the lookback, or the system prefix.
        let mut hit = 0usize;
        for p in (end.saturating_sub(LOOKBACK).max(1)..=end).rev() {
            if self.entries.contains_key(&bl[p - 1].0) {
                hit = p;
                break;
            }
        }
        if hit == 0 && self.entries.contains_key(&bl[0].0) {
            hit = 1;
        }
        let tok = |a: usize, b: usize| bl[a..b].iter().map(|x| x.1).sum::<u64>();
        let u = Usage { input_tokens: 0, output_tokens: OUTPUT_TOKENS, cache_read_input_tokens: tok(0, hit), cache_creation_input_tokens: tok(hit, end), ..Default::default() };
        // Entries at both breakpoints are written or refreshed.
        if hit > 0 {
            self.entries.insert(bl[hit - 1].0, now);
        }
        self.entries.insert(bl[0].0, now);
        self.entries.insert(bl[end - 1].0, now);
        u
    }
}

struct Arm {
    name: &'static str,
    rolling: bool,
    max_screens: usize,
    compact: bool,
}

fn utterance(r: &mut Rng) -> String {
    const U: &[&str] = &[
        "Open YouTube and play the newest video from The Weeknd",
        "Write an email to Sam saying I'll be ten minutes late to the meeting",
        "Search for cheap flights from London to Paris next Friday",
        "What's on my screen right now?",
        "Open Notepad and type a shopping list with eggs milk and bread",
        "Turn the volume down a bit",
        "Find the settings for dark mode and turn it on",
        "Summarise this article for me in two sentences",
    ];
    U[(r.next() * U.len() as f64) as usize % U.len()].to_string()
}

fn simulate(arm: &Arm, n: usize) -> Vec<(u64, u64, f64, u32)> {
    let mut r = Rng(42);
    let price = Pricing::default();
    let mut cache = Cache::default();
    let mut history = std::collections::VecDeque::<Exchange>::new();
    let mut now = 0.0f64;
    let mut out = vec![];
    for i in 0..n {
        // Gap since the previous interaction: half within the 5-minute TTL.
        now += r.pick(&[(10, 0.2), (60, 0.2), (180, 0.1), (400, 0.2), (1800, 0.3)]) as f64;
        let steps = r.pick(&[(1, 0.30), (2, 0.25), (3, 0.15), (4, 0.10), (5, 0.07), (7, 0.08), (11, 0.05)]);
        let mut c = Context::default();
        c.rolling_trim = arm.rolling;
        c.max_screens = arm.max_screens;
        c.trim_to = 2;
        c.compact_history = arm.compact;
        c.history = history.clone();
        let u = utterance(&mut r);
        c.begin(&u, Some((format!("IMG{i}-0"), "1024x576".into())));
        let mut total = Usage::default();
        for s in 1..=steps {
            let msgs = c.request_messages();
            let usage = cache.request(now, &blocks(&msgs));
            total.add(&usage);
            now += 2.5;
            if s == steps {
                break;
            }
            let id = format!("t{i}-{s}");
            c.push_assistant(json!({"role":"assistant","content":[{"type":"text","text":"Clicking the search box."},{"type":"tool_use","id":id,"name":"left_click","toolset_name":"computer","input":{"coordinate":[512,88]}}]}), "Clicking the search box.");
            c.record_action(format!("click step {s}"));
            let content = if r.next() < 0.85 { json!([image_block_jpeg(format!("IMG{i}-{s}"))]) } else { json!([{"type":"text","text":"Typed 24 characters."}]) };
            c.push_results(vec![tool_result(&id, Some("computer"), content, false)]);
            now += 1.0;
        }
        history.push_back(Exchange { user: u, actions: (1..steps).map(|s| format!("click step {s}")).collect(), reply: "Done, it's playing now.".into(), ..Default::default() });
        while history.len() > 6 {
            history.pop_front();
        }
        let all = total.input_tokens + total.cache_creation_input_tokens + total.cache_read_input_tokens;
        out.push((all, total.input_tokens + total.cache_creation_input_tokens, price.llm(&total), steps));
    }
    out
}

fn pct<T: Copy + PartialOrd>(v: &[T], p: f64) -> T {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    s[((s.len() - 1) as f64 * p).round() as usize]
}

fn main() {
    let arms = [
        Arm { name: "0.5.3 (rolling trim, 3 screens, full history)", rolling: true, max_screens: 3, compact: false },
        Arm { name: "#3 only (trim 5 -> 2 in one go)", rolling: false, max_screens: 5, compact: false },
        Arm { name: "#5 only (compact history)", rolling: true, max_screens: 3, compact: true },
        Arm { name: "0.5.4 (#3 + #5)", rolling: false, max_screens: 5, compact: true },
    ];
    let n = 5000;
    println!("SIMULATED, {n} interactions per arm (same workload in each)");
    println!("{:<48} {:>17} {:>19} {:>21} {:>10}", "arm", "input tok p50/p95", "uncached+write p50/p95", "cost p50/p95 (µ$)", "mean µ$");
    for a in &arms {
        let r = simulate(a, n);
        let all: Vec<u64> = r.iter().map(|x| x.0).collect();
        let wr: Vec<u64> = r.iter().map(|x| x.1).collect();
        let cost: Vec<f64> = r.iter().map(|x| x.2 * 1e6).collect();
        let mean = cost.iter().sum::<f64>() / cost.len() as f64;
        println!(
            "{:<48} {:>8}/{:<8} {:>9}/{:<9} {:>10.0}/{:<10.0} {:>10.0}",
            a.name,
            pct(&all, 0.5),
            pct(&all, 0.95),
            pct(&wr, 0.5),
            pct(&wr, 0.95),
            pct(&cost, 0.5),
            pct(&cost, 0.95),
            mean
        );
    }
    let steps: Vec<u32> = simulate(&arms[0], n).iter().map(|x| x.3).collect();
    println!("requests per interaction: mean {:.2}, p50 {}, p95 {}", steps.iter().sum::<u32>() as f64 / n as f64, pct(&steps, 0.5), pct(&steps, 0.95));
}
