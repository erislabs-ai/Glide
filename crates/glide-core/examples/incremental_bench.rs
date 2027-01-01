//! SIMULATED comparison: standard pipeline vs incremental intent execution.
//! The incremental side runs the real Stabilizer + Planner on the labelled
//! corpus with streamed word timings; both sides then use the same stated
//! timing assumptions for ASR, endpointing, the model and actions.
//! `cargo run --release -p glide-core --example incremental_bench`

use glide_core::incremental::{simulate, Cmd, IncConfig, OpState};
use glide_core::incremental_corpus::CORPUS;
use std::collections::BTreeMap;

// ---- Timing assumptions (ms). Not measurements. ----
const MS_PER_WORD: u64 = 330; // ~180 wpm conversational speech
const ASR_LAG: u64 = 250; // interim words appear this long after being spoken
const ENDPOINT: u64 = 800; // local VAD silence before "end of utterance"
const FINALIZE: u64 = 150; // Deepgram Finalize round trip
const MODEL_TTFT: u64 = 800; // Claude Haiku time to first token (assumed)
const TOOL_BLOCK: u64 = 200; // until the first tool call block is complete
const ACTION: u64 = 300; // open/switch execution
const SETTLE: u64 = 300; // UI settle before the follow-up screenshot
const CONFIRM_REQ: u64 = 1200; // follow-up request until the spoken reply starts
const LOCAL_SPEECH: u64 = 300; // TTS first audio for a locally built reply

// ---- Token assumptions per request (Haiku 5.5 rates). ----
const PREFIX_CACHED: u64 = 1500; // tools + system, cache read
const SCREEN: u64 = 1196; // one 1280x720 screenshot
const TEXT: u64 = 150;
const NOTE: u64 = 60;

fn cost(input: u64, cached: u64, output: u64) -> f64 {
    (input as f64 * 0.10 + cached as f64 * 0.01 + output as f64 * 0.50) / 1e6
}

#[derive(Default)]
struct Agg {
    n: u32,
    first_std: Vec<f64>,
    first_inc: Vec<f64>,
    total_std: Vec<f64>,
    total_inc: Vec<f64>,
    req_std: u32,
    req_inc: u32,
    cost_std: f64,
    cost_inc: f64,
    correct: u32,
    unsafe_spec: u32,
    undos: u32,
    wasted: u32,
}

fn p50(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn main() {
    println!("SIMULATED: incremental intents vs standard pipeline ({} labelled utterances).", CORPUS.len());
    println!("Engine decisions are real (Stabilizer + Planner); all timings below the engine are assumptions:");
    println!("  speech {MS_PER_WORD} ms/word, ASR lag {ASR_LAG}, endpoint {ENDPOINT}, finalize {FINALIZE}, model TTFT {MODEL_TTFT} (+{TOOL_BLOCK} to first tool call), action {ACTION}, settle {SETTLE}, follow-up reply {CONFIRM_REQ}.\n");
    println!("{:<52} {:>10} {:>10} {:>9} {:>9} {:>5} {:>5} {:>7} {:>6}", "utterance", "1st ok std", "1st ok inc", "total std", "total inc", "req s", "req i", "correct", "undone");
    let mut by_cat: BTreeMap<&str, Agg> = BTreeMap::new();
    let mut all = Agg::default();
    for case in CORPUS {
        let (p, log, r, speech_end) = simulate(case.text, MS_PER_WORD, IncConfig::default());
        let n_words = case.text.split_whitespace().filter(|w| *w != "|").count();
        let final_at = speech_end + ENDPOINT + FINALIZE; // relative to speech start
        let n_expect = case.expect.len() as u64;

        // Standard pipeline: one model turn acts, one follow-up confirms.
        let does_something = !case.expect.is_empty() || case.residual;
        let (first_std, total_std, req_std, cost_std) = if !does_something {
            // e.g. "open word | scratch that": the model still gets called.
            (None, final_at + MODEL_TTFT + 400, 1, cost(SCREEN + TEXT, PREFIX_CACHED, 30))
        } else if case.residual && case.expect.is_empty() {
            // Pure model work (questions, sensitive tasks): identical in both.
            (Some(final_at + MODEL_TTFT + TOOL_BLOCK), final_at + MODEL_TTFT + TOOL_BLOCK + ACTION + SETTLE + CONFIRM_REQ, 2, cost(SCREEN + TEXT, PREFIX_CACHED, 60) + cost(2 * SCREEN + TEXT, PREFIX_CACHED, 30))
        } else {
            let first = final_at + MODEL_TTFT + TOOL_BLOCK;
            let extra = if case.residual { ACTION + SETTLE + MODEL_TTFT + TOOL_BLOCK } else { 0 };
            (Some(first), first + n_expect * ACTION + SETTLE + extra + CONFIRM_REQ, 2 + case.residual as u32, cost(SCREEN + TEXT, PREFIX_CACHED, 60) + cost(2 * SCREEN + TEXT, PREFIX_CACHED, 30) * (1 + case.residual as u32) as f64)
        };

        // Incremental pipeline.
        let executes: Vec<u64> = log.iter().filter_map(|(t, c)| if matches!(c, Cmd::Execute { .. }) { Some(*t) } else { None }).collect();
        // First action that the user actually wanted (not one later undone).
        let kept: Vec<u32> = p.ops.iter().filter(|o| matches!(o.state, OpState::Done | OpState::Running)).map(|o| o.id).collect();
        let first_spec = log.iter().find_map(|(t, c)| match c {
            Cmd::Execute { id, .. } if kept.contains(id) => Some(t + ASR_LAG),
            _ => None,
        });
        let last_exec_end = executes.last().map(|t| t + ASR_LAG + ACTION).unwrap_or(0);
        let undos = log.iter().filter(|(_, c)| matches!(c, Cmd::Undo { .. })).count() as u32;
        let wasted = p.ops.iter().filter(|o| o.state == OpState::Undone).count() as u32;
        let active: Vec<String> = p.ops.iter().filter(|o| matches!(o.state, OpState::Done | OpState::Running | OpState::Held { .. })).map(|o| o.intent.name().to_string()).collect();
        let correct = active == case.expect.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let unsafe_spec = case.sensitive && !executes.is_empty();
        let (first_inc, total_inc, req_inc, cost_inc) = if r.fully_handled {
            (first_spec, final_at.max(last_exec_end) + LOCAL_SPEECH, 0, 0.0)
        } else if executes.is_empty() {
            (first_std, total_std, req_std, cost_std + if r.note.is_empty() { 0.0 } else { cost(NOTE, 0, 0) })
        } else {
            // Model handles only the rest, starting once speculative actions landed.
            let start = final_at.max(last_exec_end);
            let first = first_spec.min(Some(start + MODEL_TTFT + TOOL_BLOCK));
            (first, start + MODEL_TTFT + TOOL_BLOCK + ACTION + SETTLE + CONFIRM_REQ, 2, cost(SCREEN + TEXT + NOTE, PREFIX_CACHED, 60) + cost(2 * SCREEN + TEXT + NOTE, PREFIX_CACHED, 30))
        };
        let rel = |t: Option<u64>| t.map(|t| t as f64 - speech_end as f64);
        let fmt = |v: Option<f64>| v.map(|x| format!("{:+.0}", x)).unwrap_or_else(|| "-".into());
        println!(
            "{:<52} {:>10} {:>10} {:>9.0} {:>9.0} {:>5} {:>5} {:>7} {:>6}",
            glide_core::actions::truncate(case.text, 50),
            fmt(rel(first_std)),
            fmt(rel(first_inc)),
            total_std as f64 - speech_end as f64,
            total_inc as f64 - speech_end as f64,
            req_std,
            req_inc,
            if unsafe_spec { "UNSAFE" } else if correct { "yes" } else { "NO" },
            wasted
        );
        let _ = n_words;
        for agg in [by_cat.entry(case.category).or_default(), &mut all] {
            agg.n += 1;
            if let (Some(a), Some(b)) = (rel(first_std), rel(first_inc)) {
                agg.first_std.push(a);
                agg.first_inc.push(b);
            }
            agg.total_std.push(total_std as f64 - speech_end as f64);
            agg.total_inc.push(total_inc as f64 - speech_end as f64);
            agg.req_std += req_std;
            agg.req_inc += req_inc;
            agg.cost_std += cost_std;
            agg.cost_inc += cost_inc;
            agg.correct += correct as u32;
            agg.unsafe_spec += unsafe_spec as u32;
            agg.undos += undos;
            agg.wasted += wasted;
        }
    }
    println!("\nBy category (times relative to the end of speech; negative = before the user finished):");
    println!("{:<20} {:>3} {:>12} {:>12} {:>11} {:>11} {:>7} {:>7} {:>10} {:>10} {:>7} {:>6} {:>6}", "category", "n", "1st ok std", "1st ok inc", "total std", "total inc", "req std", "req inc", "cost std", "cost inc", "correct", "undos", "unsafe");
    let mut rows: Vec<(String, Agg)> = by_cat.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    rows.push(("ALL".into(), all));
    for (k, mut a) in rows {
        println!(
            "{:<20} {:>3} {:>12.0} {:>12.0} {:>11.0} {:>11.0} {:>7} {:>7} {:>10.5} {:>10.5} {:>4}/{:<2} {:>6} {:>6}",
            k,
            a.n,
            p50(&mut a.first_std),
            p50(&mut a.first_inc),
            p50(&mut a.total_std),
            p50(&mut a.total_inc),
            a.req_std,
            a.req_inc,
            a.cost_std,
            a.cost_inc,
            a.correct,
            a.n,
            a.undos,
            a.unsafe_spec
        );
    }
}
