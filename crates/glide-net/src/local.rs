//! On-device speech recognition (TinyASR, English). No network.
//!
//! One worker thread owns the model. It is loaded when the first utterance
//! begins (about 0.2 s, while the user is still talking) and dropped after
//! five quiet minutes, so it costs nothing while the cloud engine is in use.
//! It hands out the same `SttSession` as the cloud engines and behaves like
//! Nova: the caller decides when the user has stopped (`finalize`).
//!
//! With AVX the words appear while the user talks. Without it (old CPUs,
//! 32-bit builds) that would fall behind, so the audio is only collected and
//! recognised in one pass at the end.

use crate::stt::{Cmd, SttEvent, SttSession};
use crossbeam_channel::{select_biased, unbounded, Receiver, RecvTimeoutError, Sender};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tinyasr::{Event, Models, Options, Session, Transcription, Word};

pub const MODEL_FILE: &str = "speech-en.tzf";
pub const VAD_FILE: &str = "silero_vad.onnx";

/// One-word commands the model otherwise often misses. "Yes" is left out on
/// purpose: it approves actions, so nothing may make it more likely.
const COMMAND_WORDS: [&str; 5] = ["Stop", "Cancel", "Mute", "Undo", "No"];
/// How strongly to expect those words and the user's own (library default
/// 1.3). Measured: one-word commands 36/45 right without, 43/45 with 3.0; no
/// extra errors on longer speech, similar words or noise.
const WORD_SCORE: f32 = 3.0;
const UNLOAD_AFTER: Duration = Duration::from_secs(300);
/// Repeat the last words at least this often, so the caller knows the engine
/// is alive during long speech.
const HEARTBEAT: Duration = Duration::from_secs(2);
const RATE: f64 = tinyasr::SAMPLE_RATE as f64;

struct Turn {
    words: Vec<String>,
    cmds: Receiver<Cmd>,
    events: Sender<SttEvent>,
}

/// The engine. Cheap to keep: the model is only in memory around its use.
pub struct LocalStt {
    tx: Sender<Turn>,
}

impl LocalStt {
    /// The engine, if its model files are in `dir`.
    pub fn open(dir: &Path) -> Option<LocalStt> {
        let (model, vad) = (dir.join(MODEL_FILE), dir.join(VAD_FILE));
        if !model.is_file() || !vad.is_file() {
            return None;
        }
        Self::start(model, vad, can_stream())
    }

    fn start(model: PathBuf, vad: PathBuf, live: bool) -> Option<LocalStt> {
        let (tx, rx) = unbounded::<Turn>();
        std::thread::Builder::new().name("glide-local-stt".into()).spawn(move || worker(model, vad, live, rx)).ok()?;
        Some(LocalStt { tx })
    }

    /// Whether it can recognise this language setting.
    pub fn supports(language: &str) -> bool {
        let l = language.trim().to_ascii_lowercase();
        l.is_empty() || l == "en" || l.starts_with("en-") || l.starts_with("en_")
    }

    /// Start an utterance. `keyterms`: the user's own words to listen for.
    pub fn begin(&self, keyterms: &[String]) -> SttSession {
        let (ctx, crx) = unbounded::<Cmd>();
        let (etx, erx) = unbounded::<SttEvent>();
        let words = COMMAND_WORDS.iter().map(|s| s.to_string()).chain(keyterms.iter().map(|k| k.trim().to_string()).filter(|k| !k.is_empty())).collect();
        if let Err(e) = self.tx.send(Turn { words, cmds: crx, events: etx }) {
            let _ = e.0.events.send(SttEvent::Error("on-device speech stopped".into()));
        }
        SttSession::own(ctx, erx)
    }
}

/// Recognise a short built-in recording ("Open YouTube.") and describe how
/// that went, for `--selftest`.
pub fn check(dir: &Path) -> String {
    let Some(e) = LocalStt::open(dir) else {
        return format!("On-device speech: model not installed in {}", dir.display());
    };
    let wav: &[u8] = include_bytes!("../tests/speech/open-youtube.wav");
    let start = wav.windows(4).position(|w| w == b"data").map(|i| i + 8).unwrap_or(44);
    let mut pcm = vec![0i16; 6400];
    pcm.extend(wav[start..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])));
    pcm.extend(vec![0i16; 12_800]);
    let run = || -> Result<(String, u64, u128), String> {
        let s = e.begin(&[]);
        let mut load = 0;
        s.send_audio(&pcm);
        s.finalize();
        let mut t = Instant::now();
        loop {
            match s.events.recv_timeout(Duration::from_secs(60)) {
                Ok(SttEvent::Connected { ms }) => {
                    load = ms;
                    t = Instant::now();
                }
                Ok(SttEvent::Done { text, .. }) => return Ok((text, load, t.elapsed().as_millis())),
                Ok(SttEvent::Error(e)) => return Err(e),
                Ok(_) => {}
                Err(_) => return Err("no answer in 60 s".into()),
            }
        }
    };
    match run() {
        Ok((text, load, ms)) => format!(
            "On-device speech ({}): loaded in {load} ms, recognised {:.1} s of audio in {ms} ms, heard {text:?} (expected \"Open YouTube.\")",
            if can_stream() { "while you talk" } else { "after you stop" },
            pcm.len() as f64 / RATE
        ),
        Err(e) => format!("On-device speech failed: {e}"),
    }
}

fn can_stream() -> bool {
    #[cfg(target_arch = "x86_64")]
    return std::arch::is_x86_feature_detected!("avx");
    #[cfg(target_arch = "aarch64")]
    return true;
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    return false;
}

fn worker(model: PathBuf, vad: PathBuf, live: bool, rx: Receiver<Turn>) {
    let mut loaded: Option<Models> = None;
    let mut waiting: Option<Turn> = None;
    loop {
        // Nothing loaded: block without waking. Loaded: wake once to unload.
        let turn = if let Some(t) = waiting.take() {
            t
        } else if loaded.is_some() {
            match rx.recv_timeout(UNLOAD_AFTER) {
                Ok(t) => t,
                Err(RecvTimeoutError::Timeout) => {
                    loaded = None;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match rx.recv() {
                Ok(t) => t,
                Err(_) => return,
            }
        };
        let t0 = Instant::now();
        if loaded.is_none() {
            match Models::load_file(&model, &vad) {
                Ok(mut m) => {
                    // Half the cores: the rest belong to what the user is doing.
                    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
                    m.set_threads((cores / 2).clamp(1, 4));
                    loaded = Some(m);
                }
                Err(e) => {
                    let _ = turn.events.send(SttEvent::Error(format!("on-device speech model: {e}")));
                    continue;
                }
            }
        }
        let _ = turn.events.send(SttEvent::Connected { ms: t0.elapsed().as_millis() as u64 });
        if let Some(m) = &loaded {
            match run_turn(m, live, &turn, &rx) {
                Ok(next) => waiting = next,
                Err(e) => {
                    let _ = turn.events.send(SttEvent::Error(e));
                }
            }
        }
    }
}

fn append(to: &mut String, words: &[Word]) {
    for w in words {
        if !to.is_empty() && !w.join {
            to.push(' ');
        }
        to.push_str(w.text.trim());
    }
}

/// The audio between two `finalize` calls.
enum Segment<'m> {
    Live(Box<Session<'m>>),
    Collect(Vec<f32>),
}

/// The user can carry on after `finalize` (they only paused): the words so
/// far stay, and a new segment begins. Each `Done` has the whole utterance.
/// A new utterance replaces this one, closed or not; it is returned.
fn run_turn(m: &Models, live: bool, turn: &Turn, turns: &Receiver<Turn>) -> Result<Option<Turn>, String> {
    let words: Vec<&str> = turn.words.iter().map(|s| s.as_str()).collect();
    let mut segment: Option<Segment> = None;
    let mut fixed = String::new(); // final words
    let mut shown = String::new(); // with the ones that may still change
    let mut samples: u64 = 0;
    let mut told = Instant::now();
    loop {
        // What this utterance was already sent comes first.
        let cmd = select_biased! {
            recv(turn.cmds) -> c => c,
            recv(turns) -> t => return Ok(t.ok()),
        };
        match cmd {
            Ok(Cmd::Audio(first)) => {
                // Take what has queued up in one go.
                let mut pcm = first;
                let mut next = None;
                while let Ok(c) = turn.cmds.try_recv() {
                    match c {
                        Cmd::Audio(more) => pcm.extend_from_slice(&more),
                        other => {
                            next = Some(other);
                            break;
                        }
                    }
                }
                samples += pcm.len() as u64;
                let audio: Vec<f32> = pcm.iter().map(|s| *s as f32 / 32768.0).collect();
                if segment.is_none() {
                    segment = Some(if live {
                        let mut s = Session::new(m, "en", Options::default())?;
                        s.set_context_phrases(&words, WORD_SCORE);
                        Segment::Live(Box::new(s))
                    } else {
                        Segment::Collect(vec![])
                    });
                }
                let mut changed = false;
                match segment.as_mut() {
                    Some(Segment::Live(s)) => {
                        for e in s.push(&audio) {
                            match e {
                                Event::Commit(w) => {
                                    append(&mut fixed, &w);
                                    shown = fixed.clone();
                                    changed = true;
                                }
                                Event::Partial { open, tail } => {
                                    shown = fixed.clone();
                                    append(&mut shown, &open);
                                    append(&mut shown, &tail);
                                    changed = true;
                                }
                                Event::Replace(_) | Event::Eou { .. } => {}
                            }
                        }
                    }
                    Some(Segment::Collect(a)) => a.extend_from_slice(&audio),
                    None => {}
                }
                if changed || told.elapsed() > HEARTBEAT {
                    told = Instant::now();
                    let _ = turn.events.send(SttEvent::Partial { text: shown.clone(), finals: fixed.clone() });
                }
                match next {
                    Some(Cmd::Finalize) => finish(m, &words, &mut segment, &mut fixed, &mut shown, samples, turn)?,
                    Some(Cmd::Close) | Some(Cmd::Shutdown) => return Ok(None),
                    _ => {}
                }
            }
            Ok(Cmd::Finalize) => finish(m, &words, &mut segment, &mut fixed, &mut shown, samples, turn)?,
            Ok(Cmd::Begin(_)) | Ok(Cmd::Reset) => {}
            Ok(Cmd::Close) | Ok(Cmd::Shutdown) | Err(_) => return Ok(None),
        }
    }
}

fn finish(m: &Models, words: &[&str], segment: &mut Option<Segment>, fixed: &mut String, shown: &mut String, samples: u64, turn: &Turn) -> Result<(), String> {
    match segment.take() {
        Some(Segment::Live(mut s)) => {
            for e in s.finish() {
                if let Event::Commit(w) = e {
                    append(fixed, &w);
                }
            }
        }
        Some(Segment::Collect(audio)) => {
            let mut t = Transcription::new(m, "en", tinyasr::DEFAULT_BEAM)?;
            t.set_context_phrases(words, WORD_SCORE);
            t.push(&audio);
            t.finish();
            for w in t {
                append(fixed, &w);
            }
        }
        None => {}
    }
    *shown = fixed.clone();
    let _ = turn.events.send(SttEvent::Done { text: fixed.clone(), audio_secs: samples as f64 / RATE });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    /// The shipped model, unpacked once for the tests.
    fn dir() -> &'static Path {
        static D: OnceLock<PathBuf> = OnceLock::new();
        D.get_or_init(|| {
            let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/speech");
            let out = std::env::temp_dir().join(format!("glide-speech-test-{}", std::process::id()));
            std::fs::create_dir_all(&out).unwrap();
            for f in [MODEL_FILE, VAD_FILE] {
                let mut r = flate2::read::GzDecoder::new(std::fs::File::open(src.join(format!("{f}.gz"))).unwrap());
                std::io::copy(&mut r, &mut std::fs::File::create(out.join(f)).unwrap()).unwrap();
            }
            out
        })
    }

    /// 16 kHz mono test clip, with the pauses a microphone would hear.
    fn clip(name: &str) -> Vec<i16> {
        let b = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/speech").join(name)).unwrap();
        let i = b.windows(4).position(|w| w == b"data").unwrap() + 8;
        let mut v = vec![0i16; 6400];
        v.extend(b[i..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])));
        v.extend(vec![0i16; 12_800]);
        v
    }

    fn say(s: &SttSession, pcm: &[i16]) {
        for c in pcm.chunks(320) {
            s.send_audio(c);
        }
        s.finalize();
    }

    fn done(s: &SttSession) -> (String, f64, usize) {
        let mut partials = 0;
        loop {
            match s.events.recv_timeout(Duration::from_secs(60)).expect("an answer") {
                SttEvent::Done { text, audio_secs } => return (text, audio_secs, partials),
                SttEvent::Partial { .. } => partials += 1,
                SttEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    }

    fn plain(s: &str) -> String {
        s.to_lowercase().chars().filter(|c| c.is_alphanumeric() || *c == ' ').collect()
    }

    fn engine(live: bool) -> LocalStt {
        LocalStt::start(dir().join(MODEL_FILE), dir().join(VAD_FILE), live).unwrap()
    }

    #[test]
    fn recognises_commands_live_and_in_one_pass() {
        for live in [true, false] {
            let e = engine(live);
            let s = e.begin(&["Glide".into()]);
            assert!(!s.ends_itself());
            let pcm = clip("click-the-blue-button.wav");
            say(&s, &pcm);
            let (text, secs, partials) = done(&s);
            assert_eq!(plain(&text), "click the blue button", "live {live}");
            assert!((secs - pcm.len() as f64 / RATE).abs() < 0.01);
            assert!(!live || partials > 0, "words appear while talking");
            // The same engine takes the next utterance; one-word commands work.
            let s = e.begin(&[]);
            say(&s, &clip("stop.wav"));
            assert_eq!(plain(&done(&s).0), "stop", "live {live}");
        }
    }

    #[test]
    fn carrying_on_after_a_pause_keeps_the_earlier_words() {
        let e = engine(true);
        let s = e.begin(&[]);
        say(&s, &clip("click-the-blue-button.wav"));
        assert_eq!(plain(&done(&s).0), "click the blue button");
        say(&s, &clip("close-this-tab.wav"));
        assert_eq!(plain(&done(&s).0), "click the blue button close this tab");
    }

    #[test]
    fn silence_gives_no_words_and_a_dropped_utterance_frees_the_engine() {
        let e = engine(true);
        let s = e.begin(&[]);
        say(&s, &vec![0i16; 16_000]);
        assert_eq!(done(&s).0, "");
        s.send_audio(&clip("stop.wav"));
        drop(s);
        let s = e.begin(&[]);
        say(&s, &clip("stop.wav"));
        assert_eq!(plain(&done(&s).0), "stop");
    }

    #[test]
    fn missing_or_broken_files_are_reported() {
        assert!(LocalStt::open(Path::new("/nonexistent")).is_none());
        let bad = dir().join("bad.tzf");
        std::fs::write(&bad, b"not a model").unwrap();
        let e = LocalStt::start(bad, dir().join(VAD_FILE), true).unwrap();
        let s = e.begin(&[]);
        assert!(matches!(s.events.recv_timeout(Duration::from_secs(10)), Ok(SttEvent::Error(_))));
    }

    #[test]
    fn the_self_test_hears_its_recording() {
        let r = check(dir());
        assert!(r.contains("heard \"Open YouTube.\""), "{r}");
        assert!(check(Path::new("/nonexistent")).contains("not installed"));
    }

    #[test]
    fn english_only() {
        assert!(LocalStt::supports("en") && LocalStt::supports("en-GB") && LocalStt::supports(""));
        assert!(!LocalStt::supports("es") && !LocalStt::supports("multi"));
    }
}
