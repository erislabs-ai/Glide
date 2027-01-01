//! Deepgram Flux speech recognition over one persistent WebSocket.
//!
//! Verified against developers.deepgram.com (Flux quickstart, WebSocket
//! reference, state and configuration pages, December 2026):
//! * `wss://api.deepgram.com/v2/listen` (v1 does not serve Flux), header
//!   `Authorization: Token <key>`, model `flux-general-en` (or
//!   `flux-general-multi` with `language_hint`), raw `linear16` at 16 kHz.
//! * Audio goes as binary frames; 80 ms chunks are "strongly recommended".
//! * Server `TurnInfo` events: `StartOfTurn`, `Update`, `EagerEndOfTurn`,
//!   `TurnResumed`, `EndOfTurn` (with a cumulative `transcript`); `Error`.
//! * Client control: `{"type":"ForceEndTurn"}`, `{"type":"CloseStream"}`.
//! * `eager_eot_threshold` (0.3-0.9, <= `eot_threshold`) enables
//!   EagerEndOfTurn/TurnResumed; `eot_timeout_ms` (500-60000) caps silence.
//! * Billing is per second of processed audio.
//!
//! Not documented, so handled defensively: idle timeouts, keep-alive
//! messages (none exist for Flux; we send WebSocket pings, which the
//! protocol requires servers to answer), maximum connection length, and
//! what ForceEndTurn does outside a turn. The connection is opened at
//! launch, kept open while idle without sending any audio, and reopened at
//! once whenever it drops, so a turn never waits for a handshake.

use crate::stt::{Cmd, SttEvent, SttSession};
use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tungstenite::Message;

#[derive(Clone, Debug, PartialEq)]
pub struct FluxConfig {
    pub api_key: String,
    /// "en", or another language for the multilingual model.
    pub language: String,
    pub sample_rate: u32,
    pub keyterms: Vec<String>,
    /// Confidence for a final end of turn (0.5-1.0, default 0.7).
    pub eot_threshold: f32,
    /// Confidence for an eager end of turn (0.3-0.9; 0 turns eager mode off).
    pub eager_eot_threshold: f32,
    /// Silence after which a turn ends regardless (500-60000 ms).
    pub eot_timeout_ms: u32,
}

impl Default for FluxConfig {
    fn default() -> Self {
        FluxConfig { api_key: String::new(), language: "en".into(), sample_rate: 16_000, keyterms: vec![], eot_threshold: 0.7, eager_eot_threshold: 0.5, eot_timeout_ms: 2000 }
    }
}

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

impl FluxConfig {
    pub fn url(&self) -> String {
        let english = self.language.is_empty() || self.language.starts_with("en");
        let model = if english { "flux-general-en" } else { "flux-general-multi" };
        let eot = self.eot_threshold.clamp(0.5, 1.0);
        let mut u = format!("wss://api.deepgram.com/v2/listen?model={model}&encoding=linear16&sample_rate={}&eot_threshold={eot:.2}&eot_timeout_ms={}&numerals=true", self.sample_rate, self.eot_timeout_ms.clamp(500, 60_000));
        if self.eager_eot_threshold > 0.0 {
            // Must not exceed eot_threshold.
            let eager = self.eager_eot_threshold.clamp(0.3, 0.9).min(eot);
            u.push_str(&format!("&eager_eot_threshold={eager:.2}"));
        }
        if !english {
            u.push_str(&format!("&language_hint={}", enc(&self.language)));
        }
        for k in self.keyterms.iter().map(|k| k.trim()).filter(|k| !k.is_empty() && !k.contains(',')).take(20) {
            u.push_str("&keyterm=");
            u.push_str(&enc(k));
        }
        u
    }
}

/// One Flux `TurnInfo` message, reduced to what Glide uses.
#[derive(Clone, Debug, PartialEq)]
pub enum TurnEvent {
    Start(String),
    Update(String),
    Eager(String),
    Resumed(String),
    End(String),
}

/// Parse a server text message. `Err` carries a server error description.
pub fn parse(text: &str) -> Result<Option<TurnEvent>, String> {
    parse_indexed(text).map(|o| o.map(|(e, _)| e))
}

/// Like `parse`, with Flux's `turn_index` when present.
pub fn parse_indexed(text: &str) -> Result<Option<(TurnEvent, Option<u64>)>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("bad message from Flux: {e}"))?;
    match v["type"].as_str().unwrap_or("") {
        "TurnInfo" => {
            let t = v["transcript"].as_str().unwrap_or("").trim().to_string();
            let idx = v["turn_index"].as_u64();
            Ok(match v["event"].as_str().unwrap_or("") {
                "StartOfTurn" => Some(TurnEvent::Start(t)),
                "Update" => Some(TurnEvent::Update(t)),
                "EagerEndOfTurn" => Some(TurnEvent::Eager(t)),
                "TurnResumed" => Some(TurnEvent::Resumed(t)),
                "EndOfTurn" => Some(TurnEvent::End(t)),
                _ => None, // open enum: ignore what we do not know
            }
            .map(|e| (e, idx)))
        }
        "Error" => Err(format!("{} {}", v["code"].as_str().unwrap_or("error"), v["description"].as_str().unwrap_or("")).trim().to_string()),
        _ => Ok(None), // Connected, Warning, ConfigureSuccess...
    }
}

/// The socket the loop talks through (a real WebSocket, or a fake in tests).
pub(crate) trait Conn: Send {
    fn send_msg(&mut self, m: Message) -> Result<(), String>;
    fn read_msg(&mut self) -> Result<Option<Message>, String>;
    fn flush_out(&mut self);
    fn shut(&mut self);
}

impl Conn for crate::ws::Ws {
    fn send_msg(&mut self, m: Message) -> Result<(), String> {
        crate::ws::send(self, m)
    }
    fn read_msg(&mut self) -> Result<Option<Message>, String> {
        crate::ws::try_read(self)
    }
    fn flush_out(&mut self) {
        let _ = self.flush();
    }
    fn shut(&mut self) {
        let _ = self.close(None);
        let _ = self.flush();
    }
}

type Connector = Box<dyn FnMut(&FluxConfig) -> Result<Box<dyn Conn>, String> + Send>;

/// How quickly a silent or stuck connection is given up on.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timing {
    /// Nothing received for this long: send a WebSocket ping.
    pub ping_after: Duration,
    /// Still nothing this long after the ping: the connection is dead.
    pub dead_after: Duration,
    /// ForceEndTurn sent and no EndOfTurn within this: reconnect.
    pub end_wait: Duration,
    /// An abandoned Flux turn's events are dropped for at most this long.
    pub discard_max: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing { ping_after: Duration::from_secs(4), dead_after: Duration::from_secs(4), end_wait: Duration::from_secs(3), discard_max: Duration::from_secs(3) }
    }
}

/// Live statistics, for the performance report and tests.
#[derive(Default, Debug)]
pub struct FluxStats {
    pub connected: AtomicBool,
    pub connects: AtomicU64,
    pub reconnects: AtomicU64,
    pub last_connect_ms: AtomicU64,
}

/// The persistent link. Create once at launch; `begin_turn` per utterance.
pub struct FluxLink {
    tx: Sender<(u64, Cmd)>,
    next_turn: AtomicU64,
    pub stats: Arc<FluxStats>,
    running: Arc<AtomicBool>,
}

impl FluxLink {
    pub fn start(cfg: FluxConfig) -> FluxLink {
        Self::start_with(
            cfg,
            Box::new(|c: &FluxConfig| crate::ws::connect(&c.url(), &[("Authorization", format!("Token {}", c.api_key))], Duration::from_millis(10)).map(|w| Box::new(w) as Box<dyn Conn>)),
        )
    }

    pub(crate) fn start_with(cfg: FluxConfig, connector: Connector) -> FluxLink {
        Self::start_timed(cfg, connector, Timing::default())
    }

    pub(crate) fn start_timed(cfg: FluxConfig, connector: Connector, timing: Timing) -> FluxLink {
        let (tx, rx) = unbounded::<(u64, Cmd)>();
        let stats = Arc::new(FluxStats::default());
        let st = stats.clone();
        let running = Arc::new(AtomicBool::new(true));
        let r = running.clone();
        std::thread::Builder::new()
            .name("glide-flux".into())
            .spawn(move || {
                // Cleared however the thread ends (panics included), so the
                // app can tell the link is gone and open a new one.
                struct Alive(Arc<AtomicBool>);
                impl Drop for Alive {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::SeqCst);
                    }
                }
                let _alive = Alive(r);
                run(cfg, rx, st, connector, timing)
            })
            .expect("spawn flux thread");
        FluxLink { tx, next_turn: AtomicU64::new(1), stats, running }
    }

    /// The link's thread is still running.
    pub fn alive(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Drop the connection and open a fresh one (used when a turn stalled).
    pub fn reset(&self) {
        let _ = self.tx.send((0, Cmd::Reset));
    }

    pub fn is_connected(&self) -> bool {
        self.stats.connected.load(Ordering::SeqCst)
    }

    /// Start routing this utterance. Audio flows only between this call and
    /// the session's end (EndOfTurn, `finalize`, or drop): never while idle.
    pub fn begin_turn(&self) -> SttSession {
        let id = self.next_turn.fetch_add(1, Ordering::SeqCst);
        let (etx, erx) = unbounded::<SttEvent>();
        let _ = self.tx.send((id, Cmd::Begin(Box::new(etx))));
        SttSession::routed(self.tx.clone(), id, erx)
    }
}

impl Drop for FluxLink {
    fn drop(&mut self) {
        let _ = self.tx.send((0, Cmd::Shutdown));
    }
}

/// 80 ms at 16 kHz.
fn chunk_samples(rate: u32) -> usize {
    (rate as usize * 80) / 1000
}

fn pcm_bytes(pcm: &[i16]) -> Vec<u8> {
    let mut b = Vec::with_capacity(pcm.len() * 2);
    for s in pcm {
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

struct Turn {
    id: u64,
    events: Sender<SttEvent>,
    samples: u64,
    begun: Instant,
    announced: bool,
    ended: bool,
    /// ForceEndTurn sent: later audio would only open a new Flux turn.
    finalized: bool,
    force_sent: bool,
    force_at: Option<Instant>,
}

fn run(cfg: FluxConfig, rx: Receiver<(u64, Cmd)>, stats: Arc<FluxStats>, mut connector: Connector, timing: Timing) {
    let mut ws: Option<Box<dyn Conn>> = None;
    let mut backoff = Duration::from_millis(250);
    let mut next_attempt = Instant::now();
    let mut turn: Option<Turn> = None;
    let mut pending: Vec<i16> = vec![]; // audio waiting for a connection or a full chunk
    // A Flux turn we abandoned (its index if known, and when): its late
    // events are dropped, but never for long, and never another turn's.
    let mut abandoned: Option<(Option<u64>, Instant)> = None;
    let mut flux_in_turn = false;
    let mut flux_turn: Option<u64> = None;
    // Liveness counts only what the server sends: audio going out proves
    // nothing about a connection that died while the PC slept.
    let mut last_rx = Instant::now();
    let mut ping_sent: Option<Instant> = None;
    let chunk = chunk_samples(cfg.sample_rate);

    let send_err = |turn: &mut Option<Turn>, e: String| {
        if let Some(t) = turn.as_ref() {
            if !t.ended {
                let _ = t.events.send(SttEvent::Error(e));
            }
        }
        *turn = None;
    };

    loop {
        // ---- connection upkeep ----
        if ws.is_none() && Instant::now() >= next_attempt {
            let t0 = Instant::now();
            match connector(&cfg) {
                Ok(s) => {
                    ws = Some(s);
                    let ms = t0.elapsed().as_millis() as u64;
                    stats.last_connect_ms.store(ms, Ordering::SeqCst);
                    if stats.connects.fetch_add(1, Ordering::SeqCst) > 0 {
                        stats.reconnects.fetch_add(1, Ordering::SeqCst);
                    }
                    stats.connected.store(true, Ordering::SeqCst);
                    backoff = Duration::from_millis(250);
                    abandoned = None;
                    flux_in_turn = false;
                    flux_turn = None;
                    last_rx = Instant::now();
                    ping_sent = None;
                    if let Some(t) = turn.as_mut() {
                        if !t.announced {
                            let _ = t.events.send(SttEvent::Connected { ms: t.begun.elapsed().as_millis() as u64 });
                            t.announced = true;
                        }
                    }
                }
                Err(e) => {
                    stats.connected.store(false, Ordering::SeqCst);
                    next_attempt = Instant::now() + backoff;
                    backoff = (backoff * 2).min(Duration::from_secs(8));
                    // A turn waiting on a dead network should hear about it.
                    if turn.as_ref().map(|t| t.begun.elapsed() > Duration::from_secs(4)).unwrap_or(false) {
                        send_err(&mut turn, format!("speech connection: {e}"));
                        pending.clear();
                    }
                }
            }
        }

        // ---- commands ----
        let timeout = if ws.is_some() { Duration::from_millis(if turn.is_some() { 5 } else { 50 }) } else { Duration::from_millis(50) };
        let mut cmds = vec![];
        match rx.recv_timeout(timeout) {
            Ok(c) => {
                cmds.push(c);
                while let Ok(c) = rx.try_recv() {
                    cmds.push(c);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        for (id, cmd) in cmds {
            match cmd {
                Cmd::Shutdown => {
                    if let Some(s) = ws.as_mut() {
                        let _ = s.send_msg(Message::Text(r#"{"type":"CloseStream"}"#.into()));
                        s.flush_out();
                        s.shut();
                    }
                    return;
                }
                Cmd::Begin(etx) => {
                    // A new utterance replaces any previous one.
                    if turn.as_ref().map(|t| !t.ended).unwrap_or(false) && flux_in_turn {
                        if let Some(s) = ws.as_mut() {
                            let _ = s.send_msg(Message::Text(r#"{"type":"ForceEndTurn"}"#.into()));
                        }
                        abandoned = Some((flux_turn, Instant::now()));
                    }
                    pending.clear();
                    let connected = ws.is_some();
                    if connected {
                        let _ = etx.send(SttEvent::Connected { ms: 0 });
                    }
                    turn = Some(Turn { id, events: *etx, samples: 0, begun: Instant::now(), announced: connected, ended: false, finalized: false, force_sent: false, force_at: None });
                }
                Cmd::Audio(pcm) => {
                    if turn.as_ref().map(|t| t.id == id && !t.ended && !t.finalized).unwrap_or(false) {
                        if let Some(t) = turn.as_mut() {
                            t.samples += pcm.len() as u64;
                        }
                        pending.extend_from_slice(&pcm);
                    }
                }
                Cmd::Finalize => {
                    // The user stopped long ago and Flux has not ended the
                    // turn: end it on what was heard.
                    // (Sent below, once connected, after the last audio.)
                    if let Some(t) = turn.as_mut().filter(|t| t.id == id && !t.ended) {
                        t.finalized = true;
                    }
                }
                Cmd::Reset => {
                    if let Some(s) = ws.as_mut() {
                        s.shut();
                    }
                    ws = None;
                    stats.connected.store(false, Ordering::SeqCst);
                    next_attempt = Instant::now();
                    send_err(&mut turn, "speech connection reset".into());
                    pending.clear();
                }
                Cmd::Close => {
                    if turn.as_ref().map(|t| t.id == id).unwrap_or(false) {
                        let unfinished = turn.as_ref().map(|t| !t.ended).unwrap_or(false);
                        if unfinished && flux_in_turn {
                            if let Some(s) = ws.as_mut() {
                                let _ = s.send_msg(Message::Text(r#"{"type":"ForceEndTurn"}"#.into()));
                            }
                            abandoned = Some((flux_turn, Instant::now()));
                        }
                        turn = None;
                        pending.clear();
                    }
                }
            }
        }

        let Some(sock) = ws.as_mut() else { continue };

        // ---- audio out, in 80 ms chunks ----
        let mut dead: Option<String> = None;
        while pending.len() >= chunk {
            let rest = pending.split_off(chunk);
            if let Err(e) = sock.send_msg(Message::Binary(pcm_bytes(&pending).into())) {
                dead = Some(e);
                break;
            }
            pending = rest;
        }

        if dead.is_none() {
            if let Some(t) = turn.as_mut().filter(|t| t.finalized && !t.force_sent && !t.ended) {
                let mut r = Ok(());
                if !pending.is_empty() {
                    r = sock.send_msg(Message::Binary(pcm_bytes(&pending).into()));
                    pending.clear();
                }
                if r.is_ok() {
                    r = sock.send_msg(Message::Text(r#"{"type":"ForceEndTurn"}"#.into()));
                }
                t.force_sent = true;
                t.force_at = Some(Instant::now());
                if let Err(e) = r {
                    dead = Some(e);
                }
            }
        }

        // ---- keep-alive: a WebSocket ping whenever the server has been
        // quiet for a while (idle or not); never audio ----
        if dead.is_none() {
            if ping_sent.is_none() && last_rx.elapsed() > timing.ping_after {
                if let Err(e) = sock.send_msg(Message::Ping(Vec::new().into())) {
                    dead = Some(e);
                }
                ping_sent = Some(Instant::now());
            } else if let Some(p) = ping_sent {
                if p.elapsed() > timing.dead_after {
                    dead = Some("no answer to keep-alive".into());
                }
            }
            // We asked Flux to end the turn and it has not: start over.
            if turn.as_ref().and_then(|t| t.force_at).map(|f| f.elapsed() > timing.end_wait).unwrap_or(false) {
                dead = Some("no end of turn from Flux".into());
            }
            if abandoned.map(|(_, at)| at.elapsed() > timing.discard_max).unwrap_or(false) {
                abandoned = None;
            }
            sock.flush_out();
        }

        // ---- messages in ----
        if dead.is_none() {
            for _ in 0..8 {
                match sock.read_msg() {
                    Ok(Some(Message::Text(t))) => {
                        last_rx = Instant::now();
                        ping_sent = None;
                        match parse_indexed(&t) {
                            Ok(Some((ev, idx))) => {
                                let end = matches!(ev, TurnEvent::End(_));
                                flux_in_turn = !end;
                                if idx.is_some() {
                                    flux_turn = idx;
                                }
                                if let Some((gone, _)) = abandoned {
                                    // Late events of the abandoned turn: drop them. With
                                    // turn indexes, a newer turn is never dropped.
                                    let same = match (gone, idx) {
                                        (Some(g), Some(i)) => i <= g,
                                        _ => true,
                                    };
                                    if same {
                                        if end {
                                            abandoned = None;
                                        }
                                        continue;
                                    }
                                    abandoned = None;
                                }
                                if let Some(tr) = turn.as_mut().filter(|t| !t.ended) {
                                    let secs = tr.samples as f64 / cfg.sample_rate as f64;
                                    let out = match ev {
                                        TurnEvent::Start(s) | TurnEvent::Update(s) => SttEvent::Partial { text: s, finals: String::new() },
                                        TurnEvent::Eager(s) => SttEvent::EagerEnd { text: s },
                                        TurnEvent::Resumed(s) => SttEvent::Resumed { text: s },
                                        TurnEvent::End(s) => {
                                            tr.ended = true;
                                            SttEvent::Done { text: s, audio_secs: secs }
                                        }
                                    };
                                    let _ = tr.events.send(out);
                                    if tr.ended {
                                        // The turn is over: no more audio for it, and
                                        // dropping its sender ends the listener.
                                        pending.clear();
                                        turn = None;
                                    }
                                }
                            }
                            Ok(None) => {}
                            Err(e) => {
                                dead = Some(e);
                                break;
                            }
                        }
                    }
                    Ok(Some(Message::Pong(_))) | Ok(Some(Message::Ping(_))) | Ok(Some(Message::Binary(_))) | Ok(Some(Message::Frame(_))) => {
                        last_rx = Instant::now();
                        ping_sent = None;
                    }
                    Ok(Some(Message::Close(_))) => {
                        dead = Some("Flux closed the connection".into());
                        break;
                    }
                    Ok(None) => break,
                    Err(e) => {
                        dead = Some(e);
                        break;
                    }
                }
            }
        }

        if let Some(e) = dead {
            // Reconnect right away; the turn in progress (if any) fails over
            // to an error so the orchestrator can recover.
            ws = None;
            stats.connected.store(false, Ordering::SeqCst);
            next_attempt = Instant::now();
            if turn.as_ref().map(|t| !t.ended).unwrap_or(false) {
                send_err(&mut turn, format!("speech connection dropped: {e}"));
            }
            pending.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_follows_the_flux_reference() {
        let c = FluxConfig { keyterms: vec!["Glide".into(), "Eris Labs".into(), "a,b".into()], ..Default::default() };
        let u = c.url();
        assert!(u.starts_with("wss://api.deepgram.com/v2/listen?model=flux-general-en&encoding=linear16&sample_rate=16000"));
        assert!(u.contains("eot_threshold=0.70") && u.contains("eager_eot_threshold=0.50") && u.contains("eot_timeout_ms=2000"));
        assert!(u.contains("&keyterm=Glide&keyterm=Eris%20Labs") && !u.contains("a%2Cb"));
        // Eager never above the final threshold; out-of-range values clamp.
        let c = FluxConfig { eot_threshold: 0.6, eager_eot_threshold: 0.95, eot_timeout_ms: 10, ..Default::default() };
        let u = c.url();
        assert!(u.contains("eager_eot_threshold=0.60") && u.contains("eot_timeout_ms=500"));
        let c = FluxConfig { eager_eot_threshold: 0.0, language: "es".into(), ..Default::default() };
        let u = c.url();
        assert!(u.contains("model=flux-general-multi") && u.contains("language_hint=es") && !u.contains("eager"));
    }

    #[test]
    fn parses_turn_events() {
        let m = |ev: &str, t: &str| format!(r#"{{"type":"TurnInfo","request_id":"r","sequence_id":3,"event":"{ev}","turn_index":0,"audio_window_start":0.0,"audio_window_end":1.2,"transcript":"{t}","words":[],"end_of_turn_confidence":0.8}}"#);
        assert_eq!(parse(&m("StartOfTurn", "Open")).unwrap(), Some(TurnEvent::Start("Open".into())));
        assert_eq!(parse(&m("Update", "Open Notepad")).unwrap(), Some(TurnEvent::Update("Open Notepad".into())));
        assert_eq!(parse(&m("EagerEndOfTurn", "Open Notepad.")).unwrap(), Some(TurnEvent::Eager("Open Notepad.".into())));
        assert_eq!(parse(&m("TurnResumed", "Open Notepad and")).unwrap(), Some(TurnEvent::Resumed("Open Notepad and".into())));
        assert_eq!(parse(&m("EndOfTurn", "Open Notepad and type hi.")).unwrap(), Some(TurnEvent::End("Open Notepad and type hi.".into())));
        assert_eq!(parse(&m("SomethingNew", "x")).unwrap(), None);
        assert_eq!(parse(r#"{"type":"Connected","request_id":"r","sequence_id":0}"#).unwrap(), None);
        assert!(parse(r#"{"type":"Error","sequence_id":9,"code":"INTERNAL_SERVER_ERROR","description":"oops"}"#).is_err());
    }

    use std::sync::Mutex;

    struct FakeConn {
        sent: Arc<Mutex<Vec<Message>>>,
        inbox: Receiver<Result<Message, String>>,
    }
    impl Conn for FakeConn {
        fn send_msg(&mut self, m: Message) -> Result<(), String> {
            self.sent.lock().unwrap().push(m);
            Ok(())
        }
        fn read_msg(&mut self) -> Result<Option<Message>, String> {
            match self.inbox.try_recv() {
                Ok(Ok(m)) => Ok(Some(m)),
                Ok(Err(e)) => Err(e),
                Err(_) => Ok(None),
            }
        }
        fn flush_out(&mut self) {}
        fn shut(&mut self) {}
    }

    fn turn_info(ev: &str, t: &str) -> Message {
        Message::Text(format!(r#"{{"type":"TurnInfo","event":"{ev}","transcript":"{t}"}}"#).into())
    }

    fn wait<T>(r: &Receiver<T>) -> T {
        r.recv_timeout(Duration::from_secs(2)).expect("event")
    }

    #[test]
    fn one_connection_serves_turns_sends_no_idle_audio_and_reconnects() {
        let sent = Arc::new(Mutex::new(Vec::<Message>::new()));
        let (srv_tx, srv_rx) = unbounded::<Sender<Result<Message, String>>>();
        let s2 = sent.clone();
        let link = FluxLink::start_with(
            FluxConfig { api_key: "k".into(), ..Default::default() },
            Box::new(move |_c: &FluxConfig| {
                let (tx, rx) = unbounded();
                srv_tx.send(tx).unwrap();
                Ok(Box::new(FakeConn { sent: s2.clone(), inbox: rx }) as Box<dyn Conn>)
            }),
        );
        let server = wait(&srv_rx);
        let t0 = Instant::now();
        while !link.is_connected() && t0.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(link.is_connected(), "connects at launch, before anyone speaks");
        std::thread::sleep(Duration::from_millis(300));
        let binaries = |s: &Arc<Mutex<Vec<Message>>>| s.lock().unwrap().iter().filter(|m| matches!(m, Message::Binary(_))).map(|m| m.len()).collect::<Vec<_>>();
        assert!(binaries(&sent).is_empty(), "no audio while idle");

        // A turn: already connected, so no handshake wait.
        let turn = link.begin_turn();
        assert!(turn.ends_itself());
        assert_eq!(wait(&turn.events), SttEvent::Connected { ms: 0 });
        turn.send_audio(&vec![0i16; 3200]); // 200 ms
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(binaries(&sent), vec![2560, 2560], "80 ms chunks; the rest waits for a full chunk");
        server.send(Ok(turn_info("Update", "open"))).unwrap();
        server.send(Ok(turn_info("EagerEndOfTurn", "open notepad"))).unwrap();
        server.send(Ok(turn_info("EndOfTurn", "open notepad"))).unwrap();
        assert_eq!(wait(&turn.events), SttEvent::Partial { text: "open".into(), finals: String::new() });
        assert_eq!(wait(&turn.events), SttEvent::EagerEnd { text: "open notepad".into() });
        match wait(&turn.events) {
            SttEvent::Done { text, audio_secs } => {
                assert_eq!(text, "open notepad");
                assert!((audio_secs - 0.2).abs() < 1e-6);
            }
            e => panic!("{e:?}"),
        }
        // The turn is over: its listener ends and later audio goes nowhere.
        assert!(turn.events.recv_timeout(Duration::from_millis(300)).is_err());
        turn.send_audio(&vec![0i16; 3200]);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(binaries(&sent).len(), 2, "no audio after EndOfTurn");
        drop(turn);

        // The connection drops between turns: it is reopened at once.
        server.send(Err("connection reset".into())).unwrap();
        let server = wait(&srv_rx);
        let t0 = Instant::now();
        while link.stats.reconnects.load(Ordering::SeqCst) == 0 && t0.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(link.stats.reconnects.load(Ordering::SeqCst), 1);

        // finalize() flushes what is left and asks Flux to end the turn.
        let turn = link.begin_turn();
        assert_eq!(wait(&turn.events), SttEvent::Connected { ms: 0 });
        turn.send_audio(&vec![0i16; 640]);
        turn.finalize();
        std::thread::sleep(Duration::from_millis(100));
        {
            let s = sent.lock().unwrap();
            let n = s.len();
            assert!(matches!(&s[n - 2], Message::Binary(b) if b.len() == 1280));
            assert!(matches!(&s[n - 1], Message::Text(t) if t.as_str() == r#"{"type":"ForceEndTurn"}"#));
        }
        // A dropped connection mid-turn fails the turn so Glide can recover.
        server.send(Err("gone".into())).unwrap();
        assert!(matches!(wait(&turn.events), SttEvent::Error(_)));
    }

    fn fake_link(timing: Timing) -> (FluxLink, Receiver<Sender<Result<Message, String>>>, Arc<Mutex<Vec<Message>>>) {
        let sent = Arc::new(Mutex::new(Vec::<Message>::new()));
        let (srv_tx, srv_rx) = unbounded::<Sender<Result<Message, String>>>();
        let s2 = sent.clone();
        let link = FluxLink::start_timed(
            FluxConfig { api_key: "k".into(), ..Default::default() },
            Box::new(move |_c: &FluxConfig| {
                let (tx, rx) = unbounded();
                srv_tx.send(tx).unwrap();
                Ok(Box::new(FakeConn { sent: s2.clone(), inbox: rx }) as Box<dyn Conn>)
            }),
            timing,
        );
        (link, srv_rx, sent)
    }
    fn quick() -> Timing {
        Timing { ping_after: Duration::from_millis(150), dead_after: Duration::from_millis(150), end_wait: Duration::from_millis(300), discard_max: Duration::from_millis(400) }
    }
    fn turn_info_at(ev: &str, t: &str, idx: u64) -> Message {
        Message::Text(format!(r#"{{"type":"TurnInfo","event":"{ev}","turn_index":{idx},"transcript":"{t}"}}"#).into())
    }

    #[test]
    fn a_connection_that_died_silently_is_noticed_while_audio_is_flowing() {
        // The bug: outgoing audio counted as "traffic", so a dead connection
        // (PC asleep, router dropped it) was never pinged and turns hung.
        let (link, srv, _sent) = fake_link(quick());
        let _server = wait(&srv); // never answers anything
        let turn = link.begin_turn();
        let t0 = Instant::now();
        let mut got_error = false;
        while t0.elapsed() < Duration::from_secs(3) {
            turn.send_audio(&vec![0i16; 320]);
            if let Ok(SttEvent::Error(_)) = turn.events.recv_timeout(Duration::from_millis(20)) {
                got_error = true;
                break;
            }
        }
        assert!(got_error, "the stalled turn must fail so Glide can recover");
        assert!(wait(&srv).send(Ok(turn_info("Update", "x"))).is_ok(), "and a new connection is opened");
    }

    #[test]
    fn an_abandoned_turn_never_silences_the_next_one() {
        // The bug: after abandoning a turn, everything was dropped "until it
        // ends"; if Flux never sent that EndOfTurn, Glide went deaf.
        let (link, srv, _sent) = fake_link(Timing { discard_max: Duration::from_secs(30), ..quick() });
        let server = wait(&srv);
        let first = link.begin_turn();
        first.send_audio(&vec![0i16; 3200]);
        server.send(Ok(turn_info_at("StartOfTurn", "open", 0))).unwrap();
        assert!(matches!(wait(&first.events), SttEvent::Connected { .. }));
        assert!(matches!(wait(&first.events), SttEvent::Partial { .. }));
        // The user starts again before turn 0 ended; turn 0's end never comes.
        let second = link.begin_turn();
        assert!(matches!(wait(&second.events), SttEvent::Connected { .. }));
        server.send(Ok(turn_info_at("Update", "open", 0))).unwrap(); // late, dropped
        server.send(Ok(turn_info_at("StartOfTurn", "play drake", 1))).unwrap();
        server.send(Ok(turn_info_at("EndOfTurn", "play drake", 1))).unwrap();
        assert_eq!(wait(&second.events), SttEvent::Partial { text: "play drake".into(), finals: String::new() });
        assert!(matches!(wait(&second.events), SttEvent::Done { .. }));
    }

    #[test]
    fn no_end_of_turn_after_force_end_means_reconnect_and_fail_the_turn() {
        let (link, srv, _sent) = fake_link(Timing { ping_after: Duration::from_secs(30), ..quick() });
        let server = wait(&srv);
        let turn = link.begin_turn();
        assert!(matches!(wait(&turn.events), SttEvent::Connected { .. }));
        turn.send_audio(&vec![0i16; 1600]);
        server.send(Ok(turn_info_at("StartOfTurn", "hi", 0))).unwrap();
        assert!(matches!(wait(&turn.events), SttEvent::Partial { .. }));
        turn.finalize();
        assert!(matches!(turn.events.recv_timeout(Duration::from_secs(2)), Ok(SttEvent::Error(_))));
        wait(&srv);
    }

    #[test]
    fn reset_reconnects_and_the_link_reports_alive() {
        let (link, srv, _sent) = fake_link(Timing { ping_after: Duration::from_secs(30), ..quick() });
        wait(&srv);
        assert!(link.alive());
        link.reset();
        wait(&srv);
        assert!(link.alive());
    }
}
