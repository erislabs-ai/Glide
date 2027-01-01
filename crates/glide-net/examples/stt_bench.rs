//! Live speech-recognition benchmark: Deepgram Flux (0.5.4) vs Nova-3 as
//! Glide 0.5.3 used it. Run with a Deepgram key:
//!
//!   DEEPGRAM_API_KEY=... cargo run --release -p glide-net --example stt_bench
//!
//! Test speech is synthesized with Deepgram Aura (so the audio is clean and
//! the reference text is known), then streamed in real time, 20 ms frames,
//! through the same client code Glide uses:
//!
//! * Flux: one persistent connection for all utterances (`FluxLink`); audio
//!   flows from the start of speech through the pause until EndOfTurn.
//! * Nova-3: a new connection per utterance (`SttSession::start`) and
//!   Glide's local endpointer, which calls `finalize` after its silence
//!   window (800 ms, longer after "and", "the"...), as in 0.5.3.
//!
//! Reports per engine: connection time, last voiced audio -> final
//! transcript (and -> EagerEndOfTurn for Flux), word error rate, premature
//! cut-offs, audio seconds billed and their cost, and this process's CPU
//! time and memory while streaming.

use glide_core::vad::{self, EndpointConfig, Endpointer, EnergyVad, Vad, VadEvent};
use glide_net::flux::{FluxConfig, FluxLink};
use glide_net::stt::{SttConfig, SttEvent, SttSession};
use std::time::{Duration, Instant};

const RATE: u32 = 16_000;
const FRAME: usize = vad::FRAME;

/// (spoken parts with pauses between them in ms, reference text)
fn cases() -> Vec<(Vec<(&'static str, u32)>, &'static str)> {
    vec![
        (vec![("Open YouTube and play the newest video from The Weeknd.", 0)], "open youtube and play the newest video from the weeknd"),
        (vec![("Write an email to Sam saying I'll be late to the meeting.", 0)], "write an email to sam saying i'll be late to the meeting"),
        (vec![("Search for cheap flights from London to Paris next Friday.", 0)], "search for cheap flights from london to paris next friday"),
        (vec![("Turn the volume down a little bit.", 0)], "turn the volume down a little bit"),
        (vec![("Open Notepad and type eggs, milk and bread.", 0)], "open notepad and type eggs milk and bread"),
        (vec![("What's the weather like in Karachi tomorrow?", 0)], "what's the weather like in karachi tomorrow"),
        (vec![("Click the blue sign in button.", 0)], "click the blue sign in button"),
        (vec![("Summarize this article in two sentences.", 0)], "summarize this article in two sentences"),
        (vec![("Find dark mode in settings and turn it on.", 0)], "find dark mode in settings and turn it on"),
        (vec![("Close this tab.", 0)], "close this tab"),
        // Mid-sentence pauses: must not be cut off.
        (vec![("Open YouTube and", 700), ("play Drake.", 0)], "open youtube and play drake"),
        (vec![("Send a message to Alex", 600), ("saying I'm on my way.", 0)], "send a message to alex saying i'm on my way"),
    ]
}

fn tts(key: &str, text: &str) -> Vec<i16> {
    let url = format!("https://api.deepgram.com/v1/speak?model=aura-2-thalia-en&encoding=linear16&sample_rate={RATE}&container=none");
    let mut r = glide_net::http()
        .post(&url)
        .header("Authorization", &format!("Token {key}"))
        .header("Content-Type", "application/json")
        .send(serde_json::json!({ "text": text }).to_string().as_bytes())
        .expect("tts request");
    assert_eq!(r.status().as_u16(), 200, "tts failed");
    let b = r.body_mut().read_to_vec().expect("tts body");
    b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
}

/// Trim leading/trailing near-silence so "end of speech" is exact.
fn trim(pcm: &[i16]) -> Vec<i16> {
    let loud = |f: &[i16]| vad::rms(f) > 300.0;
    let frames: Vec<&[i16]> = pcm.chunks(FRAME).collect();
    let a = frames.iter().position(|f| loud(f)).unwrap_or(0);
    let b = frames.iter().rposition(|f| loud(f)).map(|i| i + 1).unwrap_or(frames.len());
    frames[a..b].concat()
}

fn norm(s: &str) -> Vec<String> {
    s.to_lowercase().replace(['.', ',', '?', '!'], " ").replace('-', " ").split_whitespace().map(String::from).collect()
}

/// Word errors (substitutions + insertions + deletions) and reference words.
fn wer(hyp: &str, reference: &str) -> (usize, usize) {
    let (h, r) = (norm(hyp), norm(reference));
    let mut d = vec![vec![0usize; h.len() + 1]; r.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=h.len() {
        d[0][j] = j;
    }
    for i in 1..=r.len() {
        for j in 1..=h.len() {
            let c = if r[i - 1] == h[j - 1] { 0 } else { 1 };
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + c);
        }
    }
    (d[r.len()][h.len()], r.len())
}

fn cpu_ms() -> f64 {
    // utime + stime of this process, in clock ticks (100 Hz on Linux).
    let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let f: Vec<&str> = s.rsplit(')').next().unwrap_or("").split_whitespace().collect();
    let t = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    (t(11) + t(12)) * 10.0
}

fn rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status").unwrap_or_default().lines().find(|l| l.starts_with("VmRSS")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok()).unwrap_or(0)
}

#[derive(Default, Debug)]
struct Res {
    connect_ms: f64,
    eager_ms: Option<f64>,
    final_ms: f64,
    text: String,
    audio_s: f64,
    cut_off: bool,
}

fn pace(t0: Instant, frame_i: usize) {
    let due = t0 + Duration::from_millis(frame_i as u64 * 20);
    if let Some(w) = due.checked_duration_since(Instant::now()) {
        std::thread::sleep(w);
    }
}

fn silence_ms(ms: u32) -> Vec<i16> {
    vec![0; (RATE * ms / 1000) as usize]
}

/// Audio of one case, and the sample index where the last word ends.
fn assemble(parts: &[(Vec<i16>, u32)]) -> (Vec<i16>, usize) {
    let mut a = silence_ms(200);
    for (pcm, pause) in parts {
        a.extend_from_slice(pcm);
        a.extend(silence_ms(*pause));
    }
    let end = a.len();
    (a, end)
}

fn run_flux(link: &FluxLink, audio: &[i16], speech_end: usize) -> Res {
    let turn = link.begin_turn();
    let mut res = Res::default();
    let t0 = Instant::now();
    let mut end_at: Option<Instant> = None;
    let mut sent = 0usize;
    let mut i = 0usize;
    loop {
        // Speech, then up to 4 s of silence (Glide streams the pause too).
        let frame: Vec<i16> = if i * FRAME < audio.len() { audio[i * FRAME..((i + 1) * FRAME).min(audio.len())].to_vec() } else { vec![0; FRAME] };
        if i * FRAME > audio.len() + (RATE as usize * 4) {
            break;
        }
        pace(t0, i);
        turn.send_audio(&frame);
        sent += frame.len();
        if end_at.is_none() && (i + 1) * FRAME >= speech_end {
            end_at = Some(Instant::now());
        }
        i += 1;
        let mut done = false;
        while let Ok(e) = turn.events.try_recv() {
            match e {
                SttEvent::Connected { ms } => res.connect_ms = ms as f64,
                SttEvent::EagerEnd { .. } => {
                    if let Some(e) = end_at {
                        res.eager_ms.get_or_insert(e.elapsed().as_secs_f64() * 1000.0);
                    }
                }
                SttEvent::Resumed { .. } => res.eager_ms = None,
                SttEvent::Done { text, .. } => {
                    res.final_ms = end_at.map(|e| e.elapsed().as_secs_f64() * 1000.0).unwrap_or(-1.0);
                    res.cut_off = end_at.is_none();
                    res.text = text;
                    done = true;
                }
                SttEvent::Error(e) => panic!("flux error: {e}"),
                _ => {}
            }
        }
        if done {
            break;
        }
    }
    if res.text.is_empty() && !res.cut_off {
        // Glide's fallback: ForceEndTurn.
        turn.finalize();
        if let Ok(SttEvent::Done { text, .. }) = turn.events.recv_timeout(Duration::from_secs(3)) {
            res.text = text;
            res.final_ms = end_at.map(|e| e.elapsed().as_secs_f64() * 1000.0).unwrap_or(-1.0);
        }
    }
    res.audio_s = sent as f64 / RATE as f64;
    res
}

fn run_nova(key: &str, audio: &[i16], speech_end: usize) -> Res {
    let s = SttSession::start(SttConfig { api_key: key.into(), model: "nova-3".into(), language: "en".into(), sample_rate: RATE, keyterms: vec![] });
    let mut res = Res::default();
    let mut vad = EnergyVad::default();
    let mut ep = Endpointer::new(EndpointConfig::default());
    let t0 = Instant::now();
    let mut end_at: Option<Instant> = None;
    let mut hearing = true;
    let mut finalized = false;
    let mut sent = 0usize;
    let mut i = 0usize;
    let deadline_frames = audio.len() / FRAME + 300; // +6 s
    while i < deadline_frames {
        let frame: Vec<i16> = if i * FRAME < audio.len() { audio[i * FRAME..((i + 1) * FRAME).min(audio.len())].to_vec() } else { vec![0; FRAME] };
        pace(t0, i);
        let p = vad.process(&frame);
        match ep.push(&frame, p) {
            Some(VadEvent::SpeechEnd) if hearing => {
                hearing = false;
                if !finalized {
                    s.finalize();
                    finalized = true;
                }
            }
            Some(VadEvent::SpeechStart) if !hearing => {
                // 0.5.3 kept the same stream when the user carried on.
                hearing = true;
                s.send_audio(&frame);
                sent += frame.len();
            }
            _ => {
                if hearing {
                    s.send_audio(&frame);
                    sent += frame.len();
                }
            }
        }
        if end_at.is_none() && (i + 1) * FRAME >= speech_end {
            end_at = Some(Instant::now());
        }
        i += 1;
        let mut done = false;
        while let Ok(e) = s.events.try_recv() {
            match e {
                SttEvent::Connected { ms } => res.connect_ms = ms as f64,
                SttEvent::Partial { text, .. } if hearing => ep.cfg.end_ms = vad::end_of_turn_ms(&text, 800),
                SttEvent::Done { text, .. } if !hearing => {
                    res.final_ms = end_at.map(|e| e.elapsed().as_secs_f64() * 1000.0).unwrap_or(-1.0);
                    res.cut_off = end_at.is_none();
                    res.text = text;
                    done = true;
                }
                SttEvent::Error(e) => panic!("nova error: {e}"),
                _ => {}
            }
        }
        if done {
            break;
        }
    }
    res.audio_s = sent as f64 / RATE as f64;
    res
}

fn pct(v: &[f64], p: f64) -> f64 {
    let mut s: Vec<f64> = v.iter().copied().filter(|x| x.is_finite()).collect();
    if s.is_empty() {
        return f64::NAN;
    }
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    s[((s.len() - 1) as f64 * p).round() as usize]
}

fn main() {
    let key = std::env::var("DEEPGRAM_API_KEY").unwrap_or_default();
    if key.is_empty() {
        eprintln!("Set DEEPGRAM_API_KEY (read from the environment only).");
        std::process::exit(2);
    }
    let rounds: usize = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(1);
    eprintln!("synthesizing test speech...");
    let cases: Vec<(Vec<i16>, usize, &str)> = cases()
        .into_iter()
        .map(|(parts, reference)| {
            let parts: Vec<(Vec<i16>, u32)> = parts.iter().map(|(t, pause)| (trim(&tts(&key, t)), *pause)).collect();
            let (a, end) = assemble(&parts);
            (a, end, reference)
        })
        .collect();

    // ---- Flux: one connection, opened "at launch" ----
    let (c0, r0) = (cpu_ms(), rss_kb());
    let t = Instant::now();
    let link = FluxLink::start(FluxConfig { api_key: key.clone(), ..Default::default() });
    while !link.is_connected() && t.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let launch_ms = link.stats.last_connect_ms.load(std::sync::atomic::Ordering::SeqCst);
    // Idle for a while with no audio, as between requests.
    std::thread::sleep(Duration::from_secs(12));
    let mut flux = vec![];
    for _ in 0..rounds {
        for (a, end, reference) in &cases {
            let r = run_flux(&link, a, *end);
            eprintln!("flux  {:>5.0} ms (eager {:>5}) {:?}", r.final_ms, r.eager_ms.map(|e| format!("{e:.0}")).unwrap_or("-".into()), r.text);
            flux.push((r, *reference));
            std::thread::sleep(Duration::from_millis(1500));
        }
    }
    let (flux_cpu, flux_rss) = (cpu_ms() - c0, rss_kb().saturating_sub(r0));
    let reconnects = link.stats.reconnects.load(std::sync::atomic::Ordering::SeqCst);
    drop(link);

    // ---- Nova-3 as in 0.5.3 ----
    let (c1, r1) = (cpu_ms(), rss_kb());
    let mut nova = vec![];
    for _ in 0..rounds {
        for (a, end, reference) in &cases {
            let r = run_nova(&key, a, *end);
            eprintln!("nova  {:>5.0} ms (connect {:>4.0}) {:?}", r.final_ms, r.connect_ms, r.text);
            nova.push((r, *reference));
            std::thread::sleep(Duration::from_millis(1500));
        }
    }
    let (nova_cpu, nova_rss) = (cpu_ms() - c1, rss_kb().saturating_sub(r1));

    let report = |name: &str, rs: &[(Res, &str)], per_min: f64, cpu: f64, rss: u64| {
        let fin: Vec<f64> = rs.iter().map(|r| r.0.final_ms).collect();
        let con: Vec<f64> = rs.iter().map(|r| r.0.connect_ms).collect();
        let eager: Vec<f64> = rs.iter().filter_map(|r| r.0.eager_ms).collect();
        let (e, n) = rs.iter().map(|(r, reference)| wer(&r.text, reference)).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        let cut = rs.iter().filter(|r| r.0.cut_off).count();
        let secs: f64 = rs.iter().map(|r| r.0.audio_s).sum();
        println!("{name}");
        println!("  connect on the critical path  p50 {:>6.0} ms  p95 {:>6.0} ms", pct(&con, 0.5), pct(&con, 0.95));
        println!("  last word -> final transcript p50 {:>6.0} ms  p95 {:>6.0} ms", pct(&fin, 0.5), pct(&fin, 0.95));
        if !eager.is_empty() {
            println!("  last word -> eager end-of-turn p50 {:>5.0} ms  p95 {:>6.0} ms  ({} of {} turns)", pct(&eager, 0.5), pct(&eager, 0.95), eager.len(), rs.len());
        }
        println!("  word error rate {:.1}% ({e}/{n} words), cut off early: {cut}", 100.0 * e as f64 / n.max(1) as f64);
        println!("  audio billed {:.1} s per request, ${:.5} per request at ${per_min}/min", secs / rs.len() as f64, secs / 60.0 * per_min / rs.len() as f64);
        println!("  this process while streaming: {cpu:.0} ms CPU total, RSS +{rss} KB");
    };
    println!("\nLIVE RESULTS ({} utterances per engine, real-time streaming)", flux.len());
    report("Deepgram Flux (persistent connection)", &flux, 0.0065, flux_cpu, flux_rss);
    println!("  connected once at launch in {launch_ms} ms; reconnects during the run: {reconnects}");
    report("Deepgram Nova-3 (connection per request, 0.5.3)", &nova, 0.0048, nova_cpu, nova_rss);
}
