//! Voice activity detection, endpointing and echo-aware barge-in.
//!
//! The default detector is an adaptive energy VAD: a few multiply-adds per
//! sample, so it runs continuously on a Core 2 class CPU at well under 1%.
//! A neural VAD (Silero) can be plugged in through the [`Vad`] trait.

pub const SAMPLE_RATE: u32 = 16_000;
/// 20 ms frames.
pub const FRAME: usize = 320;

pub trait Vad: Send {
    /// Speech probability for one 20 ms frame of 16 kHz mono audio.
    fn process(&mut self, frame: &[i16]) -> f32;
    fn reset(&mut self);
    fn name(&self) -> &'static str;
}

pub fn rms(frame: &[i16]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    let s: f64 = frame.iter().map(|&v| (v as f64) * (v as f64)).sum();
    ((s / frame.len() as f64).sqrt()) as f32
}

pub fn dbfs(rms: f32) -> f32 {
    20.0 * (rms.max(1.0) / 32768.0).log10()
}

/// Frames that set the first noise floor (200 ms), and the loudest it may be.
const FLOOR_FRAMES: u64 = 10;
const FLOOR_START_MAX_DB: f32 = -45.0;

/// Adaptive-noise-floor energy VAD with a zero-crossing sanity check
/// (rejects hiss and DC thumps).
pub struct EnergyVad {
    floor_db: f32,
    /// dB above the noise floor that counts as clear speech.
    pub margin_db: f32,
    frames: u64,
    quietest_db: f32,
}

impl Default for EnergyVad {
    fn default() -> Self {
        EnergyVad { floor_db: -60.0, margin_db: 10.0, frames: 0, quietest_db: 0.0 }
    }
}

impl Vad for EnergyVad {
    fn process(&mut self, frame: &[i16]) -> f32 {
        let db = dbfs(rms(frame));
        self.frames += 1;
        // Floor follows quiet frames quickly downward, rises slowly so speech
        // does not drag it up.
        if self.frames <= FLOOR_FRAMES {
            // The user may already be talking when the microphone opens: take
            // the quietest moment so far, and never a level as loud as a voice.
            self.quietest_db = if self.frames == 1 { db } else { self.quietest_db.min(db) };
            self.floor_db = self.quietest_db.min(FLOOR_START_MAX_DB);
        } else if db < self.floor_db {
            self.floor_db = self.floor_db * 0.9 + db * 0.1;
        } else {
            self.floor_db += 0.02 * (db - self.floor_db).min(6.0);
        }
        self.floor_db = self.floor_db.clamp(-85.0, -25.0);
        let zc = frame.windows(2).filter(|w| (w[0] >= 0) != (w[1] >= 0)).count() as f32 / frame.len().max(1) as f32;
        // Voiced speech: ~0.02-0.25 crossings/sample at 16 kHz. Hiss is higher.
        let zc_ok = if zc > 0.45 { 0.3 } else { 1.0 };
        let x = (db - (self.floor_db + self.margin_db)) / 3.0;
        let p = 1.0 / (1.0 + (-x).exp());
        p * zc_ok
    }
    fn reset(&mut self) {
        self.frames = 0;
        self.floor_db = -60.0;
    }
    fn name(&self) -> &'static str {
        "energy"
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VadEvent {
    SpeechStart,
    SpeechEnd,
}

#[derive(Clone, Copy, Debug)]
pub struct EndpointConfig {
    pub on: f32,
    pub off: f32,
    /// Consecutive speech frames to start (60 ms).
    pub start_frames: u32,
    /// Silence needed to end an utterance.
    pub end_ms: u32,
    /// Ignore blips shorter than this.
    pub min_speech_ms: u32,
}

impl Default for EndpointConfig {
    fn default() -> Self {
        EndpointConfig { on: 0.6, off: 0.35, start_frames: 3, end_ms: 800, min_speech_ms: 180 }
    }
}

/// Hysteresis endpointer + pre-roll buffer so the first syllable reaches STT
/// even though the cloud stream opens only after speech is detected.
pub struct Endpointer {
    pub cfg: EndpointConfig,
    in_speech: bool,
    above: u32,
    silence_ms: u32,
    speech_ms: u32,
    preroll: std::collections::VecDeque<Vec<i16>>,
    preroll_frames: usize,
}

impl Endpointer {
    pub fn new(cfg: EndpointConfig) -> Self {
        Endpointer { cfg, in_speech: false, above: 0, silence_ms: 0, speech_ms: 0, preroll: Default::default(), preroll_frames: 20 }
    }
    /// Silence so far inside the current utterance (0 outside speech).
    pub fn silence_ms(&self) -> u32 {
        if self.in_speech {
            self.silence_ms
        } else {
            0
        }
    }
    pub fn in_speech(&self) -> bool {
        self.in_speech
    }
    /// Returns an event, if any. On SpeechStart, `take_preroll` yields the
    /// ~400 ms of audio that preceded detection.
    pub fn push(&mut self, frame: &[i16], p: f32) -> Option<VadEvent> {
        let ms = (frame.len() as u32 * 1000) / SAMPLE_RATE;
        if !self.in_speech {
            self.preroll.push_back(frame.to_vec());
            while self.preroll.len() > self.preroll_frames {
                self.preroll.pop_front();
            }
            if p >= self.cfg.on {
                self.above += 1;
                if self.above >= self.cfg.start_frames {
                    self.in_speech = true;
                    self.silence_ms = 0;
                    self.speech_ms = self.above * ms;
                    return Some(VadEvent::SpeechStart);
                }
            } else {
                self.above = 0;
            }
            None
        } else {
            if p < self.cfg.off {
                self.silence_ms += ms;
            } else {
                self.silence_ms = 0;
                self.speech_ms += ms;
            }
            if self.silence_ms >= self.cfg.end_ms {
                self.in_speech = false;
                self.above = 0;
                return Some(VadEvent::SpeechEnd);
            }
            None
        }
    }
    pub fn take_preroll(&mut self) -> Vec<i16> {
        self.preroll.drain(..).flatten().collect()
    }
    pub fn speech_ms(&self) -> u32 {
        self.speech_ms
    }
    pub fn was_long_enough(&self) -> bool {
        self.speech_ms >= self.cfg.min_speech_ms
    }
    pub fn reset(&mut self) {
        self.in_speech = false;
        self.above = 0;
        self.silence_ms = 0;
        self.speech_ms = 0;
        self.preroll.clear();
    }
}

/// Decides whether microphone energy while Glide is talking is the user
/// interrupting, or Glide's own voice leaking from the speakers.
///
/// It learns the speaker->mic coupling (echo path gain) while Glide speaks and
/// the user is quiet, then requires the mic to be clearly louder than the
/// predicted echo for ~120 ms. With headphones the coupling is ~0 and barge-in
/// is instant.
pub struct EchoGate {
    coupling: f32,
    play_hist: std::collections::VecDeque<f32>,
    hot: u32,
    pub ratio: f32,
    pub frames_needed: u32,
}

impl Default for EchoGate {
    fn default() -> Self {
        EchoGate { coupling: 0.3, play_hist: Default::default(), hot: 0, ratio: 2.5, frames_needed: 6 }
    }
}

impl EchoGate {
    /// `play_rms`: RMS of the audio being played during this 20 ms frame.
    /// Returns true when a barge-in is detected.
    pub fn push(&mut self, mic_rms: f32, play_rms: f32, vad_p: f32) -> bool {
        self.play_hist.push_back(play_rms);
        while self.play_hist.len() > 15 {
            // ~300 ms covers output + input buffering delay
            self.play_hist.pop_front();
        }
        let env = self.play_hist.iter().cloned().fold(0.0f32, f32::max);
        let predicted = self.coupling * env;
        let threshold = predicted * self.ratio + 300.0;
        if mic_rms > threshold && vad_p > 0.5 {
            self.hot += 1;
        } else {
            self.hot = 0;
            if env > 500.0 {
                // Learn coupling only from frames that look like pure echo.
                let c = (mic_rms / env).min(2.0);
                self.coupling = self.coupling * 0.97 + c * 0.03;
            }
        }
        self.hot >= self.frames_needed
    }
    pub fn reset_hot(&mut self) {
        self.hot = 0;
    }
    pub fn coupling(&self) -> f32 {
        self.coupling
    }
}

/// Words a request does not end on: after them, wait longer before
/// deciding the user has finished ("open YouTube and ...").
const DANGLING: &[&str] = &[
    "and", "then", "to", "the", "a", "an", "play", "open", "search", "for", "with", "of", "on", "in", "at", "from", "into", "um", "uh", "like", "so", "but", "or", "my", "your", "can", "could", "would", "please", "go", "also", "type", "write", "send", "find", "look", "call", "is", "are", "what's", "whats", "what", "how", "where", "who", "which", "if", "about", "this", "that",
];

/// Silence (ms) that ends an utterance, given the words heard so far:
/// shorter when the sentence is clearly finished, longer when it stops on a
/// word that needs a continuation. `normal` is the configured endpoint.
pub fn end_of_turn_ms(text: &str, normal: u32) -> u32 {
    let t = text.trim();
    if t.is_empty() {
        return normal;
    }
    let last = t.split_whitespace().last().unwrap_or("").to_lowercase();
    let word = last.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
    let punct_end = t.ends_with('.') || t.ends_with('?') || t.ends_with('!');
    if DANGLING.contains(&word) && !t.ends_with('?') {
        return (normal as f32 * 1.9) as u32;
    }
    if punct_end && t.split_whitespace().count() >= 2 {
        return ((normal as f32 * 0.7) as u32).max(450);
    }
    normal
}

/// Does this utterance continue the previous one ("and play The Weeknd")?
pub fn is_continuation(text: &str) -> bool {
    let n = text.trim().to_lowercase();
    ["and ", "and then ", "then ", "also ", "plus ", "after that "].iter().any(|p| n.starts_with(p))
}

#[cfg(test)]
mod tests {
    #[test]
    fn end_of_turn_adapts_to_the_words() {
        assert_eq!(super::end_of_turn_ms("open youtube and", 800), 1520);
        assert_eq!(super::end_of_turn_ms("Open YouTube.", 800), 560);
        assert_eq!(super::end_of_turn_ms("open youtube", 800), 800);
        assert_eq!(super::end_of_turn_ms("", 800), 800);
        assert!(super::is_continuation("And play The Weeknd."));
        assert!(!super::is_continuation("Android settings"));
    }

    use super::*;

    fn tone(amp: f32, freq: f32, n: usize, phase0: usize) -> Vec<i16> {
        (0..n).map(|i| (amp * (2.0 * std::f32::consts::PI * freq * (i + phase0) as f32 / 16000.0).sin()) as i16).collect()
    }
    fn noise(amp: f32, n: usize, seed: &mut u32) -> Vec<i16> {
        (0..n)
            .map(|_| {
                *seed ^= *seed << 13;
                *seed ^= *seed >> 17;
                *seed ^= *seed << 5;
                ((*seed as f32 / u32::MAX as f32 - 0.5) * 2.0 * amp) as i16
            })
            .collect()
    }

    #[test]
    fn detects_speech_like_burst_and_endpoint() {
        let mut v = EnergyVad::default();
        let mut ep = Endpointer::new(EndpointConfig::default());
        let mut seed = 7u32;
        let mut events = vec![];
        // 1 s room noise, 1 s "voice" (220 Hz + harmonics), 1 s noise.
        for f in 0..150 {
            let frame = if (50..100).contains(&f) {
                let a = tone(6000.0, 220.0, FRAME, f * FRAME);
                let b = tone(2000.0, 660.0, FRAME, f * FRAME);
                a.iter().zip(&b).map(|(x, y)| x.saturating_add(*y)).collect()
            } else {
                noise(150.0, FRAME, &mut seed)
            };
            let p = v.process(&frame);
            if let Some(e) = ep.push(&frame, p) {
                events.push((f, e));
            }
        }
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(events[0].1, VadEvent::SpeechStart);
        assert!(events[0].0 >= 52 && events[0].0 <= 55);
        assert_eq!(events[1].1, VadEvent::SpeechEnd);
        assert!(events[1].0 >= 100 + 38 && events[1].0 <= 100 + 44, "{events:?}");
        assert!(ep.was_long_enough());
    }

    #[test]
    fn hears_a_user_who_is_already_talking_when_the_mic_opens() {
        for level in [1500.0, 6000.0, 12000.0] {
            let mut v = EnergyVad::default();
            let mut ep = Endpointer::new(EndpointConfig::default());
            let start = (0..50).find(|&f| {
                let frame = tone(level, 220.0, FRAME, f * FRAME);
                let p = v.process(&frame);
                ep.push(&frame, p) == Some(VadEvent::SpeechStart)
            });
            assert!(start.is_some_and(|f| f < 5), "level {level}: {start:?}");
        }
    }

    #[test]
    fn noise_alone_never_triggers() {
        let mut v = EnergyVad::default();
        let mut ep = Endpointer::new(EndpointConfig::default());
        let mut seed = 99u32;
        for _ in 0..500 {
            let f = noise(400.0, FRAME, &mut seed);
            let p = v.process(&f);
            assert_eq!(ep.push(&f, p), None);
        }
    }

    #[test]
    fn echo_gate_ignores_echo_but_catches_user() {
        let mut g = EchoGate::default();
        // Glide speaks at rms 4000; speakers leak ~0.4 of it into the mic.
        for _ in 0..100 {
            assert!(!g.push(1600.0, 4000.0, 0.9));
        }
        assert!((g.coupling() - 0.4).abs() < 0.1);
        // User talks over it: mic jumps to 9000.
        let mut fired = false;
        for i in 0..10 {
            if g.push(9000.0, 4000.0, 0.95) {
                fired = true;
                assert!(i >= 5);
                break;
            }
        }
        assert!(fired);
    }
}
