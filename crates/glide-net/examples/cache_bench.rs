//! Cache pre-warm benchmark (optimisation #2), run with your own key:
//!
//!   ANTHROPIC_API_KEY=... cargo run --release -p glide-net --example cache_bench -- [trials]
//!
//! Uses Glide's real tools, system prompt, model, effort and thinking
//! settings. Each trial puts a random nonce at the start of the system
//! prompt, so it starts from a guaranteed-cold cache and trials never share
//! entries. Four arms per trial:
//!
//! * cold:      one real request on a cold cache (today, after 5+ min idle)
//! * prewarmed: `max_tokens: 0` warm-up, then the real request
//! * warm:      a real request right after another one (the cache is warm)
//! * race:      warm-up and real request sent 150 ms apart, as when the user
//!              speaks briefly; shows whether both write the cache
//!
//! Prints p50/p95 time to first token, the usage the API reports for each
//! request, and the cost computed from that usage with Glide's price table,
//! so the price table can be checked against the console's billing.
//! Costs roughly 4 x trials x $0.0008 (10 trials: about 3 cents).

use glide_core::agent::Llm;
use glide_core::cancel::CancelToken;
use glide_core::claude::{build_request, warm_request, RequestOpts, Usage};
use glide_core::config::Config;
use glide_core::cost::Pricing;
use glide_net::claude::ClaudeClient;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

struct Run {
    ttft_ms: f64,
    usage: Usage,
}

fn real(client: &ClaudeClient, opts: &RequestOpts, system: &str) -> Result<Run, String> {
    let body = build_request(opts, system, &[json!({"role":"user","content":[{"type":"text","text":"Reply with the single word OK. Do not use tools."}]})]);
    let t0 = Instant::now();
    let mut first: Option<f64> = None;
    let mut buf = Vec::new();
    client
        .stream(&body, &CancelToken::never(), &mut |b| {
            buf.extend_from_slice(b);
            if first.is_none() && String::from_utf8_lossy(&buf).contains("content_block_start") {
                first = Some(t0.elapsed().as_secs_f64() * 1000.0);
            }
            true
        })
        .map_err(|e| format!("{e:?}"))?;
    let mut usage = Usage::default();
    for line in String::from_utf8_lossy(&buf).lines() {
        let Some(d) = line.strip_prefix("data: ") else { continue };
        let Ok(v) = serde_json::from_str::<Value>(d) else { continue };
        match v["type"].as_str() {
            Some("message_start") => usage = Usage::from_json(&v["message"]["usage"]),
            Some("message_delta") => usage.output_tokens = v["usage"]["output_tokens"].as_u64().unwrap_or(usage.output_tokens),
            _ => {}
        }
    }
    Ok(Run { ttft_ms: first.unwrap_or(f64::NAN), usage })
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if v.is_empty() {
        return f64::NAN;
    }
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn main() {
    let key = std::env::var("ANTHROPIC_API_KEY").unwrap_or_default();
    if key.is_empty() {
        eprintln!("Set ANTHROPIC_API_KEY (it is read from the environment only, never stored).");
        std::process::exit(2);
    }
    let trials: usize = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(10);
    let cfg = Config::default();
    let client = ClaudeClient::new(cfg.messages_url(), key);
    let opts = RequestOpts { model: cfg.model.clone(), max_tokens: 64, effort: cfg.effort.clone(), disable_thinking: true, cache_messages: true, web: false };
    let base_system = glide_core::prompts::system_for(cfg.reply_style, cfg.permission_mode);
    let price = Pricing::default();
    println!("model {} effort {}, {trials} trials per arm", opts.model, opts.effort);

    let arms = ["cold", "prewarmed", "warm", "race"];
    let mut ttft: Vec<Vec<f64>> = vec![vec![]; 4];
    let mut cost: Vec<f64> = vec![0.0; 4];
    let mut usage: Vec<Usage> = vec![Usage::default(); 4];
    let mut warm_ms = vec![];
    let nonce = || format!("[run {:x}]\n", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
    for t in 0..trials {
        // cold
        let sys = format!("{}{base_system}", nonce());
        match real(&client, &opts, &sys) {
            Ok(r) => {
                ttft[0].push(r.ttft_ms);
                cost[0] += price.llm(&r.usage);
                usage[0].add(&r.usage);
            }
            Err(e) => eprintln!("cold {t}: {e}"),
        }
        // prewarmed
        let sys = format!("{}{base_system}", nonce());
        let w0 = Instant::now();
        match client.send_once(&warm_request(&opts, &sys)) {
            Ok(u) => {
                warm_ms.push(w0.elapsed().as_secs_f64() * 1000.0);
                cost[1] += price.llm(&u);
                usage[1].add(&u);
            }
            Err(e) => eprintln!("warm-up {t}: {e}"),
        }
        match real(&client, &opts, &sys) {
            Ok(r) => {
                ttft[1].push(r.ttft_ms);
                cost[1] += price.llm(&r.usage);
                usage[1].add(&r.usage);
            }
            Err(e) => eprintln!("prewarmed {t}: {e}"),
        }
        // warm: second of two back-to-back requests
        let sys = format!("{}{base_system}", nonce());
        let _ = real(&client, &opts, &sys);
        match real(&client, &opts, &sys) {
            Ok(r) => {
                ttft[2].push(r.ttft_ms);
                cost[2] += price.llm(&r.usage);
                usage[2].add(&r.usage);
            }
            Err(e) => eprintln!("warm {t}: {e}"),
        }
        // race: warm-up in flight when the real request starts
        let sys = format!("{}{base_system}", nonce());
        let body = warm_request(&opts, &sys);
        let c2 = ClaudeClient::new(client.url.clone(), client.api_key.clone());
        let h = std::thread::spawn(move || c2.send_once(&body));
        std::thread::sleep(Duration::from_millis(150));
        match real(&client, &opts, &sys) {
            Ok(r) => {
                ttft[3].push(r.ttft_ms);
                cost[3] += price.llm(&r.usage);
                usage[3].add(&r.usage);
            }
            Err(e) => eprintln!("race {t}: {e}"),
        }
        if let Ok(Ok(u)) = h.join() {
            cost[3] += price.llm(&u);
            usage[3].add(&u);
        }
        eprint!(".");
    }
    eprintln!();
    println!("{:<10} {:>9} {:>9} {:>9} {:>9} {:>9} {:>11}", "arm", "ttft p50", "ttft p95", "uncached", "written", "read", "cost/trial");
    for i in 0..4 {
        let n = trials.max(1) as u64;
        println!(
            "{:<10} {:>7.0}ms {:>7.0}ms {:>9} {:>9} {:>9} {:>10.6}$",
            arms[i],
            pct(&mut ttft[i].clone(), 0.5),
            pct(&mut ttft[i].clone(), 0.95),
            usage[i].input_tokens / n,
            usage[i].cache_creation_input_tokens / n,
            usage[i].cache_read_input_tokens / n,
            cost[i] / trials.max(1) as f64
        );
    }
    println!("warm-up request itself: p50 {:.0} ms, p95 {:.0} ms", pct(&mut warm_ms.clone(), 0.5), pct(&mut warm_ms, 0.95));
    println!("Tokens are per trial (both requests for prewarmed/race). Cost uses Glide's price table:");
    println!("  input ${}/MTok, output ${}/MTok, cache read x{}, cache write x{}", price.input_per_mtok, price.output_per_mtok, price.cache_read_mult, price.cache_write_mult);
    println!("Adopt pre-warming only if prewarmed beats cold on TTFT by more than its extra cost is worth to you,");
    println!("and race shows no double write (written about equal to prewarmed).");
}
