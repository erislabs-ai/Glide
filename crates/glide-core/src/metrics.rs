//! Per-stage latency instrumentation with p50/p95 summaries.
//!
//! Every stage of the pipeline records a duration here; the app appends each
//! interaction to a local JSONL file (no audio, no screenshots, no transcript
//! text) so real-hardware numbers can be reported with `glide --report`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Mutex;

pub mod stage {
    pub const VAD_FRAME: &str = "vad_frame";
    pub const SPEECH_TO_STT_OPEN: &str = "stt_connect";
    pub const STT_FINAL: &str = "stt_final_after_speech_end";
    pub const CAPTURE: &str = "screen_capture";
    pub const ENCODE: &str = "screenshot_encode";
    pub const THUMB: &str = "thumbnail";
    pub const LLM_TTFT: &str = "model_ttft";
    pub const LLM_TOTAL: &str = "model_request_total";
    pub const ACTION: &str = "action_exec";
    pub const SETTLE: &str = "ui_settle";
    pub const TTS_FIRST_AUDIO: &str = "tts_first_audio";
    pub const FIRST_FEEDBACK: &str = "first_feedback";
    pub const END_TO_FIRST_AUDIO: &str = "speech_end_to_first_audio";
    pub const BARGE_IN_STOP: &str = "barge_in_to_silence";
    pub const HUD_RENDER: &str = "hud_render";
    pub const INTERACTION: &str = "interaction_total";
    /// From the last voiced audio frame to the final transcript: speech
    /// finalisation latency, comparable across STT engines.
    pub const FINAL_AFTER_VOICE: &str = "stt_final_after_last_voice";
    /// Time to first token of the first model request in an interaction.
    pub const FIRST_TTFT: &str = "model_ttft_first_request";
    /// Settles by how they ended (time each took).
    pub const SETTLE_QUIET: &str = "ui_settle_by_quiet";
    pub const SETTLE_NO_CHANGE: &str = "ui_settle_by_no_change";
    pub const SETTLE_TIMEOUT: &str = "ui_settle_by_timeout";
    pub const SETTLE_AMBIENT: &str = "ui_settle_by_ambient";
    /// Too much of the screen moving to mask: fell back to 0.5.4 logic.
    pub const SETTLE_UNCERTAIN: &str = "ui_settle_uncertain";
    /// Time actually spent blocked waiting (settles overlap the model's
    /// streaming when deferred after typing).
    pub const SETTLE_BLOCKING: &str = "ui_settle_blocking";
    /// A keyboard action chained onto the previous one's settle.
    pub const SETTLE_CHAINED: &str = "ui_settle_chained";
}

/// Correlated timeline marks: points in time within ONE interaction, in ms
/// since its origin (speech start for spoken requests, the task start for
/// typed ones). Only names and times are recorded: never words, audio,
/// screenshots or keys. Each mark keeps its first occurrence.
pub mod mark {
    pub const SPEECH_START: &str = "speech_start";
    /// Last 20 ms frame with voice in it (local VAD).
    pub const LAST_VOICE: &str = "last_voice";
    /// The local endpointer decided the user stopped (Nova finalize / Flux
    /// soft end).
    pub const LOCAL_END: &str = "local_speech_end";
    pub const STT_EAGER: &str = "stt_eager_end";
    pub const STT_FINAL: &str = "stt_final";
    /// The pre-captured screenshot finished (taken while the user spoke).
    pub const SHOT_READY: &str = "precapture_ready";
    /// A fresher screenshot replaced it at the end of speech.
    pub const SHOT_REFRESHED: &str = "precapture_refreshed";
    /// The agent task that served the request was started (early or not).
    pub const TASK_START: &str = "task_start";
    /// An early start's words were confirmed by the final transcript.
    pub const WORDS_CONFIRMED: &str = "words_confirmed";
    /// The agent captured the first screenshot itself (on the critical path).
    pub const CAPTURE_INLINE: &str = "capture_inline_done";
    pub const REQUEST_SENT: &str = "request_sent";
    /// First event of the model's streamed response (time to first token).
    pub const MODEL_FIRST: &str = "model_first_event";
    /// First complete, parsed, valid tool call available.
    pub const FIRST_TOOL: &str = "first_tool_ready";
    /// Immediately before the first input event (after holds, safety checks).
    pub const ACTION_START: &str = "first_action_start";
    pub const ACTION_DONE: &str = "first_action_done";
    /// The screen settled after the first action.
    pub const SETTLED: &str = "first_settled";
    /// The second request (carrying the first action's result) was sent:
    /// the model's acknowledgement of the first action begins.
    pub const FOLLOWUP_SENT: &str = "followup_sent";
    pub const REPLY_VISIBLE: &str = "reply_visible";
    pub const FIRST_AUDIO: &str = "first_audio";
    pub const TASK_END: &str = "task_end";
    /// A screenshot Claude was about to act on turned out stale (the
    /// screen changed near the target): nothing was clicked.
    /// A `finish` was checked locally and ended the task (no second request).
    pub const VERIFIED: &str = "finish_verified";
    /// The app in front stopped responding before an action and came back.
    pub const APP_RECOVERED: &str = "app_recovered";
    /// The app stayed unresponsive (or crashed): the task stopped.
    pub const APP_GAVE_UP: &str = "app_gave_up";
    pub const STALE_GUARD: &str = "stale_screen_guard";
}

/// The critical path from "the user stopped" to the model's acknowledgement
/// of the first action, as consecutive segments of one interaction. Each
/// segment is computed per interaction from two marks; percentiles of
/// segments do not add up to the percentile of the whole, so the end-to-end
/// span is reported separately.
pub const CRITICAL_PATH: &[(&str, &str, &str)] = &[
    ("words to request (finalisation, early start, prep)", "start", mark::REQUEST_SENT),
    ("request to first model event (TTFT)", mark::REQUEST_SENT, mark::MODEL_FIRST),
    ("first event to first valid action", mark::MODEL_FIRST, mark::FIRST_TOOL),
    ("valid action to input (holds, checks)", mark::FIRST_TOOL, mark::ACTION_START),
    ("input (pointer glide, keys)", mark::ACTION_START, mark::ACTION_DONE),
    ("settle after the action", mark::ACTION_DONE, mark::SETTLED),
    ("settled to acknowledgement request", mark::SETTLED, mark::FOLLOWUP_SENT),
];

/// Where a critical path starts: the last voiced frame for spoken
/// requests, the task start for typed ones.
pub fn path_start(marks: &BTreeMap<String, f64>) -> Option<f64> {
    marks.get(mark::LAST_VOICE).or_else(|| marks.get(mark::TASK_START)).copied()
}

fn mark_at(marks: &BTreeMap<String, f64>, name: &str) -> Option<f64> {
    if name == "start" {
        path_start(marks)
    } else {
        marks.get(name).copied()
    }
}

/// Critical-path section of the report: per-interaction segment durations
/// (p50/p95 with n), split by spoken/typed, plus end-to-end spans.
pub fn critical_path_report(records: &[InteractionRecord]) -> String {
    let with: Vec<&InteractionRecord> = records.iter().filter(|r| !r.marks_ms.is_empty()).collect();
    if with.is_empty() {
        return String::new();
    }
    let mut s = String::from("\ncritical path, per interaction (segments of one timeline; percentiles do not add up):\n");
    for (label, spoken) in [("spoken", true), ("typed", false)] {
        let rs: Vec<&&InteractionRecord> = with.iter().filter(|r| r.marks_ms.contains_key(mark::SPEECH_START) == spoken).collect();
        if rs.is_empty() {
            continue;
        }
        s.push_str(&format!("  {label} requests (n={}):\n", rs.len()));
        for (name, a, b) in CRITICAL_PATH {
            let mut v: Vec<f64> = rs.iter().filter_map(|r| Some(mark_at(&r.marks_ms, b)? - mark_at(&r.marks_ms, a)?)).collect();
            if v.is_empty() {
                continue;
            }
            let n = v.len();
            s.push_str(&format!("    {name:<52} n={n:<4} p50 {:>6.0} ms  p95 {:>6.0} ms\n", pct(&mut v, 50.0), pct(&mut v, 95.0)));
        }
        // "Stopped -> valid action ready" is the clock Opensky reports, so
        // the two can be compared like for like (different apps, machines
        // and models: comparable clocks, not a head-to-head result).
        for (name, b) in [("end to end: stopped -> first valid action ready", mark::FIRST_TOOL), ("end to end: stopped -> first input done", mark::ACTION_DONE), ("end to end: stopped -> acknowledgement request", mark::FOLLOWUP_SENT), ("end to end: stopped -> reply visible", mark::REPLY_VISIBLE)] {
            let mut v: Vec<f64> = rs.iter().filter_map(|r| Some(r.marks_ms.get(b)? - path_start(&r.marks_ms)?)).collect();
            if !v.is_empty() {
                let n = v.len();
                s.push_str(&format!("    {name:<52} n={n:<4} p50 {:>6.0} ms  p95 {:>6.0} ms\n", pct(&mut v, 50.0), pct(&mut v, 95.0)));
            }
        }
        // Freshness and how often things were on the critical path.
        let mut age: Vec<f64> = rs.iter().filter_map(|r| Some(r.marks_ms.get(mark::REQUEST_SENT)? - r.marks_ms.get(mark::SHOT_REFRESHED).or(r.marks_ms.get(mark::SHOT_READY)).or(r.marks_ms.get(mark::CAPTURE_INLINE))?)).collect();
        if !age.is_empty() {
            let n = age.len();
            s.push_str(&format!("    {:<52} n={n:<4} p50 {:>6.0} ms  p95 {:>6.0} ms\n", "screenshot age when the first request left", pct(&mut age, 50.0), pct(&mut age, 95.0)));
        }
        let inline = rs.iter().filter(|r| r.marks_ms.contains_key(mark::CAPTURE_INLINE)).count();
        let early = rs.iter().filter(|r| r.marks_ms.contains_key(mark::WORDS_CONFIRMED)).count();
        let stale = rs.iter().filter(|r| r.marks_ms.contains_key(mark::STALE_GUARD)).count();
        let checked = rs.iter().filter(|r| r.marks_ms.contains_key(mark::VERIFIED)).count();
        let recovered = rs.iter().filter(|r| r.marks_ms.contains_key(mark::APP_RECOVERED)).count();
        let gave_up = rs.iter().filter(|r| r.marks_ms.contains_key(mark::APP_GAVE_UP)).count();
        s.push_str(&format!("    first screenshot captured on the critical path: {inline}/{}; early start confirmed: {early}; stale-screen guard fired: {stale}\n", rs.len()));
        s.push_str(&format!("    ended by a locally checked finish (no acknowledgement request): {checked}/{}\n", rs.len()));
        s.push_str(&format!("    app stopped responding before an action: recovered {recovered}, gave up {gave_up}\n"));
    }
    s
}

#[derive(Default)]
pub struct Metrics {
    inner: Mutex<BTreeMap<String, Vec<f64>>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct StageSummary {
    pub stage: String,
    pub n: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (p / 100.0 * (sorted.len() - 1) as f64).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}

impl Metrics {
    pub fn record(&self, stage: &str, ms: f64) {
        let mut g = self.inner.lock().unwrap();
        let v = g.entry(stage.to_string()).or_default();
        v.push(ms);
        if v.len() > 5000 {
            v.drain(..1000);
        }
    }
    pub fn summary(&self) -> Vec<StageSummary> {
        let g = self.inner.lock().unwrap();
        g.iter()
            .map(|(k, v)| {
                let mut s = v.clone();
                s.sort_by(|a, b| a.partial_cmp(b).unwrap());
                StageSummary { stage: k.clone(), n: s.len(), p50_ms: percentile(&s, 50.0), p95_ms: percentile(&s, 95.0), max_ms: *s.last().unwrap_or(&0.0) }
            })
            .collect()
    }
    pub fn table(&self) -> String {
        let mut s = format!("{:<28} {:>6} {:>10} {:>10} {:>10}\n", "stage", "n", "p50 ms", "p95 ms", "max ms");
        for r in self.summary() {
            s.push_str(&format!("{:<28} {:>6} {:>10.1} {:>10.1} {:>10.1}\n", r.stage, r.n, r.p50_ms, r.p95_ms, r.max_ms));
        }
        s
    }
}

/// One line of the local metrics log.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct InteractionRecord {
    pub ts_unix_ms: u64,
    pub stages_ms: BTreeMap<String, f64>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub model_requests: u32,
    pub screenshots_sent: u32,
    pub actions: u32,
    pub stt_seconds: f64,
    pub tts_chars: u64,
    pub cost_usd: f64,
    pub outcome: String,
    #[serde(default)]
    pub upload_bytes: u64,
    #[serde(default)]
    pub partial_screens: u32,
    #[serde(default)]
    pub screenshot_mode: String,
    #[serde(default)]
    pub incremental: bool,
    #[serde(default)]
    pub spec_actions: u32,
    #[serde(default)]
    pub spec_undos: u32,
    #[serde(default)]
    pub llm_skipped: bool,
    /// "flux" or "nova" (empty in records from before 0.5.4: Nova).
    #[serde(default)]
    pub stt_engine: String,
    #[serde(default)]
    pub model_cost_usd: f64,
    #[serde(default)]
    pub speech_cost_usd: f64,
    /// "chunked" or "rolling" screenshot trimming (empty before 0.5.4: rolling).
    #[serde(default)]
    pub trim_mode: String,
    #[serde(default)]
    pub compact_history: bool,
    #[serde(default)]
    pub prewarm: bool,
    /// Speculative (early) model requests that were thrown away.
    #[serde(default)]
    pub early_discarded: u32,
    /// Cache pre-warm requests sent for this interaction, their cost (in
    /// `cost_usd` too) and the tokens they wrote.
    #[serde(default)]
    pub prewarm_requests: u32,
    #[serde(default)]
    pub prewarm_cost_usd: f64,
    #[serde(default)]
    pub prewarm_write_tokens: u64,
    /// Correlated timeline marks (see [`mark`]); names and times only.
    #[serde(default)]
    pub marks_ms: BTreeMap<String, f64>,
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    percentile(v, p)
}

/// p50 / p95 of a value over some records.
fn p50_95(rs: &[&InteractionRecord], f: impl Fn(&InteractionRecord) -> Option<f64>) -> (f64, f64, usize) {
    let mut v: Vec<f64> = rs.iter().filter_map(|r| f(r)).collect();
    let n = v.len();
    (pct(&mut v, 50.0), pct(&mut v, 95.0), n)
}

/// One before/after comparison block, grouped by `key`.
fn compare(title: &str, records: &[InteractionRecord], key: impl Fn(&InteractionRecord) -> String, rows: &[(&str, &dyn Fn(&InteractionRecord) -> Option<f64>, &str)]) -> String {
    let mut groups: std::collections::BTreeMap<String, Vec<&InteractionRecord>> = Default::default();
    for r in records {
        groups.entry(key(r)).or_default().push(r);
    }
    if groups.len() < 2 {
        return String::new();
    }
    let mut s = format!("\n{title} (real usage):\n");
    for (k, rs) in &groups {
        s.push_str(&format!("  {k:<12} n={:<4}", rs.len()));
        for (label, f, unit) in rows {
            let (a, b, n) = p50_95(rs, |r| f(r));
            if n > 0 {
                s.push_str(&format!(" | {label} p50 {a:.0}{unit} p95 {b:.0}{unit}"));
            }
        }
        s.push('\n');
    }
    s
}

/// Summaries over a set of records (used by `glide --report`).
pub fn report(records: &[InteractionRecord]) -> String {
    let m = Metrics::default();
    let mut costs: Vec<f64> = vec![];
    let mut toks = vec![];
    for r in records {
        for (k, v) in &r.stages_ms {
            m.record(k, *v);
        }
        costs.push(r.cost_usd);
        toks.push((r.input_tokens + r.cache_read_tokens + r.cache_write_tokens) as f64);
    }
    costs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    toks.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mut s = format!("{} interactions\n\n{}", records.len(), m.table());
    let mut modes: std::collections::BTreeMap<String, Vec<&InteractionRecord>> = Default::default();
    for r in records {
        modes.entry(if r.screenshot_mode.is_empty() { "off".into() } else { r.screenshot_mode.clone() }).or_default().push(r);
    }
    if modes.len() > 1 || modes.keys().any(|k| k != "off") {
        s.push_str("\nscreenshot mode comparison (real usage):\n");
        for (mode, rs) in &modes {
            let mut up: Vec<f64> = rs.iter().map(|r| r.upload_bytes as f64 / 1024.0).collect();
            let mut lat: Vec<f64> = rs.iter().filter_map(|r| r.stages_ms.get("interaction_total").copied()).collect();
            up.sort_by(|a, b| a.partial_cmp(b).unwrap());
            lat.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let ok = rs.iter().filter(|r| r.outcome == "Done").count();
            s.push_str(&format!(
                "  {mode:<7} n={:<4} upload KB p50 {:>7.1} p95 {:>7.1} | interaction ms p50 {:>7.0} p95 {:>7.0} | completed {}/{}\n",
                rs.len(),
                percentile(&up, 50.0),
                percentile(&up, 95.0),
                percentile(&lat, 50.0),
                percentile(&lat, 95.0),
                ok,
                rs.len()
            ));
        }
    }
    if records.iter().any(|r| r.incremental) {
        s.push_str("\nincremental intents comparison (real usage):\n");
        for inc in [false, true] {
            let rs: Vec<&InteractionRecord> = records.iter().filter(|r| r.incremental == inc).collect();
            if rs.is_empty() {
                continue;
            }
            let mut fa: Vec<f64> = rs.iter().filter_map(|r| r.stages_ms.get("first_action_rel_speech_end").copied()).collect();
            let mut tot: Vec<f64> = rs.iter().filter_map(|r| r.stages_ms.get("interaction_total").copied()).collect();
            let mut cost: Vec<f64> = rs.iter().map(|r| r.cost_usd).collect();
            fa.sort_by(|a, b| a.partial_cmp(b).unwrap());
            tot.sort_by(|a, b| a.partial_cmp(b).unwrap());
            cost.sort_by(|a, b| a.partial_cmp(b).unwrap());
            s.push_str(&format!(
                "  {:<11} n={:<4} first action vs end of speech ms p50 {:>7.0} p95 {:>7.0} | total ms p50 {:>7.0} | cost p50 ${:.5} | model skipped {} | undos {}\n",
                if inc { "incremental" } else { "standard" },
                rs.len(),
                percentile(&fa, 50.0),
                percentile(&fa, 95.0),
                percentile(&tot, 50.0),
                percentile(&cost, 50.0),
                rs.iter().filter(|r| r.llm_skipped).count(),
                rs.iter().map(|r| r.spec_undos).sum::<u32>()
            ));
        }
    }
    let stage = |name: &'static str| move |r: &InteractionRecord| r.stages_ms.get(name).copied();
    let uncached = |r: &InteractionRecord| Some(r.input_tokens as f64);
    let reads = |r: &InteractionRecord| Some(r.cache_read_tokens as f64);
    let writes = |r: &InteractionRecord| Some(r.cache_write_tokens as f64);
    let total_in = |r: &InteractionRecord| Some((r.input_tokens + r.cache_read_tokens + r.cache_write_tokens) as f64);
    let micro = |r: &InteractionRecord| Some(r.cost_usd * 1e6);
    s.push_str(&compare(
        "speech recognition engine",
        records,
        |r| if r.stt_engine.is_empty() { "nova".into() } else { r.stt_engine.clone() },
        &[
            ("connect", &stage(stage::SPEECH_TO_STT_OPEN), "ms"),
            ("final after last voice", &stage(stage::FINAL_AFTER_VOICE), "ms"),
            ("first action after speech", &stage("first_action_rel_speech_end"), "ms"),
        ],
    ));
    s.push_str(&compare(
        "screenshot trimming",
        records,
        |r| if r.trim_mode.is_empty() { "rolling".into() } else { r.trim_mode.clone() },
        &[("uncached in", &uncached, ""), ("cache write", &writes, ""), ("cache read", &reads, ""), ("model ttft", &stage(stage::LLM_TTFT), "ms"), ("cost", &micro, "u$")],
    ));
    s.push_str(&compare("history", records, |r| if r.compact_history { "compact".into() } else { "full".into() }, &[("uncached in", &uncached, ""), ("total in", &total_in, ""), ("cost", &micro, "u$")]));
    s.push_str(&compare(
        "cache prewarm",
        records,
        |r| if r.prewarm { "on".into() } else { "off".into() },
        &[("first ttft", &stage(stage::FIRST_TTFT), "ms"), ("cache write", &writes, ""), ("cost", &micro, "u$")],
    ));
    if !records.is_empty() {
        let all: Vec<&InteractionRecord> = records.iter().collect();
        let (u50, u95, _) = p50_95(&all, uncached);
        let (r50, r95, _) = p50_95(&all, reads);
        let (w50, w95, _) = p50_95(&all, writes);
        let (q50, q95, _) = p50_95(&all, |r| Some(r.model_requests as f64));
        s.push_str(&format!(
            "\ninput tokens per interaction, by kind: uncached p50 {u50:.0} p95 {u95:.0} | cache read p50 {r50:.0} p95 {r95:.0} | cache write p50 {w50:.0} p95 {w95:.0}\nmodel requests per interaction: p50 {q50:.0} p95 {q95:.0}\n"
        ));
        let split: Vec<&InteractionRecord> = records.iter().filter(|r| r.model_cost_usd > 0.0 || r.speech_cost_usd > 0.0).collect();
        if !split.is_empty() {
            let (m50, m95, _) = p50_95(&split, |r| Some(r.model_cost_usd));
            let (p50, p95, _) = p50_95(&split, |r| Some(r.speech_cost_usd));
            let tm: f64 = split.iter().map(|r| r.model_cost_usd).sum();
            let ts: f64 = split.iter().map(|r| r.speech_cost_usd).sum();
            s.push_str(&format!("cost by part (n={}): model p50 ${m50:.5} p95 ${m95:.5} total ${tm:.4} | speech p50 ${p50:.5} p95 ${p95:.5} total ${ts:.4}\n", split.len()));
            // Where the speech cost comes from: billed recognition seconds
            // and spoken reply characters, per interaction. (0.5.8: the
            // research flagged $0.0027 as ~25 s of Flux audio; this shows it.)
            let (a50, a95, an) = p50_95(&split, |r| Some(r.stt_seconds));
            let (c50, c95, _) = p50_95(&split, |r| Some(r.tts_chars as f64));
            let spoke = split.iter().filter(|r| r.tts_chars > 0).count();
            s.push_str(&format!(
                "speech detail (n={an}): recognition seconds p50 {a50:.1} p95 {a95:.1} | spoken reply characters p50 {c50:.0} p95 {c95:.0} ({spoke} of {} with spoken replies)\n",
                split.len()
            ));
        }
        let early: u32 = records.iter().map(|r| r.early_discarded).sum();
        if early > 0 {
            s.push_str(&format!("early (speculative) model requests discarded: {early}\n"));
        }
        s.push_str(&format!(
            "\ncost per interaction: p50 ${:.5}  p95 ${:.5}  total ${:.4}\ninput tokens per interaction: p50 {:.0}  p95 {:.0}\n",
            percentile(&costs, 50.0),
            percentile(&costs, 95.0),
            costs.iter().sum::<f64>(),
            percentile(&toks, 50.0),
            percentile(&toks, 95.0)
        ));
    }
    s.push_str(&critical_path_report(records));
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn report_splits_tokens_and_compares_modes() {
        let mk = |engine: &str, trim: &str, unc: u64, read: u64, write: u64, fin: f64| {
            let mut r = InteractionRecord { input_tokens: unc, cache_read_tokens: read, cache_write_tokens: write, model_requests: 2, stt_engine: engine.into(), trim_mode: trim.into(), model_cost_usd: 0.001, speech_cost_usd: 0.0005, cost_usd: 0.0015, ..Default::default() };
            r.stages_ms.insert(stage::FINAL_AFTER_VOICE.into(), fin);
            r
        };
        let rs = vec![mk("", "", 4000, 15000, 1200, 900.0), mk("flux", "chunked", 2500, 16000, 300, 250.0)];
        let s = report(&rs);
        assert!(s.contains("speech recognition engine") && s.contains("flux") && s.contains("nova"), "{s}");
        assert!(s.contains("screenshot trimming") && s.contains("chunked") && s.contains("rolling"));
        assert!(s.contains("by kind: uncached p50") && s.contains("cost by part"));
        assert!(s.contains("speech detail") && s.contains("recognition seconds"), "{s}");
    }

    #[test]
    fn percentiles() {
        let m = Metrics::default();
        for i in 1..=100 {
            m.record("x", i as f64);
        }
        let s = &m.summary()[0];
        assert_eq!(s.n, 100);
        assert!((s.p50_ms - 50.0).abs() <= 1.0);
        assert!((s.p95_ms - 95.0).abs() <= 1.0);
    }

    #[test]
    fn critical_path_is_computed_per_interaction_and_split_by_input() {
        let rec = |marks: &[(&str, f64)]| InteractionRecord { marks_ms: marks.iter().map(|(k, v)| (k.to_string(), *v)).collect(), ..Default::default() };
        let spoken = |stop: f64, req: f64, first: f64| {
            rec(&[
                (mark::SPEECH_START, 0.0),
                (mark::LAST_VOICE, stop),
                (mark::REQUEST_SENT, req),
                (mark::MODEL_FIRST, first),
                (mark::FIRST_TOOL, first + 200.0),
                (mark::ACTION_START, first + 210.0),
                (mark::ACTION_DONE, first + 360.0),
            ])
        };
        let records = vec![
            spoken(1000.0, 1300.0, 2300.0),
            spoken(2000.0, 2100.0, 3100.0),
            // Early start: the request left before the user's last word.
            spoken(3000.0, 2900.0, 3900.0),
            rec(&[(mark::TASK_START, 0.0), (mark::REQUEST_SENT, 40.0), (mark::MODEL_FIRST, 1040.0)]),
        ];
        let r = critical_path_report(&records);
        assert!(r.contains("spoken requests (n=3)") && r.contains("typed requests (n=1)"), "{r}");
        // Words to request: 300, 100, -100 -> p50 100.
        assert!(r.contains("words to request (finalisation, early start, prep)") && r.contains("p50    100 ms"), "{r}");
        // End to end stopped -> first input done: 1660, 1460, 1260 -> p50 1460.
        assert!(r.contains("p50   1460 ms"), "{r}");
        // Typed: request to first event 1000 ms, n=1; no action marks, so no
        // action rows for it (a row needs both marks).
        assert!(r.contains("n=1    p50   1000 ms"), "{r}");
        assert!(critical_path_report(&[InteractionRecord::default()]).is_empty());
    }
}

