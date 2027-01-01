//! Deepgram streaming speech-to-text: the session type shared by both
//! engines, and the Nova-3 engine (one connection per utterance). Flux, the
//! default engine, runs over one persistent connection in `flux.rs` and
//! hands out the same `SttSession` per turn.
//!
//! Nova:
//! A session is opened only when the local VAD hears speech (never while
//! idle), audio captured during the TLS/WebSocket handshake is queued and
//! flushed on connect (plus a pre-roll), and the stream is finalized as soon
//! as the local endpointer decides the user stopped talking.

use crossbeam_channel::{unbounded, Receiver, Sender, TryRecvError};
use serde_json::Value;
use std::time::{Duration, Instant};
use tungstenite::Message;

#[derive(Clone, Debug)]
pub struct SttConfig {
    pub api_key: String,
    pub model: String,
    pub language: String,
    pub sample_rate: u32,
    /// Boosted words (Deepgram keyterm prompting, nova-3).
    pub keyterms: Vec<String>,
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

impl SttConfig {
    pub fn url(&self) -> String {
        let mut u = format!(
            "wss://api.deepgram.com/v1/listen?model={}&language={}&encoding=linear16&sample_rate={}&channels=1&interim_results=true&smart_format=true&punctuate=true&numerals=true&endpointing=300",
            self.model, self.language, self.sample_rate
        );
        if self.model.starts_with("nova-3") {
            for k in self.keyterms.iter().filter(|k| !k.trim().is_empty()).take(20) {
                u.push_str("&keyterm=");
                u.push_str(&enc(k.trim()));
            }
        }
        u
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SttEvent {
    Connected { ms: u64 },
    /// Everything heard so far (finals + current interim), and the part of it
    /// Deepgram has finalised.
    Partial { text: String, finals: String },
    /// The final transcript after `finalize` (Nova) or Flux's EndOfTurn.
    Done { text: String, audio_secs: f64 },
    /// Flux: the user has probably finished (EagerEndOfTurn).
    EagerEnd { text: String },
    /// Flux: they carried on after an eager end (TurnResumed).
    Resumed { text: String },
    Error(String),
}

pub(crate) enum Cmd {
    Audio(Vec<i16>),
    Finalize,
    Close,
    /// Flux link only: route this turn's events here.
    Begin(Box<Sender<SttEvent>>),
    /// Flux: drop the connection and reconnect.
    Reset,
    /// Flux link only: close the persistent connection.
    Shutdown,
}

/// Assembles Deepgram `Results` messages into a running transcript.
#[derive(Default, Debug)]
pub struct TranscriptAssembler {
    finals: Vec<String>,
    interim: String,
}

impl TranscriptAssembler {
    /// Returns (text so far, finalize-response?) for a Results message.
    pub fn on_message(&mut self, v: &Value) -> Option<(String, bool)> {
        if v["type"] != "Results" {
            return None;
        }
        let t = v["channel"]["alternatives"][0]["transcript"].as_str().unwrap_or("").trim().to_string();
        if v["is_final"].as_bool().unwrap_or(false) {
            if !t.is_empty() {
                self.finals.push(t);
            }
            self.interim.clear();
        } else {
            self.interim = t;
        }
        Some((self.text(), v["from_finalize"].as_bool().unwrap_or(false)))
    }
    pub fn text(&self) -> String {
        let mut parts: Vec<&str> = self.finals.iter().map(String::as_str).collect();
        if !self.interim.is_empty() {
            parts.push(&self.interim);
        }
        parts.join(" ")
    }
    pub fn final_text(&self) -> String {
        self.finals.join(" ")
    }
}

enum Link {
    /// Nova: a connection of its own for this utterance.
    Own(Sender<Cmd>),
    /// Flux: one turn on the shared persistent connection.
    Routed(Sender<(u64, Cmd)>, u64),
}

pub struct SttSession {
    link: Link,
    pub events: Receiver<SttEvent>,
}

impl SttSession {
    /// Nova: open a connection for this utterance.
    pub fn start(cfg: SttConfig) -> SttSession {
        let (tx, rx) = unbounded::<Cmd>();
        let (etx, erx) = unbounded::<SttEvent>();
        std::thread::Builder::new()
            .name("glide-stt".into())
            .spawn(move || run(cfg, rx, etx))
            .expect("spawn stt thread");
        SttSession { link: Link::Own(tx), events: erx }
    }
    /// A session that never answers, like a dead connection (for tests).
    #[doc(hidden)]
    pub fn silent() -> (SttSession, Sender<SttEvent>) {
        let (etx, erx) = unbounded::<SttEvent>();
        (SttSession { link: Link::Own(unbounded().0), events: erx }, etx)
    }
    pub(crate) fn own(tx: Sender<Cmd>, events: Receiver<SttEvent>) -> SttSession {
        SttSession { link: Link::Own(tx), events }
    }
    pub(crate) fn routed(tx: Sender<(u64, Cmd)>, turn: u64, events: Receiver<SttEvent>) -> SttSession {
        SttSession { link: Link::Routed(tx, turn), events }
    }
    /// True for a Flux turn, which ends itself (EndOfTurn).
    pub fn ends_itself(&self) -> bool {
        matches!(self.link, Link::Routed(..))
    }
    fn send(&self, c: Cmd) {
        match &self.link {
            Link::Own(tx) => {
                let _ = tx.send(c);
            }
            Link::Routed(tx, id) => {
                let _ = tx.send((*id, c));
            }
        }
    }
    pub fn send_audio(&self, pcm: &[i16]) {
        self.send(Cmd::Audio(pcm.to_vec()));
    }
    /// The user stopped talking: flush and return the final transcript.
    pub fn finalize(&self) {
        self.send(Cmd::Finalize);
    }
    pub fn close(&self) {
        self.send(Cmd::Close);
    }
}

impl Drop for SttSession {
    fn drop(&mut self) {
        self.send(Cmd::Close);
    }
}

fn pcm_bytes(pcm: &[i16]) -> Vec<u8> {
    let mut b = Vec::with_capacity(pcm.len() * 2);
    for s in pcm {
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

fn run(cfg: SttConfig, rx: Receiver<Cmd>, etx: Sender<SttEvent>) {
    let t0 = Instant::now();
    let mut ws = match crate::ws::connect(&cfg.url(), &[("Authorization", format!("Token {}", cfg.api_key))], Duration::from_millis(15)) {
        Ok(ws) => ws,
        Err(e) => {
            let _ = etx.send(SttEvent::Error(e));
            return;
        }
    };
    let _ = etx.send(SttEvent::Connected { ms: t0.elapsed().as_millis() as u64 });
    let mut asm = TranscriptAssembler::default();
    let mut samples: u64 = 0;
    let mut finalize_at: Option<Instant> = None;
    let mut closing = false;
    let mut last_send = Instant::now();
    loop {
        // Outgoing
        loop {
            match rx.try_recv() {
                Ok(Cmd::Audio(pcm)) => {
                    samples += pcm.len() as u64;
                    if crate::ws::send(&mut ws, Message::Binary(pcm_bytes(&pcm).into())).is_err() {
                        let _ = etx.send(SttEvent::Error("speech connection dropped".into()));
                        return;
                    }
                    last_send = Instant::now();
                }
                Ok(Cmd::Finalize) => {
                    if finalize_at.is_none() {
                        let _ = crate::ws::send(&mut ws, Message::Text(r#"{"type":"Finalize"}"#.into()));
                        finalize_at = Some(Instant::now());
                    }
                }
                Ok(Cmd::Begin(_)) | Ok(Cmd::Reset) => {}
                Ok(Cmd::Close) | Ok(Cmd::Shutdown) | Err(TryRecvError::Disconnected) => {
                    closing = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        if closing {
            let _ = crate::ws::send(&mut ws, Message::Text(r#"{"type":"CloseStream"}"#.into()));
            let _ = ws.flush();
            let _ = ws.close(None);
            return;
        }
        if last_send.elapsed() > Duration::from_secs(4) {
            let _ = crate::ws::send(&mut ws, Message::Text(r#"{"type":"KeepAlive"}"#.into()));
            last_send = Instant::now();
        }
        let _ = ws.flush();
        // Incoming
        match crate::ws::try_read(&mut ws) {
            Ok(Some(Message::Text(t))) => {
                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                    if let Some((text, from_finalize)) = asm.on_message(&v) {
                        if from_finalize && finalize_at.is_some() {
                            let _ = etx.send(SttEvent::Done { text: asm.final_text(), audio_secs: samples as f64 / cfg.sample_rate as f64 });
                            finalize_at = None;
                        } else {
                            let _ = etx.send(SttEvent::Partial { text, finals: asm.final_text() });
                        }
                    }
                }
            }
            Ok(Some(Message::Close(_))) => {
                if finalize_at.is_some() {
                    let _ = etx.send(SttEvent::Done { text: asm.final_text(), audio_secs: samples as f64 / cfg.sample_rate as f64 });
                }
                return;
            }
            Ok(_) => {}
            Err(e) => {
                let _ = etx.send(SttEvent::Error(e));
                return;
            }
        }
        // Finalize should answer within a few hundred ms; don't hang on it.
        if let Some(t) = finalize_at {
            if t.elapsed() > Duration::from_millis(1500) {
                let text = if asm.final_text().is_empty() { asm.text() } else { asm.final_text() };
                let _ = etx.send(SttEvent::Done { text, audio_secs: samples as f64 / cfg.sample_rate as f64 });
                finalize_at = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn url_includes_keyterms() {
        let c = SttConfig { api_key: String::new(), model: "nova-3".into(), language: "en".into(), sample_rate: 16000, keyterms: vec!["Gmail".into(), "Eris Labs".into()] };
        let u = c.url();
        assert!(u.contains("&keyterm=Gmail&keyterm=Eris%20Labs"));
        assert!(u.contains("numerals=true"));
    }

    #[test]
    fn assembles_interim_and_finals() {
        let mut a = TranscriptAssembler::default();
        let r = |t: &str, f: bool, ff: bool| json!({"type":"Results","is_final":f,"from_finalize":ff,"channel":{"alternatives":[{"transcript":t}]}});
        assert_eq!(a.on_message(&r("open", false, false)).unwrap().0, "open");
        assert_eq!(a.on_message(&r("Open Notepad", true, false)).unwrap().0, "Open Notepad");
        assert_eq!(a.on_message(&r("and type", false, false)).unwrap().0, "Open Notepad and type");
        let (t, ff) = a.on_message(&r("and type hello.", true, true)).unwrap();
        assert_eq!(t, "Open Notepad and type hello.");
        assert!(ff);
        assert!(a.on_message(&json!({"type":"Metadata"})).is_none());
    }
}
