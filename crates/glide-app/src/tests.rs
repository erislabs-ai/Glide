//! Orchestrator integration tests with in-memory fakes (no network, no OS).

use crate::orchestrator::{Ev, Orchestrator};
use crate::platform::{Keys, Mic, Services, Speaker, Ui};
use crossbeam_channel::unbounded;
use glide_core::actions::Action;
use glide_core::agent::{Desktop, Llm, LlmError, Shot};
use glide_core::cancel::CancelToken;
use glide_core::canvas::CanvasOp;
use glide_core::config::{Config, ReplyStyle, VoiceMode};
use glide_core::geometry::{CoordMap, Rect};
use glide_hud::{HitTarget, HudModel, HudState, Role};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct FakeUi {
    model: Mutex<HudModel>,
    states: Mutex<Vec<HudState>>,
    cursor: Mutex<Vec<Option<String>>>,
    canvas_ops: Mutex<Vec<glide_core::canvas::CanvasOp>>,
    observing: Mutex<Vec<Option<String>>>,
}
impl Ui for FakeUi {
    fn update(&self, f: &mut dyn FnMut(&mut HudModel)) {
        let mut m = self.model.lock().unwrap();
        f(&mut m);
        let mut s = self.states.lock().unwrap();
        if s.last() != Some(&m.state) {
            s.push(m.state);
        }
    }
    fn level(&self, _l: f32) {}
    fn cursor(&self, label: Option<&str>, _at: Option<(i32, i32)>) {
        self.cursor.lock().unwrap().push(label.map(str::to_string));
    }
    fn set_history(&self, _h: Vec<(Role, String)>) {}
    fn canvas(&self, op: glide_core::canvas::CanvasOp) {
        self.canvas_ops.lock().unwrap().push(op);
    }
    fn observing(&self, purpose: Option<&str>, _m: Option<Rect>) {
        self.observing.lock().unwrap().push(purpose.map(str::to_string));
    }
}

#[derive(Default)]
struct FakeMic(AtomicBool, Mutex<Vec<String>>, /* does not open */ AtomicBool);
impl Mic for FakeMic {
    fn choose(&self, name: &str) {
        self.1.lock().unwrap().push(format!("choose {name}"));
    }
    fn start(&self) -> Result<(), String> {
        self.1.lock().unwrap().push("start".into());
        if self.2.load(Ordering::SeqCst) {
            return Err("broken".into());
        }
        self.0.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn stop(&self) {
        self.1.lock().unwrap().push("stop".into());
        self.0.store(false, Ordering::SeqCst);
    }
    fn is_open(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

struct FakeSpeaker {
    tx: crossbeam_channel::Sender<Ev>,
    stops: Mutex<u32>,
}
impl Speaker for FakeSpeaker {
    fn play(&self, _pcm: &[i16]) {}
    fn mark(&self, id: u64) {
        let _ = self.tx.send(Ev::SpeakerMark(id));
    }
    fn stop(&self) {
        *self.stops.lock().unwrap() += 1;
    }
    fn level(&self) -> f32 {
        0.0
    }
    fn playing(&self) -> bool {
        false
    }
}

struct FakeDesktop {
    log: Arc<Mutex<Vec<String>>>,
    element: Option<String>,
    t: std::cell::Cell<u64>,
}
impl Desktop for FakeDesktop {
    fn capture(&mut self) -> Result<Shot, String> {
        Ok(Shot {
            b64: "AAAA".into(),
            map: CoordMap::new(Rect::new(0, 0, 1280, 720), 1280, 720),
            thumb: vec![0; 14400],
            note: "test".into(),
            bytes: 4,
            capture_ms: 1.0,
            encode_ms: 1.0,
            taken_ms: 0,
            raw: None,
        })
    }
    fn capture_region(&mut self, _r: Rect) -> Result<String, String> {
        Ok("Z".into())
    }
    fn thumbnail(&mut self) -> Result<Vec<u8>, String> {
        // A test changes "the screen" by logging "screen <v>".
        let v = self.log.lock().unwrap().iter().rev().find_map(|l| l.strip_prefix("screen ").and_then(|v| v.parse().ok())).unwrap_or(0u8);
        Ok(vec![v; 14400])
    }
    fn perform(&mut self, a: &Action, _m: &CoordMap, _c: &CancelToken) -> Result<(), String> {
        let mut l = self.log.lock().unwrap();
        l.push(format!("{a:?}"));
        // A working volume key changes what volume() reads back.
        if let Action::Key { raw, repeat, .. } = a {
            let cur = l.iter().rev().find_map(|e| e.strip_prefix("vol ").map(|v| v.to_string()));
            if let (Some(cur), false) = (cur, l.iter().any(|e| e == "deafkeys")) {
                let p: Vec<&str> = cur.split(' ').collect();
                let (lv, m): (f32, bool) = (p[0].parse().unwrap_or(0.5), p.get(1) == Some(&"true"));
                let next = match raw.as_str() {
                    "volumeup" => ((lv + 0.02 * *repeat as f32).min(1.0), m),
                    "volumedown" => ((lv - 0.02 * *repeat as f32).max(0.0), m),
                    "volumemute" => (lv, !m),
                    _ => (lv, m),
                };
                l.push(format!("vol {} {}", next.0, next.1));
            }
        }
        Ok(())
    }
    fn cursor_pos(&mut self) -> (i32, i32) {
        (0, 0)
    }
    fn element_name_at(&mut self, _x: i32, _y: i32) -> Option<String> {
        self.element.clone()
    }
    fn open(&mut self, t: &str) -> Result<String, String> {
        self.log.lock().unwrap().push(format!("open {t}"));
        Ok("ok".into())
    }
    fn foreground_title(&mut self) -> Option<String> {
        // The window last opened is in front ("Untitled - notepad").
        let log = self.log.lock().unwrap();
        log.iter().rev().find_map(|l| l.strip_prefix("open ").map(|t| format!("Untitled - {t}")))
    }
    fn switch_window(&mut self, _t: &str) -> Result<String, String> {
        Ok("ok".into())
    }
    fn windows(&mut self) -> Vec<glide_core::agent::WindowInfo> {
        // Scripted by logging "win <id>|<app>|<title>", front to back.
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter_map(|l| l.strip_prefix("win "))
            .filter_map(|w| {
                let p: Vec<&str> = w.splitn(3, '|').collect();
                Some(glide_core::agent::WindowInfo { id: p.first()?.parse().ok()?, app: p.get(1)?.to_string(), title: p.get(2)?.to_string() })
            })
            .collect()
    }
    fn app_health(&mut self) -> glide_core::responsive::AppHealth {
        // Scripted by logging "health hung" / "health crashed" / "health ok".
        use glide_core::responsive::{AppHealth, AppState};
        let s = self.log.lock().unwrap().iter().rev().find_map(|l| l.strip_prefix("health ").map(str::to_string));
        let state = match s.as_deref() {
            Some("hung") => AppState::NotResponding,
            Some("crashed") => AppState::Crashed,
            Some("busy") => AppState::Busy,
            _ => AppState::Responsive,
        };
        AppHealth { state, app: "Paint".into() }
    }
    fn focus_window(&mut self, id: u64) -> Result<(), String> {
        self.log.lock().unwrap().push(format!("focus {id}"));
        Ok(())
    }
    fn controls(&mut self) -> Vec<glide_core::resolve::Item> {
        // Scripted by logging "ctl <name>|<role>|<list>|<x>|<y>".
        let mut v: Vec<glide_core::resolve::Item> = self
            .log
            .lock()
            .unwrap()
            .iter()
            .filter_map(|l| l.strip_prefix("ctl "))
            .filter_map(|c| {
                let p: Vec<&str> = c.split('|').collect();
                Some(glide_core::resolve::Item {
                    name: p.first()?.to_string(),
                    role: p.get(1)?.to_string(),
                    parent: Some(p.get(2)?.to_string()),
                    rect: Some([p.get(3)?.parse().ok()?, p.get(4)?.parse().ok()?, 38.0, 38.0]),
                    ..Default::default()
                })
            })
            .collect();
        glide_core::resolve::number_siblings(&mut v, 1)
    }
    fn click_desktop(&mut self, x: i32, y: i32, _c: &CancelToken) -> Result<(), String> {
        let mut l = self.log.lock().unwrap();
        l.push(format!("click {x},{y}"));
        if !l.iter().any(|e| e == "noeffect") {
            let n = l.iter().filter(|e| e.starts_with("click ")).count();
            l.push(format!("screen {}", 60 + n * 40));
        }
        Ok(())
    }
    fn volume(&mut self) -> Option<(f32, bool)> {
        // "vol <level> <muted>" logged by a test, or by a volume key below.
        let l = self.log.lock().unwrap();
        l.iter().rev().find_map(|e| e.strip_prefix("vol ").map(|v| {
            let p: Vec<&str> = v.split(' ').collect();
            (p[0].parse().unwrap_or(0.5), p.get(1) == Some(&"true"))
        }))
    }
    fn thumb_map(&mut self) -> Option<CoordMap> {
        Some(CoordMap::new(Rect::new(0, 0, 1280, 720), 1280, 720))
    }
    fn foreground_id(&mut self) -> Option<u64> {
        // The last focused window, or "fg <id>" set by a test.
        let log = self.log.lock().unwrap();
        log.iter().rev().find_map(|l| l.strip_prefix("focus ").or_else(|| l.strip_prefix("fg ")).and_then(|v| v.parse().ok()))
    }
    fn list_windows(&mut self) -> Result<String, String> {
        Ok("".into())
    }
    fn undo_open(&mut self, h: &glide_core::agent::OpenHandle) -> Result<String, String> {
        self.log.lock().unwrap().push(format!("undo {}", h.target));
        Ok("closed it".into())
    }
    fn now_ms(&self) -> u64 {
        self.t.get()
    }
    fn sleep_ms(&self, ms: u64) {
        self.t.set(self.t.get() + ms);
    }
}

struct ScriptLlm(Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<Value>>>);
impl Llm for ScriptLlm {
    fn stream(&self, b: &Value, _c: &CancelToken, on: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), LlmError> {
        self.1.lock().unwrap().push(b.clone());
        let s = self.0.lock().unwrap().remove(0);
        on(s.as_bytes());
        Ok(())
    }
}

struct FakeServices {
    bodies: Arc<Mutex<Vec<Value>>>,
    turns: Arc<Mutex<Vec<String>>>,
    log: Arc<Mutex<Vec<String>>>,
    element: Option<String>,
    warms: Arc<std::sync::atomic::AtomicU32>,
    speech: Option<std::path::PathBuf>,
}
impl Services for FakeServices {
    fn speech_dir(&self) -> Option<std::path::PathBuf> {
        self.speech.clone()
    }
    fn warm_cache(&self, _c: &Config, _k: &Keys, body: &Value) -> Option<glide_core::claude::Usage> {
        assert_eq!(body["max_tokens"], 0);
        self.warms.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        Some(glide_core::claude::Usage { cache_creation_input_tokens: 5000, input_tokens: 3, ..Default::default() })
    }
    fn desktop(&self, _c: &Config) -> Box<dyn Desktop + Send> {
        Box::new(FakeDesktop { log: self.log.clone(), element: self.element.clone(), t: Default::default() })
    }
    fn llm(&self, _c: &Config, _k: &Keys) -> Box<dyn Llm + Send> {
        Box::new(ScriptLlm(self.turns.clone(), self.bodies.clone()))
    }
}

fn sse(blocks: &[Value], stop: &str) -> String {
    let mut s = String::new();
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

fn setup(turns: Vec<String>, element: Option<String>) -> (Orchestrator, Arc<FakeUi>, Arc<FakeMic>, Arc<Mutex<Vec<String>>>, Arc<FakeSpeaker>) {
    setup_cfg(turns, element, Config { voice_mode: VoiceMode::Conversation, ..Default::default() }).0
}

type Setup = ((Orchestrator, Arc<FakeUi>, Arc<FakeMic>, Arc<Mutex<Vec<String>>>, Arc<FakeSpeaker>), Arc<Mutex<Vec<Value>>>);

fn setup_cfg(turns: Vec<String>, element: Option<String>, cfg: Config) -> Setup {
    let (tx, rx) = unbounded();
    let ui = Arc::new(FakeUi::default());
    let mic = Arc::new(FakeMic::default());
    let spk = Arc::new(FakeSpeaker { tx: tx.clone(), stops: Mutex::new(0) });
    let log = Arc::new(Mutex::new(vec![]));
    let bodies = Arc::new(Mutex::new(vec![]));
    let services = Arc::new(FakeServices { bodies: bodies.clone(), turns: Arc::new(Mutex::new(turns)), log: log.clone(), element, warms: WARMS.with(|w| w.clone()), speech: SPEECH.with(|s| s.borrow().clone()) });
    let keys = Keys { anthropic: "test".into(), deepgram: String::new() };
    let o = Orchestrator::new(cfg, keys, ui.clone(), mic.clone(), spk.clone(), None, services, (tx, rx));
    ((o, ui, mic, log, spk), bodies)
}

/// Feed a partial transcript and keep the loop running for `ms`.
fn partial(o: &mut Orchestrator, seq: u64, text: &str, ms: u64) {
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Partial { text: text.into(), finals: String::new() }));
    let until = std::time::Instant::now() + Duration::from_millis(ms);
    while std::time::Instant::now() < until {
        o.pump_once(Duration::from_millis(10));
    }
}

fn last_reply(ui: &FakeUi) -> Option<String> {
    ui.canvas_ops.lock().unwrap().iter().rev().find_map(|op| match op {
        CanvasOp::Upsert(e) if e.id == "reply" => Some(e.text.clone()),
        _ => None,
    })
}

#[test]
fn no_desktop_input_before_the_final_words_and_corrections_cost_nothing() {
    // 0.5.10: even with incremental intents switched on, nothing is opened
    // while the user is still talking (0.5.2-0.5.9 opened Spotify here and
    // undid it). The corrected request runs once, on the final words.
    let cfg = Config { voice_mode: VoiceMode::Conversation, incremental_intents: true, ..Default::default() };
    // No model turns scripted: a model call would panic.
    let ((mut o, ui, _mic, log, _spk), bodies) = setup_cfg(vec![], None, cfg);
    let seq = o.test_begin_speech();
    partial(&mut o, seq, "open", 150);
    partial(&mut o, seq, "open spotify", 1300);
    assert!(log.lock().unwrap().is_empty(), "no speculative input");
    partial(&mut o, seq, "open spotify actually", 400);
    partial(&mut o, seq, "open spotify actually youtube", 1300);
    assert!(log.lock().unwrap().is_empty());
    o.test_end_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Open Spotify, actually YouTube.".into(), audio_secs: 3.0 }));
    pump_until(&mut o, |o| !o.is_working());
    let l = log.lock().unwrap().clone();
    assert_eq!(l, vec!["open https://www.youtube.com"], "{l:?}");
    assert!(bodies.lock().unwrap().is_empty(), "fully handled locally: no model request");
    let _ = ui;
}

#[test]
fn a_mixed_request_runs_its_simple_part_on_the_final_words_and_tells_claude() {
    let cfg = Config { voice_mode: VoiceMode::Conversation, incremental_intents: true, ..Default::default() };
    let turns = vec![sse(&[json!({"type":"text","text":"Searching for flights."})], "end_turn")];
    let ((mut o, _ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, cfg);
    let seq = o.test_begin_speech();
    partial(&mut o, seq, "open chrome and", 1100);
    assert!(log.lock().unwrap().is_empty(), "nothing runs while the user keeps talking");
    partial(&mut o, seq, "open chrome and search for cheap flights to paris", 200);
    o.test_end_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Open Chrome and search for cheap flights to Paris.".into(), audio_secs: 3.0 }));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 1);
    pump_until(&mut o, |o| !o.is_working());
    let b = bodies.lock().unwrap();
    assert_eq!(b.len(), 1);
    let first = b[0]["messages"][0].to_string();
    assert!(first.contains("Done: opened Chrome") && first.contains("Do not repeat"), "{first}");
    assert_eq!(log.lock().unwrap().iter().filter(|l| l.contains("chrome")).count(), 1, "no duplicate open");
}

#[test]
fn incremental_never_speculates_sensitive_requests() {
    let cfg = Config { voice_mode: VoiceMode::Conversation, incremental_intents: true, ..Default::default() };
    let turns = vec![sse(&[json!({"type":"text","text":"Which email?"})], "end_turn")];
    let ((mut o, _ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, cfg);
    let seq = o.test_begin_speech();
    partial(&mut o, seq, "send an email to sam and delete the old one", 1300);
    assert!(log.lock().unwrap().is_empty());
    o.test_end_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Send an email to Sam and delete the old one.".into(), audio_secs: 2.0 }));
    pump_until(&mut o, |o| !o.is_working());
    assert!(log.lock().unwrap().is_empty());
    assert!(!bodies.lock().unwrap()[0]["messages"][0].to_string().contains("already handled"));
}

fn pump_until(o: &mut Orchestrator, mut cond: impl FnMut(&Orchestrator) -> bool) {
    for _ in 0..200 {
        if cond(o) {
            return;
        }
        o.pump_once(Duration::from_millis(20));
    }
    panic!("condition not reached");
}

#[test]
fn typed_request_runs_agent_and_opens_follow_up_window() {
    let turns = vec![
        sse(&[json!({"type":"text","text":"Opening Notepad."}), json!({"type":"tool_use","id":"a","name":"open","input":{"target":"notepad"}})], "tool_use"),
        sse(&[json!({"type":"text","text":"Notepad is open."})], "end_turn"),
    ];
    // The model path (instant local commands off).
    let ((mut o, ui, mic, log, _spk), _) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, instant_commands: false, ..Default::default() });
    o.handle(Ev::Typed("open notepad".into()));
    assert!(o.is_working());
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(*log.lock().unwrap(), vec!["open notepad"]);
    let m = ui.model.lock().unwrap().clone();
    // Replies are written under the mark by default; text after an action
    // is a fresh reply.
    let replies: Vec<String> = ui
        .canvas_ops
        .lock()
        .unwrap()
        .iter()
        .filter_map(|op| match op {
            CanvasOp::Upsert(e) if e.id == "reply" => Some(e.text.clone()),
            _ => None,
        })
        .collect();
    // Only Claude's final words are written; "Opening Notepad." before the
    // action is not shown.
    assert_eq!(replies, vec!["Notepad is open.".to_string()]);
    assert!(m.caption.is_empty(), "the reply took the caption slot: {:?}", m.caption);
    assert_eq!(m.state, HudState::Listening, "conversation mode keeps listening for a follow-up");
    assert!(mic.is_open());
    let states = ui.states.lock().unwrap().clone();
    assert!(states.contains(&HudState::Thinking) && states.contains(&HudState::Acting), "{states:?}");
    assert_eq!(o.history_len(), 1);
    assert!(ui.cursor.lock().unwrap().iter().any(|c| c.as_deref() == Some("Opening notepad")));
}

#[test]
fn hud_allow_button_approves_risky_click() {
    let turns = vec![
        sse(&[json!({"type":"tool_use","id":"a","name":"left_click","toolset_name":"computer","input":{"coordinate":[100,100]}})], "tool_use"),
        sse(&[json!({"type":"text","text":"Sent."})], "end_turn"),
    ];
    let (mut o, ui, _mic, log, _spk) = setup(turns, Some("Send".into()));
    o.handle(Ev::Typed("send it".into()));
    pump_until(&mut o, |_| ui.model.lock().unwrap().state == HudState::Confirming);
    assert!(log.lock().unwrap().is_empty(), "nothing clicked before approval");
    o.handle(Ev::Click(HitTarget::Allow));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[test]
fn stop_silences_and_cancels() {
    let turns = vec![sse(&[json!({"type":"tool_use","id":"a","name":"left_click","toolset_name":"computer","input":{"coordinate":[1,1]}})], "tool_use")];
    let (mut o, ui, _mic, log, spk) = setup(turns, Some("Delete".into()));
    o.handle(Ev::Typed("delete it".into()));
    pump_until(&mut o, |_| ui.model.lock().unwrap().state == HudState::Confirming);
    o.handle(Ev::Stop);
    assert!(*spk.stops.lock().unwrap() >= 1);
    pump_until(&mut o, |o| o.history_len() >= 1);
    assert!(log.lock().unwrap().is_empty(), "cancelled before the click");
    assert!(!o.is_working());
}

#[test]
fn keep_score_observation_flow() {
    use glide_core::canvas::CanvasOp;
    let turns = vec![
        sse(
            &[
                json!({"type":"tool_use","id":"o","name":"observe","input":{"action":"start","purpose":"keeping score","interval_s":2}}),
                json!({"type":"tool_use","id":"s","name":"canvas_draw","input":{"kind":"scoreboard","id":"score","title":"Rock paper scissors","scores":[{"name":"You","score":0},{"name":"Glide","score":0}],"x":1100,"y":40}}),
            ],
            "tool_use",
        ),
        sse(&[json!({"type":"text","text":"Okay, I'm keeping score."})], "end_turn"),
        // Observation tick: the user won a round; update silently.
        sse(&[json!({"type":"tool_use","id":"u","name":"canvas_draw","input":{"id":"score","scores":[{"name":"You","score":1},{"name":"Glide","score":0}]}})], "tool_use"),
        sse(&[], "end_turn"),
    ];
    let (mut o, ui, mic, _log, _spk) = setup(turns, None);
    o.handle(Ev::Typed("let's play rock paper scissors, keep score".into()));
    pump_until(&mut o, |_| ui.model.lock().unwrap().state == HudState::Confirming);
    assert!(ui.model.lock().unwrap().caption.contains("keeping score"), "asks before watching");
    assert!(ui.observing.lock().unwrap().is_empty());
    o.handle(Ev::Click(HitTarget::Allow));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(*ui.observing.lock().unwrap(), vec![Some("keeping score".to_string())]);
    assert_eq!(ui.model.lock().unwrap().watching.as_deref(), Some("keeping score"));
    assert!(mic.is_open(), "keeps listening during the activity");
    assert!(ui.canvas_ops.lock().unwrap().iter().any(|op| matches!(op, CanvasOp::Upsert(e) if e.id == "score")));
    let history_before = o.history_len();

    // The observer decided the screen changed.
    o.handle(Ev::ObserveTick(1));
    assert!(o.is_working());
    // A second tick while busy is ignored.
    o.handle(Ev::ObserveTick(2));
    pump_until(&mut o, |o| !o.is_working());
    let ops = ui.canvas_ops.lock().unwrap();
    match ops.last() {
        Some(CanvasOp::Upsert(e)) => assert_eq!(e.scores[0], ("You".to_string(), 1.0)),
        other => panic!("{other:?}"),
    }
    drop(ops);
    assert_eq!(o.history_len(), history_before, "silent ticks stay out of the conversation summary");

    // Stop ends observation and removes the indicator immediately.
    o.handle(Ev::Stop);
    assert_eq!(ui.observing.lock().unwrap().last(), Some(&None));
    assert_eq!(ui.model.lock().unwrap().watching, None);
    o.handle(Ev::ObserveTick(3));
    assert!(!o.is_working(), "ticks after stop are ignored");
}

#[test]
fn make_it_red_restyles_the_reply_instead_of_replacing_it() {
    let turns = vec![
        sse(&[json!({"type":"text","text":"Yes, I can hear you."})], "end_turn"),
        sse(&[json!({"type":"tool_use","id":"r","name":"canvas_draw","input":{"id":"reply","style":{"color":"red"}}})], "tool_use"),
        sse(&[json!({"type":"text","text":"Done."})], "end_turn"),
    ];
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    o.handle(Ev::Typed("can you hear me".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(last_reply(&ui).as_deref(), Some("Yes, I can hear you."));
    let sys = bodies.lock().unwrap()[0]["system"].to_string();
    assert!(sys.contains("not spoken"), "the model knows replies are written on screen");
    o.handle(Ev::Typed("make it red".into()));
    pump_until(&mut o, |o| !o.is_working());
    let ops = ui.canvas_ops.lock().unwrap();
    let last = ops
        .iter()
        .rev()
        .find_map(|op| match op {
            CanvasOp::Upsert(e) if e.id == "reply" => Some(e.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(last.text, "Yes, I can hear you.", "Claude's \"Done.\" must not overwrite the restyled reply");
    assert_eq!(last.style.color, [235, 64, 52, 255]);
    assert!(!ops.iter().any(|op| matches!(op, CanvasOp::Remove(id) if id == "reply")), "the reply being edited is not hidden");
}

#[test]
fn wake_word_gates_the_always_on_mic() {
    let turns = vec![sse(&[json!({"type":"tool_use","id":"a","name":"open","input":{"target":"notepad"}})], "tool_use"), sse(&[], "end_turn")];
    let ((mut o, ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::AlwaysOn, show_transcript: true, ..Default::default() });
    // Room talk: transcribed, never shown, never sent to Claude.
    let seq = o.test_begin_speech();
    partial(&mut o, seq, "so anyway I told him", 30);
    assert!(ui.model.lock().unwrap().caption.is_empty());
    o.test_end_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "So anyway, I told him to open it.".into(), audio_secs: 2.0 }));
    for _ in 0..5 {
        o.pump_once(Duration::from_millis(10));
    }
    assert!(!o.is_working() && bodies.lock().unwrap().is_empty());
    // Calling Glide by name: shown, stripped, acted on.
    let seq = o.test_begin_speech();
    partial(&mut o, seq, "hey glide open", 30);
    assert_eq!(ui.model.lock().unwrap().caption, "Open");
    o.test_end_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Hey Glide, open Notepad.".into(), audio_secs: 2.0 }));
    // The local open runs on its own thread: wait for it, not just for idle
    // (this raced and failed now and then).
    pump_until(&mut o, |_| !log.lock().unwrap().is_empty());
    pump_until(&mut o, |o| !o.is_working());
    // A simple command: opened locally, no model call needed.
    let l = log.lock().unwrap().clone();
    assert_eq!(l.len(), 1, "{l:?}");
    assert!(log.lock().unwrap()[0].starts_with("open notepad"));
    assert!(bodies.lock().unwrap().is_empty());
}

#[test]
fn play_on_youtube_opens_results_instantly_and_claude_finishes() {
    // "Open YouTube and play The Weeknd": the results page opens locally at
    // once; Claude is asked only to play the first video, and is told so.
    let turns = vec![
        sse(&[json!({"type":"tool_use","id":"c","name":"left_click","toolset_name":"computer","input":{"coordinate":[300,240]}})], "tool_use"),
        sse(&[json!({"type":"text","text":"Playing it."})], "end_turn"),
    ];
    let ((mut o, ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_speech();
    o.test_end_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Open YouTube and play The Weeknd.".into(), audio_secs: 2.0 }));
    pump_until(&mut o, |_| !bodies.lock().unwrap().is_empty());
    pump_until(&mut o, |o| !o.is_working());
    let l = log.lock().unwrap().clone();
    assert!(l[0].starts_with("open https://www.youtube.com/results?search_query=the+weeknd"), "{l:?}");
    let body = bodies.lock().unwrap()[0].to_string();
    assert!(body.contains("Still to do: play the first video"), "Claude is told what is left");
    // 0.5.8: narration of a routine action the user watched is not shown.
    assert_eq!(last_reply(&ui), None);
}

#[test]
fn voice_reply_style_keeps_spoken_captions() {
    let turns = vec![sse(&[json!({"type":"text","text":"Yes, I can hear you."})], "end_turn")];
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, reply_style: ReplyStyle::Voice, ..Default::default() });
    o.handle(Ev::Typed("can you hear me".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(ui.model.lock().unwrap().caption, "Yes, I can hear you.");
    assert!(last_reply(&ui).is_none());
    assert!(bodies.lock().unwrap()[0]["system"].to_string().contains("spoken aloud"));
}

#[test]
fn a_pause_then_and_continues_the_request() {
    // "Open YouTube." ... "and play The Weeknd." is one request.
    let turns = vec![sse(&[json!({"type":"text","text":"Playing it."})], "end_turn")];
    let ((mut o, _ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_speech();
    o.test_end_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Open YouTube.".into(), audio_secs: 1.0 }));
    pump_until(&mut o, |o| !o.is_working());
    let seq = o.test_begin_speech();
    o.test_end_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "and play The Weeknd.".into(), audio_secs: 1.0 }));
    pump_until(&mut o, |_| !bodies.lock().unwrap().is_empty());
    let l = log.lock().unwrap().clone();
    assert!(l.iter().any(|x| x.starts_with("open https://www.youtube.com/results?search_query=the+weeknd")), "{l:?}");
    assert!(bodies.lock().unwrap()[0].to_string().contains("Open YouTube and play The Weeknd."));
}

fn confirm_turns() -> Vec<String> {
    vec![
        sse(&[json!({"type":"tool_use","id":"k","name":"confirm_action","input":{"summary":"Send the email to Sam?"}})], "tool_use"),
        sse(&[json!({"type":"text","text":"Sent."})], "end_turn"),
    ]
}

#[test]
fn saying_yes_out_loud_approves() {
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(confirm_turns(), None, Config { voice_mode: VoiceMode::Conversation, instant_commands: false, ..Default::default() });
    o.handle(Ev::Typed("email sam that I'm late".into()));
    pump_until(&mut o, |_| ui.model.lock().unwrap().state == HudState::Confirming);
    let seq = o.test_begin_speech();
    o.test_end_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Yeah, go ahead.".into(), audio_secs: 1.0 }));
    pump_until(&mut o, |o| !o.is_working());
    assert!(bodies.lock().unwrap()[1].to_string().contains("Approved. Go ahead."));
    assert_eq!(last_reply(&ui).as_deref(), Some("Sent."));
}

#[test]
fn full_access_never_asks_and_ask_once_remembers() {
    use glide_core::config::PermissionMode;
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(confirm_turns(), None, Config { voice_mode: VoiceMode::Conversation, instant_commands: false, permission_mode: PermissionMode::FullAccess, ..Default::default() });
    o.handle(Ev::Typed("email sam".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert!(!ui.states.lock().unwrap().contains(&HudState::Confirming));
    assert!(bodies.lock().unwrap()[0]["system"].to_string().contains("full access"));
    // Ask once: the first send asks, the second does not.
    let mut turns = confirm_turns();
    turns.extend(confirm_turns());
    let ((mut o, ui, _mic, _log, _spk), _) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, instant_commands: false, permission_mode: PermissionMode::AskOnce, ..Default::default() });
    o.handle(Ev::Typed("email sam".into()));
    pump_until(&mut o, |_| ui.model.lock().unwrap().state == HudState::Confirming);
    o.handle(Ev::Click(HitTarget::Allow));
    pump_until(&mut o, |o| !o.is_working());
    ui.states.lock().unwrap().clear();
    o.handle(Ev::Typed("email sam again".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert!(!ui.states.lock().unwrap().contains(&HudState::Confirming), "approved once for sending");
}

#[test]
fn talking_mid_task_pauses_then_resumes_or_redirects() {
    // A slow task: wait, then reply.
    let turns = vec![
        sse(&[json!({"type":"tool_use","id":"w","name":"wait","toolset_name":"computer","input":{"duration":0.3}})], "tool_use"),
        sse(&[json!({"type":"text","text":"Done."})], "end_turn"),
        // After the redirect:
        sse(&[json!({"type":"text","text":"Okay, Drake instead."})], "end_turn"),
    ];
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, instant_commands: false, ..Default::default() });
    o.handle(Ev::Typed("do the slow thing".into()));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 1);
    // Someone says "um" during the task: it pauses, then carries on.
    assert!(o.test_interrupt_begin());
    assert!(o.test_is_paused());
    let seq = o.test_stt_seq();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Um.".into(), audio_secs: 0.4 }));
    assert!(!o.test_is_paused());
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(last_reply(&ui), None, "routine \"Done.\" after acting stays silent");
    // A real instruction mid-task: Claude gets it with the earlier request.
    let turns2 = vec![
        sse(&[json!({"type":"tool_use","id":"w","name":"wait","toolset_name":"computer","input":{"duration":2}})], "tool_use"),
        sse(&[json!({"type":"text","text":"Okay, Drake instead."})], "end_turn"),
    ];
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(turns2, None, Config { voice_mode: VoiceMode::Conversation, instant_commands: false, ..Default::default() });
    o.handle(Ev::Typed("play some weeknd".into()));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 1);
    o.test_interrupt_begin();
    let seq = o.test_stt_seq();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Actually make it Drake.".into(), audio_secs: 1.0 }));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 2);
    let b = bodies.lock().unwrap()[1].to_string();
    assert!(b.contains("in the middle of their earlier request") && b.contains("play some weeknd") && b.contains("Actually make it Drake."), "{b}");
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(last_reply(&ui).as_deref(), Some("Okay, Drake instead."));
    // "Stop" mid-task stops.
    let turns3 = vec![sse(&[json!({"type":"tool_use","id":"w","name":"wait","toolset_name":"computer","input":{"duration":2}})], "tool_use")];
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(turns3, None, Config { voice_mode: VoiceMode::Conversation, instant_commands: false, ..Default::default() });
    o.handle(Ev::Typed("do it".into()));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 1);
    o.test_interrupt_begin();
    let seq = o.test_stt_seq();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Stop!".into(), audio_secs: 0.5 }));
    assert!(!o.is_working());
    assert_eq!(ui.model.lock().unwrap().chip, "Stopped");
}

#[test]
fn claude_starts_during_the_pause_and_acts_only_once_the_words_are_final() {
    let turns = vec![
        sse(&[json!({"type":"tool_use","id":"c","name":"left_click","toolset_name":"computer","input":{"coordinate":[300,240]}})], "tool_use"),
        sse(&[json!({"type":"text","text":"Done."})], "end_turn"),
    ];
    let ((mut o, ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_speech();
    o.test_end_speech();
    // The words so far look complete: the request goes out now...
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Partial { text: "Click the blue button.".into(), finals: String::new() }));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 1);
    for _ in 0..10 {
        o.pump_once(Duration::from_millis(10));
    }
    // ...but nothing is clicked until the transcript is final.
    assert!(log.lock().unwrap().is_empty(), "actions wait for the final words");
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Click the blue button.".into(), audio_secs: 1.0 }));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(bodies.lock().unwrap().len(), 2, "no second start: the early request was used");
    assert!(log.lock().unwrap().iter().any(|l| l.to_lowercase().contains("click")), "{:?}", log.lock().unwrap());
    assert_eq!(last_reply(&ui), None, "routine \"Done.\" after acting stays silent");
}

#[test]
fn an_early_start_on_different_words_is_dropped() {
    let turns = vec![
        sse(&[json!({"type":"text","text":"Early."})], "end_turn"),
        sse(&[json!({"type":"text","text":"Paris."})], "end_turn"),
    ];
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_speech();
    o.test_end_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Partial { text: "What is the capital".into(), finals: String::new() }));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 1);
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "What is the capital of France?".into(), audio_secs: 1.5 }));
    pump_until(&mut o, |o| !o.is_working());
    let b = bodies.lock().unwrap();
    assert_eq!(b.len(), 2);
    assert!(b[1].to_string().contains("capital of France"));
    assert_eq!(last_reply(&ui).as_deref(), Some("Paris."), "the early answer is never shown");
}

#[test]
fn flux_eager_end_starts_claude_and_end_of_turn_releases_the_actions() {
    let turns = vec![
        sse(&[json!({"type":"tool_use","id":"c","name":"left_click","toolset_name":"computer","input":{"coordinate":[300,240]}})], "tool_use"),
        sse(&[json!({"type":"text","text":"Done."})], "end_turn"),
    ];
    let ((mut o, ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_flux_speech();
    // Flux partials alone never start Claude (no pause heuristics on Flux)...
    partial(&mut o, seq, "Click the blue button.", 400);
    assert!(bodies.lock().unwrap().is_empty());
    // ...its EagerEndOfTurn does, while the user may still be "talking".
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::EagerEnd { text: "Click the blue button.".into() }));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 1);
    for _ in 0..10 {
        o.pump_once(Duration::from_millis(10));
    }
    assert!(log.lock().unwrap().is_empty(), "actions wait for EndOfTurn");
    // EndOfTurn arrives while the local detector still says Hearing: final.
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Click the blue button.".into(), audio_secs: 1.2 }));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(bodies.lock().unwrap().len(), 2, "the eager request was used, not repeated");
    assert!(log.lock().unwrap().iter().any(|l| l.to_lowercase().contains("click")));
    assert_eq!(last_reply(&ui), None, "routine \"Done.\" after acting stays silent");
}

#[test]
fn flux_turn_resumed_drops_the_eager_start() {
    let turns = vec![
        sse(&[json!({"type":"text","text":"Early."})], "end_turn"),
        sse(&[json!({"type":"text","text":"Paris."})], "end_turn"),
    ];
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_flux_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::EagerEnd { text: "What is the capital".into() }));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 1);
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Resumed { text: "What is the capital of".into() }));
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "What is the capital of France?".into(), audio_secs: 1.5 }));
    pump_until(&mut o, |o| !o.is_working());
    let b = bodies.lock().unwrap();
    assert_eq!(b.len(), 2);
    assert!(b[1].to_string().contains("capital of France"));
    assert_eq!(last_reply(&ui).as_deref(), Some("Paris."), "the dropped early answer is never shown");
    assert_eq!(o.test_early_discarded(), 1, "the wasted call is counted for the report");
}

#[test]
fn flux_end_of_turn_without_eager_runs_the_request_once() {
    let turns = vec![sse(&[json!({"type":"text","text":"Sure."})], "end_turn")];
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_flux_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Tell me a short joke.".into(), audio_secs: 1.0 }));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(bodies.lock().unwrap().len(), 1);
    assert_eq!(last_reply(&ui).as_deref(), Some("Sure."));
}

thread_local! {
    static WARMS: Arc<std::sync::atomic::AtomicU32> = Arc::new(std::sync::atomic::AtomicU32::new(0));
}

#[test]
fn cache_prewarm_can_be_turned_off_and_is_skipped_while_the_cache_is_warm() {
    use std::sync::atomic::Ordering;
    let warms = WARMS.with(|w| w.clone());
    assert!(Config::default().cache_prewarm, "on by default since 0.5.7");
    // Off: speaking sends nothing extra.
    let ((mut o, ..), _b) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, cache_prewarm: false, ..Default::default() });
    o.test_speech_start_warm();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(warms.load(Ordering::SeqCst), 0);

    // On: one warm when the cache is cold...
    let turns = vec![sse(&[json!({"type":"text","text":"Hi."})], "end_turn")];
    let ((mut o, ..), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, cache_prewarm: true, ..Default::default() });
    o.test_speech_start_warm();
    o.test_speech_start_warm(); // ...never two at once...
    let seq = o.test_begin_speech();
    o.test_end_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Say hi to me.".into(), audio_secs: 1.0 }));
    pump_until(&mut o, |o| !o.is_working());
    let t0 = std::time::Instant::now();
    while warms.load(Ordering::SeqCst) == 0 && t0.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(warms.load(Ordering::SeqCst), 1);
    assert_eq!(bodies.lock().unwrap().len(), 1, "the warm-up is not a model turn");
    // ...and none right after a real request (the cache is warm).
    o.test_speech_start_warm();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(warms.load(Ordering::SeqCst), 1);
}

#[test]
fn a_turn_whose_transcript_never_arrives_uses_the_words_heard() {
    // The reported bug: the speech service stopped answering, Glide sat in
    // "thinking" for good and ignored every later utterance.
    let turns = vec![sse(&[json!({"type":"text","text":"Why did the scarecrow win? He was outstanding."})], "end_turn")];
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_flux_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Partial { text: "Tell me a short joke".into(), finals: String::new() }));
    o.test_end_speech();
    o.test_stt_watch(50); // no EndOfTurn ever comes
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 1);
    pump_until(&mut o, |o| !o.is_working());
    assert!(bodies.lock().unwrap()[0].to_string().contains("Tell me a short joke"));
    assert!(last_reply(&ui).unwrap_or_default().contains("scarecrow"));
}

#[test]
fn a_stuck_turn_with_no_words_quietly_goes_back_to_listening() {
    let ((mut o, ..), bodies) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    o.test_begin_flux_speech();
    o.test_end_speech();
    o.test_stt_watch(50);
    for _ in 0..20 {
        o.pump_once(Duration::from_millis(10));
    }
    assert!(o.test_mode_ready(), "ready to hear the next request");
    assert!(bodies.lock().unwrap().is_empty());
    // ...and the next utterance works normally.
    let seq = o.test_begin_flux_speech();
    assert!(!o.test_mode_ready());
    let _ = seq;
}

// ------------------------------------------------ critical path (0.5.7) ----

fn shot(v: u8) -> Box<Shot> {
    Box::new(Shot { b64: "PRE".into(), map: CoordMap::new(Rect::new(0, 0, 1280, 720), 1280, 720), thumb: vec![v; 14400], note: String::new(), bytes: 1, capture_ms: 1.0, encode_ms: 1.0, taken_ms: 0, raw: None })
}

#[test]
fn a_late_screenshot_is_never_handed_to_a_later_typed_request() {
    use glide_core::metrics::mark;
    let turns = vec![sse(&[json!({"type":"text","text":"Hi."})], "end_turn"), sse(&[json!({"type":"text","text":"Ok."})], "end_turn")];
    let ((mut o, ..), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_speech();
    o.test_end_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Say hi to me.".into(), audio_secs: 1.0 }));
    // The pre-capture arrives after the task already started without it.
    o.handle(Ev::Shot(seq, Some(shot(0)), false));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(bodies.lock().unwrap().len(), 1);
    // A typed request is a new interaction: own timeline, no leftover shot.
    o.handle(Ev::Typed("Tell me something.".into()));
    pump_until(&mut o, |o| !o.is_working());
    let m = o.test_marks();
    assert!(!m.contains_key(mark::SPEECH_START), "typed requests are timed from their own start: {m:?}");
    assert!(m.contains_key(mark::CAPTURE_INLINE), "it captured its own screen instead of reusing the late one: {m:?}");
    assert!(m[mark::TASK_START].abs() < 1.0);
}

#[test]
fn a_screenshot_for_an_older_utterance_is_dropped() {
    use glide_core::metrics::mark;
    let ((mut o, ..), _b) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let old = o.test_begin_speech();
    let _new = o.test_begin_speech();
    o.handle(Ev::Shot(old, Some(shot(0)), false));
    assert!(!o.test_marks().contains_key(mark::SHOT_READY));
}

#[test]
fn critical_path_marks_are_ordered_and_hold_no_content() {
    use glide_core::metrics::mark;
    let turns = vec![
        sse(&[json!({"type":"tool_use","id":"c","name":"left_click","toolset_name":"computer","input":{"coordinate":[300,240]}})], "tool_use"),
        sse(&[json!({"type":"text","text":"It opened a sign-in page."})], "end_turn"),
    ];
    let ((mut o, ..), _bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_flux_speech();
    o.handle(Ev::Shot(seq, Some(shot(0)), false));
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Click the blue button.".into(), audio_secs: 1.2 }));
    pump_until(&mut o, |o| !o.is_working());
    let m = o.test_marks();
    let at = |k: &str| *m.get(k).unwrap_or_else(|| panic!("missing {k}: {m:?}"));
    let order = [mark::SPEECH_START, mark::SHOT_READY, mark::STT_FINAL, mark::TASK_START, mark::REQUEST_SENT, mark::MODEL_FIRST, mark::FIRST_TOOL, mark::ACTION_START, mark::ACTION_DONE, mark::FOLLOWUP_SENT, mark::TASK_END, mark::REPLY_VISIBLE];
    for w in order.windows(2) {
        assert!(at(w[0]) <= at(w[1]), "{} ({}) before {} ({})", w[0], at(w[0]), w[1], at(w[1]));
    }
    assert!(!m.contains_key(mark::CAPTURE_INLINE), "the fresh pre-capture was used");
    // Names only: every key is a known mark, never words from the request.
    for k in m.keys() {
        assert!(k.chars().all(|c| c.is_ascii_lowercase() || c == '_'), "{k}");
        assert!(!k.contains("blue"));
    }
}

#[test]
fn a_discarded_early_start_does_not_stand_in_for_the_real_request() {
    use glide_core::metrics::mark;
    let turns = vec![sse(&[json!({"type":"text","text":"Early."})], "end_turn"), sse(&[json!({"type":"text","text":"Paris."})], "end_turn")];
    let ((mut o, ..), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_flux_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::EagerEnd { text: "What is the capital".into() }));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 1);
    std::thread::sleep(Duration::from_millis(30));
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Resumed { text: "What is the capital of".into() }));
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "What is the capital of France?".into(), audio_secs: 1.5 }));
    pump_until(&mut o, |o| !o.is_working());
    let m = o.test_marks();
    assert!(m[mark::TASK_START] >= m[mark::STT_FINAL], "timing is from the task that answered: {m:?}");
    assert!(!m.contains_key(mark::WORDS_CONFIRMED));
}

#[test]
fn the_screenshot_is_refreshed_off_the_critical_path_when_the_screen_changed_while_speaking() {
    use glide_core::metrics::mark;
    for overlap in [true, false] {
        let turns = vec![sse(&[json!({"type":"text","text":"Hi."})], "end_turn")];
        let ((mut o, ..), _b) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, pipeline_overlap: overlap, ..Default::default() });
        let seq = o.test_begin_speech();
        // Pre-capture shows a different screen from the one now (the fake
        // desktop's thumbnail is all 0s).
        o.handle(Ev::Shot(seq, Some(shot(200)), false));
        o.test_local_end();
        if overlap {
            pump_until(&mut o, |o| o.test_marks().contains_key(mark::SHOT_REFRESHED));
        }
        o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Say hi to me.".into(), audio_secs: 1.0 }));
        pump_until(&mut o, |o| !o.is_working());
        let m = o.test_marks();
        if overlap {
            assert!(!m.contains_key(mark::CAPTURE_INLINE), "fresh frame ready before the request: {m:?}");
        } else {
            assert!(!m.contains_key(mark::SHOT_REFRESHED));
            assert!(m.contains_key(mark::CAPTURE_INLINE), "stale pre-capture caught by the agent and re-taken inline: {m:?}");
        }
    }
}

#[test]
fn glide_remembers_where_something_was_and_uses_it_next_time() {
    // 1) The user tells Glide where the Contrast button is; Claude saves it.
    // 2) Later: "increase the contrast". The request carries the hint.
    let turns = vec![
        sse(&[json!({"type":"tool_use","id":"m","name":"remember","input":{"about":"contrast button","hint":"Picture tab > Tune > Contrast slider","app":"","user_said":"contrast button is under Image then Adjustments"}})], "tool_use"),
        sse(&[json!({"type":"text","text":"Got it."})], "end_turn"),
        sse(&[json!({"type":"text","text":"Done."})], "end_turn"),
        sse(&[json!({"type":"text","text":"Done."})], "end_turn"),
    ];
    let ((mut o, ..), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    o.handle(Ev::Typed("The contrast button is under Image then Adjustments, click it".into()));
    pump_until(&mut o, |o| !o.is_working());
    o.handle(Ev::Typed("Increase the contrast".into()));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 3);
    pump_until(&mut o, |o| !o.is_working());
    let third = bodies.lock().unwrap()[2].to_string();
    assert!(third.contains("Picture tab > Tune > Contrast slider"), "{third}");
    // Forgetting clears it.
    o.handle(Ev::ForgetLearned);
    o.handle(Ev::Typed("Increase the contrast".into()));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 4);
    pump_until(&mut o, |o| !o.is_working());
    assert!(!bodies.lock().unwrap()[3].to_string().contains("Picture tab > Tune"));
}

#[test]
fn what_did_i_say_two_lines_ago_is_answered_from_memory_without_claude() {
    // Research fixture R3: "The kettle is blue." then "What is two plus
    // two?" then "What did I say two lines ago?" -> the kettle, verbatim.
    let turns = vec![sse(&[json!({"type":"text","text":"Nice."})], "end_turn"), sse(&[json!({"type":"text","text":"Four."})], "end_turn")];
    let ((mut o, ui, ..), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    for t in ["The kettle is blue.", "What is two plus two?"] {
        o.handle(Ev::Typed(t.into()));
        pump_until(&mut o, |o| !o.is_working());
    }
    assert_eq!(last_reply(&ui).as_deref(), Some("Four."));
    o.handle(Ev::Typed("What did I say two lines ago?".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(last_reply(&ui).as_deref(), Some("You said: \u{201C}The kettle is blue.\u{201D}"));
    assert_eq!(bodies.lock().unwrap().len(), 2, "no model call, no screenshot");
    // "Show that again" brings back Glide's own last reply, locally too.
    o.handle(Ev::Typed("Show that again".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(last_reply(&ui).as_deref(), Some("You said: \u{201C}The kettle is blue.\u{201D}"));
    assert_eq!(bodies.lock().unwrap().len(), 2);
}

#[test]
fn recall_admits_missing_history_instead_of_inventing_it() {
    let ((mut o, ui, ..), bodies) = setup_cfg(vec![sse(&[json!({"type":"text","text":"Hi!"})], "end_turn")], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    o.handle(Ev::Typed("Hello.".into()));
    pump_until(&mut o, |o| !o.is_working());
    o.handle(Ev::Typed("What did I say two lines ago?".into()));
    pump_until(&mut o, |o| !o.is_working());
    let r = last_reply(&ui).unwrap_or_default();
    assert!(r.starts_with("I don't have that one"), "{r}");
    assert_eq!(bodies.lock().unwrap().len(), 1);
}

#[test]
fn a_checked_finish_ends_silently_with_one_request() {
    // "Open Notepad": open + finish(foreground Notepad). One request, no
    // acknowledgement turn, nothing written on screen.
    let turns = vec![sse(
        &[
            json!({"type":"tool_use","id":"o","name":"open","input":{"target":"notepad"}}),
            json!({"type":"tool_use","id":"f","name":"finish","input":{"expect":"foreground","title":"Notepad","say":""}}),
        ],
        "tool_use",
    )];
    let ((mut o, ui, ..), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, instant_commands: false, ..Default::default() });
    o.handle(Ev::Typed("Open Notepad.".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(bodies.lock().unwrap().len(), 1, "no second request");
    assert_eq!(last_reply(&ui), None);
}


// ---------------- failure replays ----------------

#[test]
fn replay_eager_focus_and_mask_a_candidate_from_an_older_screen_is_discarded() {
    // eager_focus / eager_mask: Flux's early guess starts Claude on the
    // screenshot taken while the user spoke; before the final words the
    // screen changes (focus moves, a control changes). Same words at the
    // end: the held candidate must not run; Claude is asked afresh.
    let turns = vec![
        sse(&[json!({"type":"tool_use","id":"c","name":"left_click","toolset_name":"computer","input":{"coordinate":[300,240]}})], "tool_use"),
        sse(&[json!({"type":"text","text":"Which button?"})], "end_turn"),
    ];
    let ((mut o, _ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_flux_speech();
    o.handle(Ev::Shot(seq, Some(shot(0)), false));
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::EagerEnd { text: "Click the blue button.".into() }));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 1);
    for _ in 0..10 {
        o.pump_once(Duration::from_millis(10));
    }
    log.lock().unwrap().push("screen 200".into());
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Click the blue button.".into(), audio_secs: 1.2 }));
    pump_until(&mut o, |o| !o.is_working());
    let l = log.lock().unwrap();
    assert!(!l.iter().any(|x| x.contains("Click")), "the stale candidate never clicked: {l:?}");
    assert_eq!(bodies.lock().unwrap().len(), 2, "asked again from the current screen");
    assert_eq!(o.test_early_discarded(), 1);
}

#[test]
fn replay_eager_code_a_candidate_without_final_words_never_types() {
    // eager_code: eager "type yes", the tool call is complete, but no final
    // transcript ever confirms it; the user stops. Nothing is typed.
    let turns = vec![sse(&[json!({"type":"tool_use","id":"t","name":"type","toolset_name":"computer","input":{"text":"yes"}})], "tool_use"), sse(&[json!({"type":"text","text":"ok"})], "end_turn")];
    let ((mut o, _ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_flux_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::EagerEnd { text: "Type yes in the box.".into() }));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 1);
    for _ in 0..20 {
        o.pump_once(Duration::from_millis(10));
    }
    o.handle(Ev::Stop);
    for _ in 0..20 {
        o.pump_once(Duration::from_millis(10));
    }
    assert!(!log.lock().unwrap().iter().any(|x| x.contains("Type")), "{:?}", log.lock().unwrap());
}

#[test]
fn replay_eager_edit_a_resumed_turn_with_new_words_never_runs_the_candidate() {
    // eager_edit: eager "click the blue button", candidate ready, the user
    // carries on ("...no, the red one"): the held click never happens.
    let turns = vec![
        sse(&[json!({"type":"tool_use","id":"c","name":"left_click","toolset_name":"computer","input":{"coordinate":[300,240]}})], "tool_use"),
        sse(&[json!({"type":"text","text":"Which red one?"})], "end_turn"),
    ];
    let ((mut o, _ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_flux_speech();
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::EagerEnd { text: "Click the blue button.".into() }));
    pump_until(&mut o, |_| bodies.lock().unwrap().len() == 1);
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Resumed { text: "Click the blue button no".into() }));
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Click the blue button, no, the red one.".into(), audio_secs: 2.0 }));
    pump_until(&mut o, |o| !o.is_working());
    assert!(!log.lock().unwrap().iter().any(|x| x.contains("Click")), "{:?}", log.lock().unwrap());
    assert_eq!(bodies.lock().unwrap().len(), 2);
}


#[test]
fn the_other_chrome_window_is_switched_to_locally_and_the_rest_goes_to_claude() {
    // Research task R2: two single-tab Chrome windows; Profiles in front.
    // "Switch to the other Chrome and close it": Glide brings the Overview
    // window forward itself, then Claude does only the closing, told which
    // window is in front.
    let turns = vec![sse(&[json!({"type":"text","text":"Closed it."})], "end_turn")];
    let ((mut o, _ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    log.lock().unwrap().extend(["win 11|chrome|Profiles - Google Chrome".to_string(), "win 22|chrome|Overview - Google Chrome".to_string(), "win 33|notepad|notes.txt - Notepad".to_string()]);
    o.handle(Ev::Typed("Switch to the other Chrome and close it".into()));
    pump_until(&mut o, |o| !o.is_working());
    let l = log.lock().unwrap().clone();
    assert!(l.contains(&"focus 22".to_string()), "{l:?}");
    let b = bodies.lock().unwrap();
    assert_eq!(b.len(), 1);
    let body = b[0].to_string();
    assert!(body.contains("Glide already switched to the other chrome window") && body.contains("Overview - Google Chrome") && body.contains("close it"), "{body}");
}

#[test]
fn several_other_windows_get_a_question_by_title_not_a_guess() {
    // Research family "many": three Chrome windows: ask, act on none.
    let ((mut o, ui, _mic, log, _spk), bodies) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    log.lock().unwrap().extend(["win 1|chrome|Mail - Google Chrome".to_string(), "win 2|chrome|Docs - Google Chrome".to_string(), "win 3|chrome|News - Google Chrome".to_string()]);
    o.handle(Ev::Typed("Switch to the other Chrome window and close it".into()));
    pump_until(&mut o, |o| !o.is_working());
    let r = last_reply(&ui).unwrap_or_default();
    assert!(r.starts_with("Which chrome window") && r.contains("Docs - Google Chrome") && r.contains("News - Google Chrome"), "{r}");
    assert!(!log.lock().unwrap().iter().any(|l| l.starts_with("focus")));
    assert!(bodies.lock().unwrap().is_empty(), "no model call");
    // Just switching, one other window: done locally, silently, no model.
    let ((mut o, ui, _mic, log, _spk), bodies) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    log.lock().unwrap().extend(["win 1|chrome|Mail - Google Chrome".to_string(), "win 2|chrome|Docs - Google Chrome".to_string()]);
    o.handle(Ev::Typed("go to the other chrome window".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert!(log.lock().unwrap().contains(&"focus 2".to_string()));
    assert!(bodies.lock().unwrap().is_empty() && last_reply(&ui).is_none());
}


#[test]
fn a_frozen_app_is_reported_locally_and_nothing_is_clicked() {
    // The app in front never recovers: Glide sends no input, tells the
    // user in its own words (no second model call) and closes nothing.
    let turns = vec![sse(&[json!({"type":"tool_use","id":"c","name":"left_click","toolset_name":"computer","input":{"coordinate":[300,240]}})], "tool_use")];
    let ((mut o, ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    log.lock().unwrap().push("health hung".into());
    o.handle(Ev::Typed("Click the brush tool.".into()));
    pump_until(&mut o, |o| !o.is_working());
    let l = log.lock().unwrap().clone();
    assert!(!l.iter().any(|x| x.contains("Click") || x.contains("Key")), "{l:?}");
    assert_eq!(bodies.lock().unwrap().len(), 1);
    let r = last_reply(&ui).unwrap_or_default();
    assert!(r.starts_with("Paint isn't responding") && r.contains("try again"), "{r}");
}


#[test]
fn a_title_never_overrides_a_known_different_process() {
    // A Notepad file called "Chrome notes" is not a Chrome window: with one
    // real other Chrome window, Glide switches to it without asking.
    let ((mut o, _ui, _mic, log, _spk), bodies) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    log.lock().unwrap().extend([
        "win 1|chrome|Profiles - Google Chrome".to_string(),
        "win 2|notepad|Chrome notes - Notepad".to_string(),
        "win 3|chrome|Overview - Google Chrome".to_string(),
    ]);
    o.handle(Ev::Typed("switch to the other chrome window".into()));
    pump_until(&mut o, |o| !o.is_working());
    let l = log.lock().unwrap().clone();
    assert!(l.contains(&"focus 3".to_string()) && !l.contains(&"focus 2".to_string()), "{l:?}");
    assert!(bodies.lock().unwrap().is_empty());
}


fn profile_menu(log: &Arc<Mutex<Vec<String>>>) {
    let mut l = log.lock().unwrap();
    for (i, n) in ["Alia", "Anya", "Mari", "Muhammad", "Thomas"].iter().enumerate() {
        l.push(format!("ctl {n}|option|menu|80|{}", 60 + i * 44));
    }
    l.push("ctl Close|button|bar|1200|10".into());
}

#[test]
fn the_one_above_is_clicked_locally_from_the_real_controls() {
    // Research family "above" on live controls: Glide clicked Muhammad;
    // "No, the above one" clicks Mari (no model call), and the change at
    // Mari is the evidence. Then "the fourth one" picks Muhammad again.
    let turns = vec![sse(&[json!({"type":"tool_use","id":"c","name":"left_click","toolset_name":"computer","input":{"coordinate":[99,211]}})], "tool_use"), sse(&[json!({"type":"text","text":"ok"})], "end_turn")];
    let ((mut o, ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    profile_menu(&log);
    o.handle(Ev::Typed("Click Muhammad's profile.".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(bodies.lock().unwrap().len(), 2);
    o.handle(Ev::Typed("No, the above one.".into()));
    pump_until(&mut o, |o| !o.is_working());
    let l = log.lock().unwrap().clone();
    assert!(l.contains(&"click 99,167".to_string()), "Mari's centre: {l:?}");
    assert_eq!(bodies.lock().unwrap().len(), 2, "no model call");
    assert_eq!(last_reply(&ui), None, "verified: silent");
}

#[test]
fn local_references_never_close_send_or_guess() {
    // A close control goes to Claude (and its rules), not a local click.
    let turns = vec![sse(&[json!({"type":"text","text":"Which one?"})], "end_turn")];
    let ((mut o, _ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    {
        let mut l = log.lock().unwrap();
        l.push("ctl Close tab|button|tabs|300|10".into());
        l.push("ctl Close tab|button|tabs|500|10".into());
        l.push("ctl Close tab|button|tabs|700|10".into());
    }
    o.handle(Ev::Typed("Click the second close tab button.".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert!(!log.lock().unwrap().iter().any(|l| l.starts_with("click ")));
    assert_eq!(bodies.lock().unwrap().len(), 1);
    // Several lists with a fourth item: not unique, so Claude decides.
    let turns = vec![sse(&[json!({"type":"text","text":"Which list?"})], "end_turn")];
    let ((mut o, _ui, _mic, log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    {
        let mut l = log.lock().unwrap();
        for i in 0..5 {
            l.push(format!("ctl Item {i}|option|left|80|{}", 60 + i * 44));
            l.push(format!("ctl Row {i}|option|right|600|{}", 60 + i * 44));
        }
    }
    o.handle(Ev::Typed("Click the fourth one.".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert!(!log.lock().unwrap().iter().any(|l| l.starts_with("click ")));
    assert_eq!(bodies.lock().unwrap().len(), 1);
}

#[test]
fn a_local_click_with_no_visible_effect_is_reported_not_claimed() {
    let ((mut o, ui, _mic, log, _spk), bodies) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    profile_menu(&log);
    log.lock().unwrap().push("noeffect".into());
    o.handle(Ev::Typed("Click the fourth profile, Muhammad.".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert!(log.lock().unwrap().contains(&"click 99,211".to_string()));
    assert_eq!(last_reply(&ui).as_deref(), Some("I clicked \u{201C}Muhammad\u{201D}, but nothing changed there."));
    assert!(bodies.lock().unwrap().is_empty());
}


#[test]
fn volume_and_mute_are_local_and_read_back() {
    let ((mut o, ui, _mic, log, _spk), bodies) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    log.lock().unwrap().push("vol 0.3 false".into());
    o.handle(Ev::Typed("Volume up".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(last_reply(&ui), None, "verified: silent");
    o.handle(Ev::Typed("Mute".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert!(log.lock().unwrap().iter().any(|e| e.ends_with(" true") && e.starts_with("vol ")));
    o.handle(Ev::Typed("mute".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(last_reply(&ui).as_deref(), Some("It's already muted."), "no blind toggle");
    assert!(bodies.lock().unwrap().is_empty(), "no model calls");
    // A key that does nothing is reported, not claimed.
    let ((mut o, ui, _mic, log, _spk), _b) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    log.lock().unwrap().extend(["vol 0.3 false".to_string(), "deafkeys".to_string()]);
    o.handle(Ev::Typed("turn it down".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(last_reply(&ui).as_deref(), Some("The volume didn't go down."));
}

#[test]
fn a_scroll_must_move_the_screen() {
    let ((mut o, ui, _mic, log, _spk), bodies) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    o.handle(Ev::Typed("scroll down".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert!(log.lock().unwrap().iter().any(|e| e.starts_with("Scroll")));
    assert!(last_reply(&ui).unwrap_or_default().starts_with("Nothing moved"));
    assert!(bodies.lock().unwrap().is_empty());
}

#[test]
fn praise_gets_a_friendly_line_and_never_a_report_about_the_person() {
    let turns = vec![sse(&[json!({"type":"text","text":"The user said good job. I should respond warmly. Haha got you dude!"})], "end_turn")];
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, instant_commands: false, ..Default::default() });
    o.handle(Ev::Typed("woahhh good jobbbb".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(last_reply(&ui).as_deref(), Some("Haha got you dude!"));
    // Their words arrive bare, as the last thing in the message.
    let b = bodies.lock().unwrap();
    assert_eq!(b[0]["messages"][0]["content"].as_array().unwrap().iter().rev().find(|c| c["type"] == "text").unwrap()["text"], "woahhh good jobbbb");
}

#[test]
fn talk_that_is_not_for_glide_shows_nothing_and_is_not_remembered() {
    let turns = vec![
        sse(&[json!({"type":"tool_use","id":"q","name":"stay_quiet","input":{}})], "tool_use"),
        sse(&[json!({"type":"text","text":"The user is talking to someone else."})], "end_turn"),
        sse(&[json!({"type":"text","text":"Paris."})], "end_turn"),
    ];
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, instant_commands: false, ..Default::default() });
    for t in ["yeah mom I'm coming", "no mom five minutes"] {
        o.handle(Ev::Typed(t.into()));
        pump_until(&mut o, |o| !o.is_working());
        assert_eq!(last_reply(&ui), None, "{t}");
        assert_ne!(ui.model.lock().unwrap().caption, "Done.");
    }
    o.handle(Ev::Typed("capital of france?".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(last_reply(&ui).as_deref(), Some("Paris."));
    assert!(!bodies.lock().unwrap()[2].to_string().contains("yeah mom"));
}

#[test]
fn an_interrupted_long_job_keeps_what_it_found() {
    let turns = vec![
        sse(&[json!({"type":"tool_use","id":"n","name":"note","input":{"text":"Anker 737: $110 (rtings.com)"}})], "tool_use"),
        // Holds the job open until it is interrupted.
        sse(&[json!({"type":"tool_use","id":"c","name":"confirm_action","input":{"summary":"Buy it?"}})], "tool_use"),
        sse(&[json!({"type":"text","text":"Only under $120: the Anker 737."})], "end_turn"),
    ];
    let ((mut o, ui, _mic, _log, _spk), bodies) = setup_cfg(turns, None, Config { voice_mode: VoiceMode::Conversation, instant_commands: false, ..Default::default() });
    o.handle(Ev::Typed("research the best power banks".into()));
    pump_until(&mut o, |_| ui.model.lock().unwrap().state == HudState::Confirming);
    o.handle(Ev::Typed("only ones under 120 dollars".into()));
    pump_until(&mut o, |o| !o.is_working());
    assert_eq!(last_reply(&ui).as_deref(), Some("Only under $120: the Anker 737."));
    let last = bodies.lock().unwrap().last().unwrap()["messages"].to_string();
    assert!(last.contains("research the best power banks") && last.contains("$110 (rtings.com)"), "{last}");
}

// ---- on-device speech ----

thread_local! {
    /// Where this test's on-device speech model is (None: not installed).
    static SPEECH: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Install the shipped model for this test.
fn with_speech_model() {
    use std::path::{Path, PathBuf};
    static D: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let d = D.get_or_init(|| {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/speech");
        let out = std::env::temp_dir().join(format!("glide-app-speech-test-{}", std::process::id()));
        std::fs::create_dir_all(&out).unwrap();
        for f in [glide_net::local::MODEL_FILE, glide_net::local::VAD_FILE] {
            let mut r = flate2::read::GzDecoder::new(std::fs::File::open(src.join(format!("{f}.gz"))).unwrap());
            std::io::copy(&mut r, &mut std::fs::File::create(out.join(f)).unwrap()).unwrap();
        }
        out
    });
    SPEECH.with(|s| *s.borrow_mut() = Some(d.clone()));
}

/// "Open YouTube.", then a second of quiet.
fn open_youtube_clip() -> Vec<i16> {
    let b = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../glide-net/tests/speech/open-youtube.wav")).unwrap();
    let i = b.windows(4).position(|w| w == b"data").unwrap() + 8;
    let mut v = vec![0i16; 8000];
    v.extend(b[i..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])));
    v.resize((v.len() + 24_000) / 320 * 320, 0);
    v
}

/// Handle events until something was opened. No model turns are scripted, so
/// a model call would panic.
fn pump_until_opened(o: &mut Orchestrator, log: &Arc<Mutex<Vec<String>>>) {
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while log.lock().unwrap().is_empty() && std::time::Instant::now() < until {
        o.pump_once(Duration::from_millis(20));
    }
    assert_eq!(*log.lock().unwrap(), vec!["open https://www.youtube.com"]);
}

#[test]
fn a_spoken_command_works_with_no_internet_and_no_deepgram_key() {
    with_speech_model();
    let ((mut o, _ui, mic, log, _spk), bodies) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    o.handle(Ev::TalkPressed);
    assert!(mic.is_open());
    // The whole path: microphone frames, voice detection, on-device words,
    // instant command.
    for f in open_youtube_clip().chunks(320) {
        o.handle(Ev::Audio(f.to_vec()));
    }
    assert_eq!(o.test_engine(), "local");
    pump_until_opened(&mut o, &log);
    assert!(bodies.lock().unwrap().is_empty());
}

#[test]
fn a_connection_lost_mid_sentence_is_taken_over_without_losing_words() {
    with_speech_model();
    let ((mut o, ui, _mic, log, _spk), _bodies) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let clip = open_youtube_clip();
    let (before, after) = clip.split_at(clip.len() / 3);
    let seq = o.test_begin_dead_cloud_speech();
    o.test_hear(before);
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Error("connection reset".into())));
    assert_eq!(o.test_engine(), "local");
    assert!(ui.model.lock().unwrap().caption.contains("on-device"));
    o.test_hear(after);
    // Anything the failed connection still says is ignored.
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Done { text: "Open Spotify.".into(), audio_secs: 1.0 }));
    o.test_local_end();
    pump_until_opened(&mut o, &log);
}

#[test]
fn a_connection_that_went_silent_is_taken_over_soon_after_the_user_stops() {
    with_speech_model();
    let ((mut o, _ui, _mic, log, _spk), _bodies) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    o.test_begin_dead_cloud_speech();
    o.test_hear(&open_youtube_clip());
    o.test_soft_end();
    let t = std::time::Instant::now();
    pump_until_opened(&mut o, &log);
    assert!(t.elapsed() < Duration::from_secs(6), "{:?}", t.elapsed());
}

#[test]
fn without_the_model_a_failed_connection_ends_the_turn_as_before() {
    let ((mut o, _ui, _mic, log, _spk), _bodies) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    let seq = o.test_begin_dead_cloud_speech();
    o.test_hear(&open_youtube_clip());
    o.handle(Ev::Stt(seq, glide_net::stt::SttEvent::Error("connection reset".into())));
    assert!(o.test_mode_ready());
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn picking_another_microphone_switches_to_it_right_away() {
    let cfg = Config { voice_mode: VoiceMode::Conversation, microphone: "Line In".into(), ..Default::default() };
    let ((mut o, _ui, mic, _log, _spk), _bodies) = setup_cfg(vec![], None, cfg.clone());
    let calls = || std::mem::take(&mut *mic.1.lock().unwrap());
    let keys = Keys { anthropic: "test".into(), deepgram: String::new() };
    assert_eq!(calls(), ["choose Line In"]);
    // Closed: only remembered for the next time.
    let wo = Config { microphone: "Microphone (WO Mic Device)".into(), ..cfg };
    o.handle(Ev::Config(Box::new(wo.clone()), keys.clone()));
    assert_eq!(calls(), ["choose Microphone (WO Mic Device)"]);
    // Open: reopened with the new device; other changes leave it alone.
    o.handle(Ev::TalkPressed);
    assert_eq!(calls(), ["start"]);
    o.handle(Ev::Config(Box::new(Config { endpoint_ms: 700, ..wo.clone() }), keys.clone()));
    assert!(calls().is_empty());
    o.handle(Ev::Config(Box::new(Config { microphone: String::new(), ..wo }), keys));
    assert_eq!(calls(), ["choose ", "stop", "start"]);
    assert!(mic.is_open());
}

#[test]
fn a_microphone_that_does_not_open_can_be_replaced_in_settings() {
    let cfg = Config { voice_mode: VoiceMode::AlwaysOn, ..Default::default() };
    let ((mut o, ui, mic, _log, _spk), _bodies) = setup_cfg(vec![], None, cfg.clone());
    let keys = Keys { anthropic: "test".into(), deepgram: String::new() };
    let pick = |o: &mut Orchestrator, name: &str| o.handle(Ev::Config(Box::new(Config { microphone: name.into(), ..cfg.clone() }), keys.clone()));
    let hud = || {
        let m = ui.model.lock().unwrap();
        (m.state, m.caption.clone())
    };
    pick(&mut o, "Good");
    assert!(mic.is_open());
    assert_eq!(hud().0, HudState::Listening);
    // The next one fails: say so, and don't claim to listen.
    mic.2.store(true, Ordering::SeqCst);
    pick(&mut o, "Broken");
    assert!(!mic.is_open());
    assert_eq!(hud(), (HudState::Idle, "Microphone unavailable: broken".into()));
    // Always on has no hotkey press to open it later: open the new one now.
    mic.2.store(false, Ordering::SeqCst);
    pick(&mut o, "Good");
    assert!(mic.is_open());
    assert_eq!(hud().0, HudState::Listening);
    // Muted: stays closed.
    o.handle(Ev::ToggleMute);
    pick(&mut o, "Other");
    assert!(!mic.is_open());
    assert_eq!(hud().0, HudState::Muted);
}

#[test]
fn a_microphone_that_delivers_nothing_is_reported_by_name() {
    use crate::mic_watch::MicState;
    let ((mut o, ui, _mic, _log, _spk), _bodies) = setup_cfg(vec![], None, Config { voice_mode: VoiceMode::Conversation, ..Default::default() });
    o.handle(Ev::TalkPressed);
    o.handle(Ev::Mic(MicState::OnlySilence, Some("Headset (WH-1000)".into())));
    let c = ui.model.lock().unwrap().caption.clone();
    assert_eq!(c, "Mic is silent: Headset (WH-1000)");
    o.handle(Ev::Mic(MicState::OnlySilence, Some("Microphone Array (Realtek(R) Au".into())));
    let c = ui.model.lock().unwrap().caption.clone();
    assert_eq!(c, "Mic is silent: Microphone Array…");
    o.handle(Ev::Mic(MicState::NoAudio, None));
    let c = ui.model.lock().unwrap().caption.clone();
    assert_eq!(c, "No mic sound. Check Windows Sound.");
    // Muted on purpose: nothing to report.
    o.handle(Ev::ToggleMute);
    let before = ui.model.lock().unwrap().caption.clone();
    o.handle(Ev::Mic(MicState::NoAudio, None));
    assert_eq!(ui.model.lock().unwrap().caption, before);
}
