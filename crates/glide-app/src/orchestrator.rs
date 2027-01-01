//! The real-time orchestrator: one event loop that owns the interaction state
//! and coordinates mic -> VAD -> STT -> agent -> TTS -> HUD.
//!
//! Threads: mic capture, STT socket, agent (one per task), TTS fetcher and the
//! speaker each run independently and talk to this loop through one channel.
//! Every task carries a generation number; barge-in or stop advances it, which
//! silences TTS, invalidates queued speech and stops the agent before its next
//! input event.

use crate::platform::{Keys, LocalVoice, Mic, Services, Speaker, Ui};
use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use glide_core::actions::ObserveRequest;
use glide_core::agent::OpenHandle;
use glide_core::agent::{self, AgentConfig, Confirmation, Phase, Shot, Sink, TaskReport};
use glide_core::cancel::{CancelToken, Generation};
use glide_core::canvas::{Canvas, CanvasOp, REPLY_ID};
use glide_core::claude::RequestOpts;
use glide_core::config::{Config, PermissionMode, TtsProvider, VoiceMode};
use glide_core::context::{Context, Exchange, Outcome, TaskState};
use glide_core::geometry::{CoordMap, Rect};
use glide_core::incremental::{Cmd as SpecCmd, IncConfig, Planner, Stabilizer};
use glide_core::metrics::{mark, stage, InteractionRecord, Metrics};
use glide_core::observe::{Decision, ObserveConfig, Scheduler};
use glide_core::safety::{self, Answer};
use glide_core::sentence::Chunker;
use glide_core::vad::{self, EchoGate, EndpointConfig, Endpointer, EnergyVad, Vad, VadEvent};
use glide_hud::{HitTarget, HudState, Role};
use glide_core::config::SttEngine;
use crate::mic_watch::MicState;
use glide_net::flux::{FluxConfig, FluxLink};
use glide_net::local::LocalStt;
use glide_net::stt::{SttConfig, SttEvent, SttSession};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const TTS_RATE: u32 = 24_000;
/// While hearing: no speech-service event for this long means it is stuck.
/// Never act on the desktop before the user's final words (see `spec`).
const SPECULATIVE_INPUT: bool = false;

/// Characters per page of the reply under the mark (about five lines).
const REPLY_PAGE_CHARS: usize = 220;

/// From showing a reply to dropping it: writing, reading time, erasing.
fn reply_lifetime(text: &str) -> Duration {
    Duration::from_secs_f64(1.2 + glide_core::canvas::reply_dwell_secs(text) + 1.2)
}

const STT_HEARING_WATCH: Duration = Duration::from_secs(10);
/// After the user stopped (and after Flux's own end-of-turn fallback): no
/// final transcript within this means it is stuck.
const STT_FINAL_WATCH: Duration = Duration::from_millis(3500);
/// The same for on-device recognition, which only a slow PC can hold up.
const STT_LOCAL_FINAL_WATCH: Duration = Duration::from_secs(20);
/// Flux sends words while the user talks. If it has sent nothing by the time
/// they stop, the network is probably gone: wait only this long before the
/// PC recognises the words itself.
const STT_SILENT_WATCH: Duration = Duration::from_millis(1200);
/// Longest utterance kept in memory for that (samples, 5 minutes).
const TURN_AUDIO_MAX: usize = 5 * 60 * vad::SAMPLE_RATE as usize;

pub enum AgentMsg {
    Phase(Phase),
    Text(String),
    Action(String, Option<(i32, i32)>),
    Confirm(String, Sender<Confirmation>),
    Metric(&'static str, f64),
    /// A critical-path mark from the agent thread, stamped where it happened.
    Mark(&'static str, Instant),
    /// The user moved the mouse mid-task.
    TookOver,
    /// The app in front is not responding (Some: what to show while Glide
    /// waits; None: waiting is over).
    Waiting(Option<String>),
    /// A checked hint the user gave, to keep.
    Remember(glide_core::memory::Note),
    Observe(ObserveRequest),
    Done(Box<TaskReport>, Option<Exchange>),
}

pub enum Ev {
    /// 20 ms of 16 kHz mono audio from the microphone.
    Audio(Vec<i16>),
    /// The microphone started or stopped delivering sound (and its name).
    Mic(MicState, Option<String>),
    TalkPressed,
    TalkReleased,
    Stop,
    ToggleMute,
    Click(HitTarget),
    /// A request typed instead of spoken.
    Typed(String),
    Stt(u64, SttEvent),
    /// A screenshot for utterance `seq`; `true` when it replaces the
    /// pre-capture because the screen changed while the user spoke.
    Shot(u64, Option<Box<Shot>>, bool),
    Agent(u64, AgentMsg),
    TtsFirstAudio(u64),
    SpeakerMark(u64),
    /// The observer decided the screen changed enough to look again.
    ObserveTick(u64),
    /// Observation hit its time limit.
    ObserveExpired,
    /// Remove every canvas element (menu).
    ClearCanvas,
    /// Forget every hint Glide learned (menu).
    ForgetLearned,
    /// A speculative action finished (incremental intents).
    SpecDone(u64, u32, Result<OpenHandle, String>),
    SpecUndone(u64, u32, Result<String, String>),
    Config(Box<Config>, Keys),
    /// A cache pre-warm finished (its usage, if it was sent).
    Prewarmed(Option<glide_core::claude::Usage>),
    Quit,
}

enum TtsCmd {
    Say(u64, String),
    End(u64),
}

/// Bridges the agent's [`Sink`] calls onto the orchestrator channel.
struct ChannelSink {
    gen: u64,
    tx: Sender<Ev>,
    canvas: Arc<Mutex<Canvas>>,
    /// Generation of the task that last edited the on-screen reply itself
    /// (then its text reply must not overwrite the edit).
    reply_touched: Arc<AtomicU64>,
    ui: Arc<dyn Ui>,
    observing: Arc<Mutex<Option<String>>>,
    progress: Arc<Mutex<TaskState>>,
    epoch: Instant,
}

impl Sink for ChannelSink {
    fn phase(&self, p: Phase) {
        let _ = self.tx.send(Ev::Agent(self.gen, AgentMsg::Phase(p)));
    }
    fn text(&self, delta: &str) {
        let _ = self.tx.send(Ev::Agent(self.gen, AgentMsg::Text(delta.to_string())));
    }
    fn action(&self, label: &str, at: Option<(i32, i32)>) {
        let _ = self.tx.send(Ev::Agent(self.gen, AgentMsg::Action(label.to_string(), at)));
    }
    fn confirm(&self, question: &str, cancel: &CancelToken) -> Confirmation {
        let (rtx, rrx) = unbounded();
        let _ = self.tx.send(Ev::Agent(self.gen, AgentMsg::Confirm(question.to_string(), rtx)));
        loop {
            if cancel.is_cancelled() {
                return Confirmation::Cancelled;
            }
            match rrx.recv_timeout(Duration::from_millis(50)) {
                Ok(c) => return c,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Confirmation::Cancelled,
            }
        }
    }
    fn mark(&self, name: &'static str) {
        let _ = self.tx.send(Ev::Agent(self.gen, AgentMsg::Mark(name, Instant::now())));
    }
    fn user_took_over(&self) {
        let _ = self.tx.send(Ev::Agent(self.gen, AgentMsg::TookOver));
    }
    fn app_waiting(&self, note: Option<&str>) {
        let _ = self.tx.send(Ev::Agent(self.gen, AgentMsg::Waiting(note.map(str::to_string))));
    }
    fn remember(&self, note: &glide_core::memory::Note) {
        let _ = self.tx.send(Ev::Agent(self.gen, AgentMsg::Remember(note.clone())));
    }
    fn progress(&self, task: &TaskState) {
        if let Ok(mut p) = self.progress.lock() {
            *p = task.clone();
        }
    }
    fn metric(&self, stage: &str, ms: f64) {
        let s: &'static str = match stage {
            stage::LLM_TTFT => stage::LLM_TTFT,
            stage::LLM_TOTAL => stage::LLM_TOTAL,
            stage::ACTION => stage::ACTION,
            stage::SETTLE => stage::SETTLE,
            stage::SETTLE_QUIET => stage::SETTLE_QUIET,
            stage::SETTLE_NO_CHANGE => stage::SETTLE_NO_CHANGE,
            stage::SETTLE_TIMEOUT => stage::SETTLE_TIMEOUT,
            stage::SETTLE_AMBIENT => stage::SETTLE_AMBIENT,
            stage::SETTLE_UNCERTAIN => stage::SETTLE_UNCERTAIN,
            stage::SETTLE_BLOCKING => stage::SETTLE_BLOCKING,
            stage::SETTLE_CHAINED => stage::SETTLE_CHAINED,
            stage::CAPTURE => stage::CAPTURE,
            stage::ENCODE => stage::ENCODE,
            _ => "other",
        };
        let _ = self.tx.send(Ev::Agent(self.gen, AgentMsg::Metric(s, ms)));
    }
    fn canvas_draw(&self, input: &serde_json::Value, map: &CoordMap) -> Result<String, String> {
        let now = self.epoch.elapsed().as_millis() as u64;
        let (e, created) = self.canvas.lock().map_err(|_| "canvas busy")?.apply_draw(input, map, now)?;
        if e.id == REPLY_ID {
            self.reply_touched.store(self.gen, Ordering::SeqCst);
            // The edited reply moves up into the slot the user's words used.
            self.ui.update(&mut |m| m.caption.clear());
        }
        let (x, y) = map.to_model(e.x as i32, e.y as i32);
        let msg = format!("{} {} {} at ({x},{y}).", if created { "Created" } else { "Updated" }, e.kind.name(), e.id);
        self.ui.canvas(CanvasOp::Upsert(Box::new(e)));
        Ok(msg)
    }
    fn canvas_remove(&self, id: Option<&str>, all: bool) -> Result<String, String> {
        let mut c = self.canvas.lock().map_err(|_| "canvas busy")?;
        if all {
            let n = c.clear();
            self.ui.canvas(CanvasOp::Clear);
            return Ok(format!("Removed {n} elements."));
        }
        let id = id.ok_or("give an id, or all=true")?;
        if id == REPLY_ID {
            self.reply_touched.store(self.gen, Ordering::SeqCst);
        }
        if c.remove(id) {
            self.ui.canvas(CanvasOp::Remove(id.to_string()));
            Ok(format!("Removed {id}."))
        } else {
            Err(format!("No canvas element with id {id}."))
        }
    }
    fn canvas_summary(&self, map: &CoordMap) -> String {
        let mut s = self.canvas.lock().map(|c| if c.elements.is_empty() { String::new() } else { c.summary(map) }).unwrap_or_default();
        if let Ok(Some(p)) = self.observing.lock().map(|o| o.clone()) {
            s.push_str(&format!("Observation mode is active ({p})."));
        }
        s
    }
    fn observe(&self, req: &ObserveRequest) -> Result<String, String> {
        let _ = self.tx.send(Ev::Agent(self.gen, AgentMsg::Observe(req.clone())));
        Ok(if req.start { "Observation started. You will receive updates when the screen changes.".into() } else { "Observation stopped.".into() })
    }
    fn observing(&self) -> bool {
        self.observing.lock().map(|o| o.is_some()).unwrap_or(false)
    }
}

/// Incremental intent execution for the utterance in progress.
struct Spec {
    seq: u64,
    planner: Planner,
    stab: Stabilizer,
    handles: std::collections::HashMap<u32, OpenHandle>,
    running: std::collections::HashSet<u32>,
    t0: Instant,
    actions: u32,
}

/// State of an active observation.
struct Observation {
    purpose: String,
    stop: Arc<AtomicBool>,
    lost: Arc<Mutex<Vec<String>>>,
}

struct TrackState {
    tpl: glide_core::tracker::Template,
    rect: Rect,
    factor: u32,
    misses: u32,
}

/// The observer: samples a 160x90 thumbnail on the adaptive schedule, asks
/// for a model tick only when the screen changed, and keeps object-anchored
/// labels on their objects with local template tracking in between. Runs only
/// while observation is active.
#[allow(clippy::too_many_arguments)]
fn observer_thread(
    mut desktop: Box<dyn glide_core::agent::Desktop + Send>,
    tx: Sender<Ev>,
    stop: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
    canvas: Arc<Mutex<Canvas>>,
    ui: Arc<dyn Ui>,
    cfg: ObserveConfig,
    lost: Arc<Mutex<Vec<String>>>,
) {
    use glide_core::perception::{diff, is_meaningful, THUMB_W};
    use glide_core::tracker;
    let epoch = Instant::now();
    let now = || epoch.elapsed().as_millis() as u64;
    let mut sched = Scheduler::new(cfg, now());
    let mut last = desktop.thumbnail().ok();
    let mut tracks: std::collections::HashMap<String, TrackState> = Default::default();
    let mut n = 0u64;
    let mon = desktop.monitor_rect();
    while !stop.load(Ordering::SeqCst) {
        let tracked = canvas.lock().map(|c| c.tracked()).unwrap_or_default();
        tracks.retain(|id, _| tracked.iter().any(|(t, _)| t == id));
        for (id, rect) in &tracked {
            let st = match tracks.get_mut(id) {
                Some(s) => s,
                None => {
                    let factor = ((rect.w.max(rect.h) as f32 / 96.0).ceil() as u32).max(2);
                    let Some(r) = rect.intersect(&mon) else {
                        continue;
                    };
                    let Ok((g, gw, gh)) = desktop.capture_gray(r, factor) else {
                        continue;
                    };
                    tracks.insert(id.clone(), TrackState { tpl: tracker::Template { w: gw, h: gh, px: g }, rect: r, factor, misses: 0 });
                    continue;
                }
            };
            let m = (st.rect.w.max(st.rect.h) / 2 + 24).min(240);
            let Some(region) = Rect::new(st.rect.x - m, st.rect.y - m, st.rect.w + 2 * m, st.rect.h + 2 * m).intersect(&mon) else {
                continue;
            };
            let Ok((g, gw, gh)) = desktop.capture_gray(region, st.factor) else {
                continue;
            };
            let f = st.factor as i32;
            let ex = (st.rect.x - region.x) / f;
            let ey = (st.rect.y - region.y) / f;
            match tracker::find(&g, gw, gh, &st.tpl, ex, ey, m / f) {
                Some((x, y, score)) if score < tracker::GOOD_MATCH => {
                    let nr = Rect::new(region.x + x * f, region.y + y * f, st.rect.w, st.rect.h);
                    if (nr.x - st.rect.x).abs() + (nr.y - st.rect.y).abs() >= 2 {
                        if let Some(e) = canvas.lock().ok().and_then(|mut c| c.move_object(id, nr)) {
                            ui.canvas(CanvasOp::Upsert(Box::new(e)));
                        }
                        st.rect = nr;
                    }
                    tracker::adapt(&mut st.tpl, &g, gw, x as u32, y as u32, 0.12);
                    st.misses = 0;
                }
                _ => {
                    st.misses += 1;
                    if st.misses == 8 {
                        if let Ok(mut l) = lost.lock() {
                            l.push(id.clone());
                        }
                    }
                }
            }
        }
        let t = now();
        if t >= sched.next_sample_ms() {
            let thumb = desktop.thumbnail().ok();
            let changed = match (&last, &thumb) {
                (Some(a), Some(b)) => is_meaningful(&diff(a, b, THUMB_W)),
                _ => true,
            };
            match sched.on_sample(t, changed, busy.load(Ordering::SeqCst)) {
                Decision::Tick => {
                    n += 1;
                    last = thumb;
                    if tx.send(Ev::ObserveTick(n)).is_err() {
                        return;
                    }
                }
                Decision::Expired => {
                    let _ = tx.send(Ev::ObserveExpired);
                    return;
                }
                Decision::Wait => {}
            }
        }
        let wait = if tracks.is_empty() { sched.next_sample_ms().saturating_sub(now()).min(100) } else { 120 };
        std::thread::sleep(Duration::from_millis(wait.max(10)));
    }
}

#[derive(PartialEq, Eq, Debug, Clone, Copy)]
enum Mode {
    /// Mic closed (or always-on and waiting for speech).
    Idle,
    /// Mic open, waiting for speech.
    Ready,
    /// The user is talking; STT is streaming.
    Hearing,
    /// Utterance ended; waiting for the final transcript.
    Transcribing,
    /// Agent working and/or Glide speaking.
    Working,
}

struct Pending {
    gen: u64,
    question: String,
    reply: Sender<Confirmation>,
    asked_twice: bool,
}

/// Per-interaction timing, for metrics.
#[derive(Default)]
struct Timeline {
    speech_start: Option<Instant>,
    speech_end: Option<Instant>,
    task_start: Option<Instant>,
    first_audio: Option<Instant>,
    stt_secs: f64,
    tts_chars: u64,
    stages: BTreeMap<String, f64>,
    first_action: Option<Instant>,
    /// Last microphone frame with voice in it (for STT finalisation time).
    last_voice_at: Option<Instant>,
    /// "flux" or "nova" for a spoken request; empty for a typed one.
    stt_engine: &'static str,
    /// Early starts dropped because the words changed (extra model calls).
    early_discarded: u32,
    /// Cache pre-warm requests sent for this interaction and their usage.
    prewarms: u32,
    prewarm_usage: glide_core::claude::Usage,
    /// Correlated critical-path marks (ms since the origin: speech start, or
    /// task start for typed requests). Names and times only.
    marks: BTreeMap<String, f64>,
}

/// Marks that belong to the agent task serving the request; dropped when
/// an early start is discarded so the task that really served it counts.
const TASK_MARKS: &[&str] = &[mark::TASK_START, mark::CAPTURE_INLINE, mark::REQUEST_SENT, mark::MODEL_FIRST, mark::FIRST_TOOL, mark::ACTION_START, mark::ACTION_DONE, mark::SETTLED, mark::FOLLOWUP_SENT, mark::STALE_GUARD];

pub struct Orchestrator {
    cfg: Config,
    keys: Keys,
    tx: Sender<Ev>,
    rx: Receiver<Ev>,
    ui: Arc<dyn Ui>,
    mic: Arc<dyn Mic>,
    speaker: Arc<dyn Speaker>,
    local_voice: Option<Arc<dyn LocalVoice>>,
    services: Arc<dyn Services>,
    gen: Generation,
    tts_gen: Arc<AtomicU64>,
    tts_tx: Sender<TtsCmd>,
    mode: Mode,
    muted: bool,
    vad: Box<dyn Vad>,
    ep: Endpointer,
    echo: EchoGate,
    stt: Option<SttSession>,
    stt_seq: u64,
    shot: Option<(u64, Box<Shot>)>,
    task_gen: Option<u64>,
    task_running: bool,
    speaking_gen: Option<u64>,
    chunker: Chunker,
    reply: String,
    pending: Option<Pending>,
    history: VecDeque<Exchange>,
    follow_up_until: Option<Instant>,
    caption_clear_at: Option<Instant>,
    ptt_active: bool,
    level: f32,
    last_prewarm: Option<Instant>,
    pub metrics: Arc<Metrics>,
    timeline: Timeline,
    utterance: String,
    canvas: Arc<Mutex<Canvas>>,
    observation: Option<Observation>,
    observing_purpose: Arc<Mutex<Option<String>>>,
    /// What the running task has done and noted so far.
    progress: Arc<Mutex<TaskState>>,
    busy: Arc<AtomicBool>,
    tick_gen: Option<u64>,
    epoch: Instant,
    canvas_check_at: Option<Instant>,
    spec: Option<Spec>,
    spec_tick_at: Option<Instant>,
    /// A model request waiting for speculative actions to finish.
    deferred: Option<(String, String, Instant)>,
    pending_note: String,
    spec_stats: (u32, u32, bool),
    /// On-screen reply: written so far this task, whether this task wrote
    /// one yet, whether the one showing is from an earlier task.
    reply_shown: String,
    /// The last reply shown or spoken, for "show that again".
    last_reply: String,
    /// Further pages of a long reply, shown one after another.
    reply_pages: VecDeque<String>,
    /// The user asked to keep the reply on screen.
    reply_held: bool,
    /// The user's recent requests, verbatim, oldest first (RAM only), for
    /// "what did I say two lines ago?".
    recent_user: VecDeque<String>,
    /// This task has acted on the screen (routine narration is then silent).
    task_acted: bool,
    /// Thumbnail of the screenshot the current task started from.
    task_thumb: Option<Vec<u8>>,
    /// The window Glide brought forward for the next task to act in.
    next_bound: Option<u64>,
    /// Where Glide last clicked (desktop px): the anchor for "the one above".
    last_click: Option<(i32, i32)>,
    reply_started: bool,
    reply_stale: bool,
    reply_touched: Arc<AtomicU64>,
    reply_clear_at: Option<Instant>,
    /// Always-on mic with a wake word: the current utterance has not called
    /// Glide yet (nothing is shown or sent to Claude unless it does).
    wake_pending: bool,
    /// Follow-ups without the wake word are accepted until then.
    awake_until: Option<Instant>,
    /// The last spoken request and when it ended, to join "... and play X"
    /// said after a pause onto it.
    last_request: Option<(String, Instant)>,
    /// The user started talking during a task: the task is paused until
    /// Glide knows whether they were talking to it.
    interrupting: bool,
    /// The paused task finished while the user was still talking.
    turn_done_while_interrupted: bool,
    /// "Ask once": kinds of action the user already approved this session.
    approved_kinds: std::collections::HashSet<&'static str>,
    /// On-screen replies show only Claude's final words: text of the current
    /// model step, whether that step acted, and the last text-only step.
    step_text: String,
    step_acted: bool,
    final_text: String,
    /// Early start: Claude is already working on the words heard so far
    /// (generation, normalised words); its actions are held until the final
    /// transcript matches.
    early: Option<(u64, String)>,
    early_tried: bool,
    /// The early task finished before its words were confirmed.
    stashed_done: Option<(u64, AgentMsg)>,
    last_partial: String,
    /// Persistent Deepgram Flux connection (opened at launch when Flux is
    /// the engine), with the settings it was opened with.
    flux: Option<(FluxConfig, FluxLink)>,
    /// Settings changed during a turn: reopen Flux once it ends.
    flux_resync: bool,
    /// The current utterance runs on Flux (which ends turns itself).
    turn_flux: bool,
    /// On-device recognition, if its model is installed.
    local: Option<LocalStt>,
    /// The current utterance is recognised on this PC.
    turn_local: bool,
    /// What the user has said so far, so this PC can take over if the cloud
    /// engine fails. In memory only, gone when the utterance ends.
    turn_audio: Option<Vec<i16>>,
    /// The engine has sent words for this utterance.
    stt_heard: bool,
    /// The user has been told about this outage.
    offline_noted: bool,
    /// Flux has not ended the turn by then: end it on what was heard.
    force_end_at: Option<Instant>,
    /// Safety net: a turn that gets no transcript by then is wrapped up
    /// (with the words heard so far, if any) and the connection reset.
    stt_watch: Option<Instant>,
    /// When the last model request started (the prompt cache lives 5 min).
    last_model_at: Option<Instant>,
    /// A cache pre-warm is in flight.
    warming: Arc<AtomicBool>,
    /// A screenshot refresh (end of speech) is in flight.
    refreshing: bool,
    /// Hints the user taught Glide (memory.json).
    memory: glide_core::memory::Memory,
}

impl Orchestrator {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: Config,
        keys: Keys,
        ui: Arc<dyn Ui>,
        mic: Arc<dyn Mic>,
        speaker: Arc<dyn Speaker>,
        local_voice: Option<Arc<dyn LocalVoice>>,
        services: Arc<dyn Services>,
        channel: (Sender<Ev>, Receiver<Ev>),
    ) -> Self {
        let (tx, rx) = channel;
        let tts_gen = Arc::new(AtomicU64::new(0));
        let (tts_tx, tts_rx) = unbounded::<TtsCmd>();
        spawn_tts_worker(tts_rx, tx.clone(), speaker.clone(), local_voice.clone(), tts_gen.clone(), cfg.clone(), keys.clone());
        let ep = Endpointer::new(EndpointConfig { end_ms: cfg.endpoint_ms, ..Default::default() });
        mic.choose(&cfg.microphone);
        let mut o = Orchestrator {
            cfg,
            keys,
            tx,
            rx,
            ui,
            mic,
            speaker,
            local_voice,
            services,
            gen: Generation::new(),
            tts_gen,
            tts_tx,
            mode: Mode::Idle,
            muted: false,
            vad: Box::new(EnergyVad::default()),
            ep,
            echo: EchoGate::default(),
            stt: None,
            stt_seq: 0,
            shot: None,
            task_gen: None,
            task_running: false,
            speaking_gen: None,
            chunker: Chunker::default(),
            reply: String::new(),
            pending: None,
            history: VecDeque::new(),
            follow_up_until: None,
            caption_clear_at: None,
            ptt_active: false,
            level: 0.0,
            last_prewarm: None,
            metrics: Arc::new(Metrics::default()),
            timeline: Timeline::default(),
            utterance: String::new(),
            canvas: Arc::new(Mutex::new(Canvas::default())),
            observation: None,
            observing_purpose: Arc::new(Mutex::new(None)),
            busy: Arc::new(AtomicBool::new(false)),
            progress: Arc::default(),
            tick_gen: None,
            epoch: Instant::now(),
            canvas_check_at: None,
            spec: None,
            spec_tick_at: None,
            deferred: None,
            pending_note: String::new(),
            spec_stats: (0, 0, false),
            reply_shown: String::new(),
            last_reply: String::new(),
            reply_pages: VecDeque::new(),
            reply_held: false,
            recent_user: VecDeque::new(),
            task_acted: false,
            task_thumb: None,
            next_bound: None,
            last_click: None,
            reply_started: false,
            reply_stale: false,
            reply_touched: Arc::new(AtomicU64::new(0)),
            reply_clear_at: None,
            wake_pending: false,
            awake_until: None,
            last_request: None,
            interrupting: false,
            turn_done_while_interrupted: false,
            approved_kinds: Default::default(),
            step_text: String::new(),
            step_acted: false,
            final_text: String::new(),
            early: None,
            early_tried: false,
            stashed_done: None,
            last_partial: String::new(),
            flux: None,
            flux_resync: false,
            turn_flux: false,
            local: None,
            turn_local: false,
            turn_audio: None,
            stt_heard: false,
            offline_noted: false,
            force_end_at: None,
            stt_watch: None,
            last_model_at: None,
            warming: Arc::new(AtomicBool::new(false)),
            refreshing: false,
            memory: glide_core::memory::Memory::default(),
        };
        o.local = o.services.speech_dir().and_then(|d| LocalStt::open(&d));
        if let Some(p) = o.services.memory_path() {
            o.memory = glide_core::memory::Memory::from_json(&std::fs::read_to_string(p).unwrap_or_default());
        }
        o
    }

    /// Run until `Ev::Quit`. Blocks on the channel: zero CPU while idle.
    pub fn run(mut self) {
        self.sync_flux();
        if self.cfg.voice_mode == VoiceMode::AlwaysOn {
            self.open_mic();
        }
        self.set_idle_hint();
        self.show_idle();
        loop {
            let deadline = [self.follow_up_until, self.caption_clear_at, self.canvas_check_at, self.spec_tick_at, self.deferred.as_ref().map(|d| d.2), self.reply_clear_at, self.force_end_at, self.stt_watch].into_iter().flatten().min();
            let ev = match deadline {
                Some(d) => match self.rx.recv_timeout(d.saturating_duration_since(Instant::now())) {
                    Ok(ev) => Some(ev),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match self.rx.recv() {
                    Ok(ev) => Some(ev),
                    Err(_) => return,
                },
            };
            match ev {
                Some(Ev::Quit) => {
                    self.stop_observation(None);
                    self.stop_all("");
                    self.mic.stop();
                    return;
                }
                Some(ev) => self.handle(ev),
                None => self.on_timer(),
            }
        }
    }

    pub fn handle(&mut self, ev: Ev) {
        match ev {
            Ev::Audio(frame) => self.on_audio(&frame),
            Ev::Mic(state, name) => self.on_mic_state(state, name),
            Ev::TalkPressed => self.on_talk_pressed(),
            Ev::TalkReleased => self.on_talk_released(),
            Ev::Stop => self.stop_all("Stopped."),
            Ev::ToggleMute => self.toggle_mute(),
            Ev::Click(t) => self.on_click(t),
            Ev::Typed(text) => {
                if !text.trim().is_empty() {
                    self.barge_in();
                    // A typed request is its own interaction: fresh timeline
                    // (timed from its start), and no screenshot taken for an
                    // earlier spoken request.
                    self.timeline = Timeline::default();
                    self.shot = None;
                    let text = text.trim().to_string();
                    if !self.try_instant(&text) {
                        self.start_task(text);
                    }
                }
            }
            Ev::Stt(seq, e) if seq == self.stt_seq => self.on_stt(e),
            Ev::Stt(..) => {}
            Ev::Shot(seq, s, refreshed) => {
                // Only for the utterance in progress; a shot for an older one
                // is dropped, never handed to a later request.
                if seq == self.stt_seq {
                    if let Some(s) = s {
                        self.mark(if refreshed { mark::SHOT_REFRESHED } else { mark::SHOT_READY });
                        self.shot = Some((seq, s));
                    }
                }
                self.refreshing = false;
            }
            Ev::Agent(gen, msg) => self.on_agent(gen, msg),
            Ev::TtsFirstAudio(gen) => {
                if Some(gen) == self.task_gen {
                    self.mark(mark::FIRST_AUDIO);
                    if let (Some(e), None) = (self.timeline.speech_end, self.timeline.first_audio) {
                        let ms = e.elapsed().as_secs_f64() * 1000.0;
                        self.metrics.record(stage::END_TO_FIRST_AUDIO, ms);
                        self.timeline.stages.insert(stage::END_TO_FIRST_AUDIO.into(), ms);
                    }
                    self.timeline.first_audio.get_or_insert_with(Instant::now);
                    self.ui.update(&mut |m| {
                        if m.state == HudState::Thinking {
                            m.state = HudState::Speaking;
                            m.chip.clear();
                        }
                    });
                }
            }
            Ev::SpeakerMark(gen) => {
                if Some(gen) == self.speaking_gen {
                    self.speaking_gen = None;
                    self.finish_turn();
                }
            }
            Ev::ObserveTick(n) => self.on_observe_tick(n),
            Ev::ObserveExpired => {
                self.stop_observation(Some("I stopped watching after the time limit."));
            }
            Ev::SpecDone(seq, id, res) => self.on_spec_done(seq, id, res),
            Ev::SpecUndone(_seq, _id, _res) => {
                // Undo outcomes are reported to Claude through the planner's
                // note ("reverted"); nothing else to do here.
            }
            Ev::ForgetLearned => {
                self.memory = glide_core::memory::Memory::default();
                self.save_memory();
                self.note("Forgot everything Glide learned.");
            }
            Ev::ClearCanvas => {
                if let Ok(mut c) = self.canvas.lock() {
                    c.clear();
                }
                self.ui.canvas(CanvasOp::Clear);
            }
            Ev::Config(cfg, keys) => {
                let mode_changed = cfg.voice_mode != self.cfg.voice_mode;
                let mic_changed = cfg.microphone != self.cfg.microphone;
                self.cfg = *cfg;
                if mic_changed {
                    self.switch_mic();
                }
                self.keys = keys;
                self.ep.cfg.end_ms = self.cfg.endpoint_ms;
                if self.stt.is_some() && self.turn_flux {
                    self.flux_resync = true;
                } else {
                    self.sync_flux();
                }
                // TTS worker reads config per request through the channel.
                let (tts_tx, tts_rx) = unbounded::<TtsCmd>();
                spawn_tts_worker(tts_rx, self.tx.clone(), self.speaker.clone(), self.local_voice.clone(), self.tts_gen.clone(), self.cfg.clone(), self.keys.clone());
                self.tts_tx = tts_tx;
                if !self.cfg.reply_style.writes() {
                    self.hide_reply();
                }
                self.set_idle_hint();
                if mode_changed {
                    if self.cfg.voice_mode == VoiceMode::AlwaysOn {
                        self.open_mic();
                    } else if self.mode == Mode::Idle || self.mode == Mode::Ready {
                        self.close_mic();
                    }
                    self.show_idle();
                }
            }
            Ev::Prewarmed(u) => {
                if let Some(u) = u {
                    self.timeline.prewarm_usage.add(&u);
                    self.timeline.prewarms += 1;
                }
            }
            Ev::Quit => {}
        }
    }

    // ----------------------------------------------------------- audio ---

    fn open_mic(&mut self) {
        if self.muted {
            return;
        }
        if !self.mic.is_open() {
            if let Err(e) = self.mic.start() {
                self.note(&format!("Microphone unavailable: {e}"));
                return;
            }
            self.vad.reset();
            self.ep.reset();
        }
        if self.mode == Mode::Idle {
            self.mode = Mode::Ready;
        }
    }

    /// Another microphone was picked in Settings: use it right away.
    fn switch_mic(&mut self) {
        self.mic.choose(&self.cfg.microphone);
        if !self.mic.is_open() {
            // Always on, yet closed: the previous one did not open.
            if self.cfg.voice_mode == VoiceMode::AlwaysOn {
                self.open_mic();
                if self.mode == Mode::Ready && self.mic.is_open() {
                    self.show_idle();
                }
            }
            return;
        }
        self.mic.stop();
        self.vad.reset();
        if let Err(e) = self.mic.start() {
            if self.mode == Mode::Ready {
                // Don't keep saying "Listening".
                self.mode = Mode::Idle;
                self.show_idle();
            }
            self.note(&format!("Microphone unavailable: {e}"));
        }
    }

    fn close_mic(&mut self) {
        if self.cfg.voice_mode == VoiceMode::AlwaysOn && !self.muted {
            return;
        }
        self.mic.stop();
        self.ep.reset();
        self.ui.level(0.0);
        if self.mode == Mode::Ready {
            self.mode = Mode::Idle;
        }
    }

    /// Never sit there "Listening" to a microphone that delivers nothing.
    fn on_mic_state(&mut self, state: MicState, name: Option<String>) {
        if self.muted {
            return;
        }
        // Short: the caption is one line of about 33 characters.
        let what = match state {
            MicState::Working => return,
            MicState::NoAudio => "No mic sound",
            MicState::OnlySilence => "Mic is silent",
        };
        match name {
            Some(n) if n.chars().count() > 18 => self.note(&format!("{what}: {}…", n.chars().take(17).collect::<String>().trim_end())),
            Some(n) => self.note(&format!("{what}: {n}")),
            None => self.note(&format!("{what}. Check Windows Sound.")),
        }
    }

    fn on_audio(&mut self, frame: &[i16]) {
        if self.muted {
            return;
        }
        let t0 = Instant::now();
        let rms = vad::rms(frame);
        let p = self.vad.process(frame);
        self.metrics.record(stage::VAD_FRAME, t0.elapsed().as_secs_f64() * 1000.0);
        let lvl = ((vad::dbfs(rms) + 60.0) / 45.0).clamp(0.0, 1.0);
        self.level = self.level * 0.6 + lvl * 0.4;
        let speaking = self.speaker.playing() || self.local_voice.as_ref().map(|v| v.speaking()).unwrap_or(false);
        if !speaking && matches!(self.mode, Mode::Ready | Mode::Hearing) {
            self.ui.level(self.level);
        }

        if self.ptt_active {
            self.hear(frame);
            return;
        }
        if self.cfg.voice_mode == VoiceMode::PushToTalk && self.pending.is_none() {
            return;
        }

        // While Glide talks, only a clear interruption (louder than the
        // predicted echo) counts.
        if speaking && self.mode != Mode::Hearing && self.pending.is_none() {
            let play = self.speaker.level().max(if self.local_voice.as_ref().map(|v| v.speaking()).unwrap_or(false) { 3000.0 } else { 0.0 });
            if self.echo.push(rms, play, p) {
                let t = Instant::now();
                self.barge_in();
                self.metrics.record(stage::BARGE_IN_STOP, t.elapsed().as_secs_f64() * 1000.0);
                self.echo.reset_hot();
                let mut pre = self.ep.take_preroll();
                pre.extend_from_slice(frame);
                self.begin_utterance(pre);
            } else {
                // keep the pre-roll fresh
                self.ep.push(frame, 0.0);
            }
            return;
        }

        match self.ep.push(frame, p) {
            Some(VadEvent::SpeechStart) => {
                let mut pre = self.ep.take_preroll();
                pre.extend_from_slice(frame);
                self.timeline.last_voice_at = Some(Instant::now());
                if self.mode == Mode::Transcribing && self.stt.is_some() && self.turn_flux {
                    // Flux has had every frame, pause included: carry on in
                    // the same turn. Flux itself says whether the user
                    // resumed (TurnResumed), so an early start stays unless
                    // it does; breaths and noise do not throw it away.
                    self.force_end_at = None;
                    self.stt_watch = Some(Instant::now() + STT_HEARING_WATCH);
                    self.mode = Mode::Hearing;
                    self.hear(frame);
                    self.ui.update(&mut |m| m.state = HudState::Listening);
                    return;
                }
                if self.mode == Mode::Transcribing && self.stt.is_some() {
                    // The user paused mid-sentence and carried on: keep the
                    // same STT stream; Deepgram keeps the earlier finals.
                    self.cancel_early();
                    self.early_tried = false;
                    self.mode = Mode::Hearing;
                    self.hear(&pre);
                    self.ui.update(&mut |m| m.state = HudState::Listening);
                    return;
                }
                if self.mode == Mode::Working && self.pending.is_none() {
                    if self.task_running && !self.interrupting {
                        // Hold the task where it is and listen: it carries on
                        // if the words were not meant for Glide.
                        self.gen.pause(true);
                        self.interrupting = true;
                        self.turn_done_while_interrupted = false;
                        self.ui.cursor(None, None);
                    } else if !self.interrupting {
                        self.barge_in();
                    }
                }
                self.begin_utterance(pre);
            }
            Some(VadEvent::SpeechEnd) => {
                if self.mode == Mode::Hearing {
                    if self.turn_flux && self.stt.is_some() {
                        self.soft_end_utterance(frame);
                    } else {
                        self.end_utterance();
                    }
                }
            }
            None => {
                if self.mode == Mode::Transcribing && self.turn_flux {
                    // Flux detects the end of the turn from the audio, so
                    // the pause is streamed too, until EndOfTurn.
                    self.hear(frame);
                }
                if self.mode == Mode::Hearing {
                    self.hear(frame);
                    if self.ep.silence_ms() == 0 {
                        self.timeline.last_voice_at = Some(Instant::now());
                    }
                    if self.turn_flux {
                        // Early starts come from Flux's EagerEndOfTurn.
                    } else if self.ep.silence_ms() == 0 {
                        // Still talking: anything started early was premature.
                        if self.early.is_some() {
                            self.cancel_early();
                        }
                        self.early_tried = false;
                    } else {
                        self.maybe_early_start();
                    }
                }
            }
        }
    }

    fn begin_utterance(&mut self, preroll: Vec<i16>) {
        self.follow_up_until = None;
        self.caption_clear_at = None;
        self.mode = Mode::Hearing;
        self.timeline = Timeline { speech_start: Some(Instant::now()), last_voice_at: Some(Instant::now()), ..Default::default() };
        self.mark(mark::SPEECH_START);
        self.stt_seq += 1;
        let seq = self.stt_seq;
        self.force_end_at = None;
        self.refreshing = false;
        self.shot = None;
        // 0.5.10: nothing runs on the desktop before the final words. The
        // incremental planner used to open apps while the user was still
        // talking (with undo); that was speculative input, so it is off for
        // good, whatever `incremental_intents` says. Simple commands still
        // run instantly on the final transcript (`try_instant`).
        self.spec = (SPECULATIVE_INPUT && self.cfg.incremental_intents && self.pending.is_none() && !self.interrupting).then(|| Spec {
            seq,
            planner: Planner::new(self.inc_cfg()),
            stab: Stabilizer::default(),
            handles: Default::default(),
            running: Default::default(),
            t0: Instant::now(),
            actions: 0,
        });
        self.spec_tick_at = None;
        self.ep.cfg.end_ms = self.cfg.endpoint_ms;
        self.cancel_early();
        self.early_tried = false;
        self.last_partial.clear();
        // With a wake word, stay quiet until the words call Glide.
        self.wake_pending = self.wake_required() && !self.awake();
        if self.wake_pending {
            self.spec = None;
        }
        let first_feedback = Instant::now();
        if !self.wake_pending {
            self.ui.update(&mut |m| {
                m.state = HudState::Listening;
                m.chip.clear();
                m.caption.clear();
                m.caption_role = Role::User;
                m.caption_alpha = 1.0;
            });
            self.metrics.record(stage::FIRST_FEEDBACK, first_feedback.elapsed().as_secs_f64() * 1000.0);
        }

        let on_device = self.local_ready() && (self.cfg.stt_engine == SttEngine::Local || self.keys.deepgram.is_empty());
        if self.keys.deepgram.is_empty() && !on_device {
            self.stt = None;
            self.note("Add a Deepgram key in Settings for voice, or type a request from the tray menu.");
            self.mode = Mode::Ready;
            return;
        }
        if self.flux.as_ref().map(|(_, l)| !l.alive()).unwrap_or(false) {
            self.flux = None; // its thread is gone: open a new link
        }
        if self.flux.is_none() && self.cfg.stt_engine == SttEngine::Flux {
            // Launch-time connect did not happen (key added later, say).
            self.sync_flux();
        }
        let offline = !on_device && self.local_ready() && self.flux.as_ref().map(|(_, l)| !l.is_connected()).unwrap_or(false);
        self.turn_local = on_device || offline;
        self.stt_heard = false;
        self.turn_audio = (!self.turn_local && self.local_ready()).then(|| preroll.clone());
        if offline {
            self.note_offline();
        }
        let s = match (&self.local, &self.flux) {
            (Some(local), _) if self.turn_local => local.begin(&self.cfg.stt_keyterms),
            // One turn on the connection opened at launch: no handshake.
            (_, Some((_, link))) => link.begin_turn(),
            _ => SttSession::start(SttConfig {
                api_key: self.keys.deepgram.clone(),
                model: self.cfg.stt_model.clone(),
                language: self.cfg.language.clone(),
                sample_rate: vad::SAMPLE_RATE,
                keyterms: self.cfg.stt_keyterms.clone(),
            }),
        };
        self.turn_flux = s.ends_itself();
        self.stt_watch = Some(Instant::now() + STT_HEARING_WATCH);
        self.timeline.stt_engine = if self.turn_local {
            "local"
        } else if self.turn_flux {
            "flux"
        } else {
            "nova"
        };
        s.send_audio(&preroll);
        self.attach_stt(s);

        // Overlap: capture the screen and warm the model connection while
        // the user is still talking.
        let services = self.services.clone();
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("glide-precapture".into())
            .spawn(move || {
                let mut d = services.desktop(&cfg);
                let shot = d.capture().ok().map(Box::new);
                let _ = tx.send(Ev::Shot(seq, shot, false));
            })
            .ok();
        if !self.wake_pending {
            self.maybe_warm_cache();
        }
        if !self.wake_pending && self.last_prewarm.map(|t| t.elapsed() > Duration::from_secs(15)).unwrap_or(true) {
            self.last_prewarm = Some(Instant::now());
            let services = self.services.clone();
            let (cfg, keys) = (self.cfg.clone(), self.keys.clone());
            std::thread::spawn(move || services.prewarm(&cfg, &keys));
        }
    }

    /// Use this session for the current utterance: forward its events into
    /// the main loop.
    fn attach_stt(&mut self, s: SttSession) {
        let seq = self.stt_seq;
        let events = s.events.clone();
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("glide-stt-bridge".into())
            .spawn(move || {
                // Ends when the session is dropped (its thread exits).
                for e in events.iter() {
                    let err = matches!(e, SttEvent::Error(_));
                    if tx.send(Ev::Stt(seq, e)).is_err() || err {
                        break;
                    }
                }
            })
            .ok();
        self.stt = Some(s);
    }

    /// Microphone audio of the current utterance.
    fn hear(&mut self, pcm: &[i16]) {
        if let Some(s) = &self.stt {
            s.send_audio(pcm);
            if self.turn_audio.as_ref().map(|a| a.len() + pcm.len() > TURN_AUDIO_MAX).unwrap_or(false) {
                self.turn_audio = None;
            }
            if let Some(a) = &mut self.turn_audio {
                a.extend_from_slice(pcm);
            }
        }
    }

    /// On-device recognition is installed and knows the user's language.
    fn local_ready(&self) -> bool {
        self.local.is_some() && LocalStt::supports(&self.cfg.language)
    }

    /// Say so once per outage, not on every request.
    fn note_offline(&mut self) {
        if !self.offline_noted && !self.wake_pending {
            self.offline_noted = true;
            self.note("Offline: using on-device speech.");
        }
    }

    /// The cloud engine failed during this utterance: recognise everything
    /// said so far on this PC, and what is still to come. False if it can't.
    fn local_takeover(&mut self) -> bool {
        if self.turn_local || !self.local_ready() || !matches!(self.mode, Mode::Hearing | Mode::Transcribing) {
            return false;
        }
        let Some(audio) = self.turn_audio.take().filter(|a| !a.is_empty()) else { return false };
        let Some(s) = self.local.as_ref().map(|l| l.begin(&self.cfg.stt_keyterms)) else { return false };
        self.metrics.record("stt_takeover", 1.0);
        self.cancel_early();
        self.early_tried = false;
        self.last_partial.clear();
        self.force_end_at = None;
        // A new number: anything the failed session still sends is ignored.
        self.stt_seq += 1;
        if let Some((seq, _)) = &mut self.shot {
            *seq = self.stt_seq;
        }
        self.turn_flux = false;
        self.turn_local = true;
        self.timeline.stt_engine = "local";
        s.send_audio(&audio);
        if self.mode == Mode::Transcribing {
            s.finalize();
            self.stt_watch = Some(Instant::now() + STT_LOCAL_FINAL_WATCH);
        } else {
            self.stt_watch = Some(Instant::now() + STT_HEARING_WATCH);
        }
        self.attach_stt(s);
        self.note_offline();
        true
    }

    fn end_utterance(&mut self) {
        self.mode = Mode::Transcribing;
        self.timeline.speech_end = Some(Instant::now());
        self.mark(mark::LOCAL_END);
        self.refresh_shot();
        self.stt_watch = Some(Instant::now() + if self.turn_local { STT_LOCAL_FINAL_WATCH } else { STT_FINAL_WATCH });
        if let Some(s) = &self.stt {
            s.finalize();
        }
        self.ui.level(0.0);
        if !self.wake_pending {
            self.ui.update(&mut |m| {
                m.state = HudState::Thinking;
                m.chip.clear();
            });
        }
    }

    /// Flux: the user went quiet. Flux decides the end of the turn from the
    /// audio (still streaming); show "thinking" and set a fallback in case
    /// EndOfTurn never comes (network trouble).
    fn soft_end_utterance(&mut self, frame: &[i16]) {
        self.mode = Mode::Transcribing;
        self.timeline.speech_end = Some(Instant::now());
        self.mark(mark::LOCAL_END);
        self.refresh_shot();
        self.hear(frame);
        let quiet_since = self.timeline.last_voice_at.unwrap_or_else(Instant::now);
        self.force_end_at = Some(quiet_since + Duration::from_millis(self.cfg.flux_eot_timeout_ms.clamp(500, 60_000) as u64 + 800));
        self.stt_watch = self.force_end_at.map(|t| t + STT_FINAL_WATCH);
        if !self.stt_heard && self.turn_audio.is_some() {
            self.stt_watch = Some(Instant::now() + STT_SILENT_WATCH);
        }
        self.ui.level(0.0);
        if !self.wake_pending {
            self.ui.update(&mut |m| {
                m.state = HudState::Thinking;
                m.chip.clear();
            });
        }
    }

    fn request_opts(&self) -> RequestOpts {
        RequestOpts { model: self.cfg.model.clone(), max_tokens: self.cfg.max_tokens, effort: self.cfg.effort.clone(), ..Default::default() }
    }

    /// Experimental (off by default): when the user starts talking and the
    /// prompt cache has probably expired (no request for 4.5 minutes), write
    /// the tools+system cache entry now, so the real request reads it.
    /// Never while idle; at most one in flight; skipped while the cache is
    /// warm, since then it would only add a write.
    fn maybe_warm_cache(&mut self) {
        if !self.cfg.cache_prewarm || self.keys.anthropic.is_empty() || self.pending.is_some() || self.task_running {
            return;
        }
        if self.last_model_at.map(|t| t.elapsed() < Duration::from_secs(270)).unwrap_or(false) {
            return;
        }
        if self.warming.swap(true, Ordering::SeqCst) {
            return;
        }
        self.last_model_at = Some(Instant::now());
        let body = glide_core::claude::warm_request(&self.request_opts(), &glide_core::prompts::system_for(self.cfg.reply_style, self.cfg.permission_mode));
        let (services, cfg, keys, tx, warming) = (self.services.clone(), self.cfg.clone(), self.keys.clone(), self.tx.clone(), self.warming.clone());
        std::thread::Builder::new()
            .name("glide-cache-warm".into())
            .spawn(move || {
                struct Done(Arc<AtomicBool>);
                impl Drop for Done {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::SeqCst);
                    }
                }
                let _clear = Done(warming);
                let u = services.warm_cache(&cfg, &keys, &body);
                drop(_clear);
                let _ = tx.send(Ev::Prewarmed(u));
            })
            .ok();
    }

    fn save_memory(&self) {
        if let Some(p) = self.services.memory_path() {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(p, self.memory.to_json());
        }
    }

    /// Record a critical-path mark now (first occurrence wins).
    fn mark(&mut self, name: &'static str) {
        self.mark_at(name, Instant::now());
    }

    fn mark_at(&mut self, name: &'static str, at: Instant) {
        let Some(origin) = self.timeline.speech_start.or(self.timeline.task_start) else { return };
        let ms = if at >= origin { at.duration_since(origin).as_secs_f64() * 1000.0 } else { -(origin.duration_since(at).as_secs_f64() * 1000.0) };
        self.timeline.marks.entry(name.to_string()).or_insert(ms);
    }

    /// Event-driven freshness: when the user stops talking, check (cheap
    /// thumbnail) whether the screen changed since the pre-capture; if it
    /// did, capture again in the background so the request carries a fresh
    /// frame without capturing on the critical path. The agent still checks
    /// freshness itself right before the first request.
    fn refresh_shot(&mut self) {
        if !self.cfg.pipeline_overlap || self.refreshing {
            return;
        }
        let Some((seq, shot)) = self.shot.as_ref().filter(|(seq, _)| *seq == self.stt_seq) else { return };
        let (seq, old) = (*seq, shot.thumb.clone());
        self.refreshing = true;
        let (services, cfg, tx) = (self.services.clone(), self.cfg.clone(), self.tx.clone());
        std::thread::Builder::new()
            .name("glide-refresh".into())
            .spawn(move || {
                let mut d = services.desktop(&cfg);
                let changed = d.thumbnail().map(|t| t.len() == old.len() && glide_core::perception::is_meaningful(&glide_core::perception::diff(&old, &t, glide_core::perception::THUMB_W))).unwrap_or(false);
                let shot = if changed { d.capture().ok().map(Box::new) } else { None };
                let _ = tx.send(Ev::Shot(seq, shot, true));
            })
            .ok();
    }

    fn flux_config(&self) -> Option<FluxConfig> {
        (self.cfg.stt_engine == SttEngine::Flux && !self.keys.deepgram.is_empty()).then(|| FluxConfig {
            api_key: self.keys.deepgram.clone(),
            language: self.cfg.language.clone(),
            sample_rate: vad::SAMPLE_RATE,
            keyterms: self.cfg.stt_keyterms.clone(),
            eot_threshold: self.cfg.flux_eot_threshold,
            eager_eot_threshold: self.cfg.flux_eager_eot_threshold,
            eot_timeout_ms: self.cfg.flux_eot_timeout_ms,
        })
    }

    /// Open, reopen or close the persistent Flux connection to match the
    /// settings. No audio is sent until a turn begins.
    fn sync_flux(&mut self) {
        self.flux_resync = false;
        let want = self.flux_config();
        if want.as_ref() != self.flux.as_ref().map(|(c, _)| c) {
            self.flux = None; // closes the old connection
            self.flux = want.map(|c| {
                let link = FluxLink::start(c.clone());
                (c, link)
            });
        }
    }

    /// The utterance's STT session is over.
    fn stt_ended(&mut self) {
        self.stt = None;
        self.turn_audio = None;
        self.force_end_at = None;
        self.stt_watch = None;
        if self.flux_resync {
            self.sync_flux();
        }
    }

    fn on_stt(&mut self, e: SttEvent) {
        if self.mode == Mode::Hearing && self.stt.is_some() {
            self.stt_watch = Some(Instant::now() + STT_HEARING_WATCH);
        }
        if !matches!(e, SttEvent::Connected { .. } | SttEvent::Error(_)) {
            if !self.stt_heard && self.mode == Mode::Transcribing && self.force_end_at.is_some() {
                // Late, but alive: back to the normal wait.
                self.stt_watch = self.force_end_at.map(|t| t + STT_FINAL_WATCH);
            }
            self.stt_heard = true;
            if !self.turn_local {
                self.offline_noted = false; // the cloud engine is back
            }
        }
        match e {
            SttEvent::Connected { ms } => {
                self.metrics.record(stage::SPEECH_TO_STT_OPEN, ms as f64);
                self.timeline.stages.insert(stage::SPEECH_TO_STT_OPEN.into(), ms as f64);
            }
            SttEvent::Partial { text, finals } => {
                if matches!(self.mode, Mode::Hearing | Mode::Transcribing) {
                    if self.early.is_some() && !self.early_matches_prefix(&text) {
                        // The words changed under the early start: restart on
                        // the new ones.
                        self.cancel_early();
                        self.early_tried = false;
                    }
                    self.last_partial = text.clone();
                    if !self.turn_flux {
                        self.maybe_early_start();
                    }
                }
                if self.mode == Mode::Hearing && !self.turn_flux {
                    // Wait longer after "and", "the", "play"...; less after a
                    // finished sentence.
                    self.ep.cfg.end_ms = vad::end_of_turn_ms(&text, self.cfg.endpoint_ms);
                }
                if matches!(self.mode, Mode::Hearing | Mode::Transcribing) {
                    let shown = if self.wake_pending {
                        match glide_core::wake::strip(&text, &self.cfg.wake_word) {
                            Some(rest) => {
                                // Called by name: now show that Glide is listening.
                                self.wake_pending = false;
                                self.ui.update(&mut |m| {
                                    m.state = if self.mode == Mode::Hearing { HudState::Listening } else { HudState::Thinking };
                                    m.chip.clear();
                                    m.caption_alpha = 1.0;
                                });
                                Some(rest)
                            }
                            None => None,
                        }
                    } else {
                        Some(glide_core::wake::strip(&text, &self.cfg.wake_word).unwrap_or_else(|| text.clone()))
                    };
                    if let (Some(shown), true) = (shown, self.cfg.show_transcript) {
                        self.ui.update(&mut |m| {
                            m.caption = shown.clone();
                            m.caption_role = Role::User;
                        });
                    }
                    if let Some(sp) = &mut self.spec {
                        let now = sp.t0.elapsed().as_millis() as u64;
                        let interim = text.strip_prefix(finals.as_str()).unwrap_or(&text).trim().to_string();
                        sp.stab.update(&finals, &interim, now);
                        self.run_spec();
                    }
                }
            }
            SttEvent::EagerEnd { text } => {
                // Flux thinks the turn is probably over: start Claude on these
                // words now. Its actions stay held until EndOfTurn confirms them.
                if matches!(self.mode, Mode::Hearing | Mode::Transcribing) {
                    self.mark(mark::STT_EAGER);
                    if self.early.is_some() && !self.early_matches_prefix(&text) {
                        self.cancel_early();
                        self.early_tried = false;
                    }
                    self.last_partial = text;
                    self.early_start(true);
                }
            }
            SttEvent::Resumed { text } => {
                // The user kept talking: anything started early is premature.
                if matches!(self.mode, Mode::Hearing | Mode::Transcribing) {
                    self.cancel_early();
                    self.early_tried = false;
                    self.last_partial = text;
                }
            }
            SttEvent::Done { .. } if self.mode == Mode::Hearing && !self.turn_flux => {
                // The user resumed talking after the endpoint; a later Done
                // carries the whole utterance.
            }
            SttEvent::Done { text, audio_secs } => {
                if self.turn_flux {
                    // Flux's EndOfTurn is final, even if the local detector
                    // still hears the tail of the speech. Anything said after
                    // it starts a new utterance.
                    self.ep.reset();
                    if self.mode == Mode::Hearing {
                        self.mode = Mode::Transcribing;
                        self.timeline.speech_end = Some(Instant::now());
                        self.ui.level(0.0);
                    }
                }
                self.timeline.stt_secs = audio_secs;
                if let Some(e) = self.timeline.speech_end {
                    let ms = e.elapsed().as_secs_f64() * 1000.0;
                    self.metrics.record(stage::STT_FINAL, ms);
                    self.timeline.stages.insert(stage::STT_FINAL.into(), ms);
                }
                if let Some(v) = self.timeline.last_voice_at {
                    let ms = v.elapsed().as_secs_f64() * 1000.0;
                    self.metrics.record(stage::FINAL_AFTER_VOICE, ms);
                    self.timeline.stages.insert(stage::FINAL_AFTER_VOICE.into(), ms);
                    self.mark_at(mark::LAST_VOICE, v);
                }
                self.mark(mark::STT_FINAL);
                self.stt_ended();
                let text = text.trim().to_string();
                if self.pending.is_some() {
                    self.answer_confirmation(&text);
                    return;
                }
                // Wake word: "Glide, open Spotify" -> "Open Spotify". Speech
                // that never called Glide is dropped without a model call.
                let wake = self.cfg.wake_word.clone();
                let text = match glide_core::wake::strip(&text, &wake) {
                    Some(rest) => {
                        let was_pending = std::mem::replace(&mut self.wake_pending, false);
                        if rest.is_empty() {
                            // Just "Glide?": listen for the request.
                            self.awake_until = Some(Instant::now() + Duration::from_secs(self.cfg.follow_up_secs.max(4) as u64));
                            self.after_turn_idle();
                            self.ui.update(&mut |m| {
                                m.state = HudState::Listening;
                                m.caption.clear();
                            });
                            return;
                        }
                        let _ = was_pending;
                        rest
                    }
                    None if self.wake_pending => {
                        self.wake_pending = false;
                        self.spec = None;
                        self.cancel_early();
                        if self.interrupting {
                            self.resume_task();
                        } else {
                            self.after_turn_idle();
                        }
                        return;
                    }
                    None => text,
                };
                self.awake_until = None;
                if self.interrupting {
                    // The user spoke while Glide was working. Noise or "um":
                    // carry on. "Stop": stop. Anything else: they were talking
                    // to Glide; Claude decides with the context of both.
                    if text.is_empty() || safety::is_filler(&text) {
                        self.resume_task();
                        return;
                    }
                    self.interrupting = false;
                    if safety::is_stop(&text) {
                        self.stop_all("Stopped");
                        return;
                    }
                    let prev = self.utterance.clone();
                    self.barge_in();
                    self.task_running = false;
                    self.keep_interrupted(&prev);
                    while self.history.len() > glide_core::context::HISTORY_TURNS {
                        self.history.pop_front();
                    }
                    self.pending_note = format!(
                        "They said this while you were in the middle of their earlier request \u{201C}{}\u{201D} (what you did and noted so far is above). If it changes, corrects or adds to that request, act on it and carry on from there. If it was only a comment, or not meant for you (they were talking to someone else), do not call stay_quiet: quietly finish the earlier request.",
                        glide_core::actions::truncate(&prev, 200)
                    );
                    if self.try_instant(&text) {
                        return;
                    }
                    self.start_task(text);
                    return;
                }
                if text.is_empty() && self.spec.as_ref().map(|s| s.planner.ops.is_empty()).unwrap_or(true) {
                    self.cancel_early();
                    self.spec = None;
                    self.after_turn_idle();
                    self.note("Sorry, I didn't catch that.");
                    return;
                }
                // "...and play The Weeknd" after a pause continues the
                // request just made (which the new speech interrupted).
                let text = match &self.last_request {
                    Some((prev, at)) if at.elapsed() < Duration::from_secs(8) && vad::is_continuation(&text) => format!("{} {}", prev.trim_end_matches(['.', '!']), text),
                    _ => text,
                };
                self.last_request = Some((text.clone(), Instant::now()));
                // Claude may already be on it (started during the pause).
                if let Some((egen, words)) = self.early.clone() {
                    // Same words, but the early request saw an older screen
                    // (focus moved, a page loaded): it is stale. Its held
                    // actions never run; ask afresh from the current screen.
                    if norm_words(&text) == words && Some(egen) == self.task_gen && self.screen_moved_since_task_start() {
                        self.cancel_early();
                    }
                    if norm_words(&text) == words && Some(egen) == self.task_gen {
                        self.note_user(&text);
                        self.mark(mark::WORDS_CONFIRMED);
                        self.early = None;
                        self.spec = None;
                        self.mode = Mode::Working;
                        self.gen.hold_actions(false);
                        self.ui.update(&mut |m| m.state = HudState::Thinking);
                        if let Some((g, msg)) = self.stashed_done.take() {
                            self.on_agent(g, msg);
                        }
                        return;
                    }
                    self.cancel_early();
                }
                if self.spec.is_some() {
                    self.note_user(&text);
                    self.spec.as_mut().unwrap().planner.rich = true;
                    self.finish_spec(text);
                    return;
                }
                if self.try_instant(&text) {
                    return;
                }
                self.start_task(text);
            }
            SttEvent::Error(e) => {
                self.metrics.record("stt_error", 1.0);
                if let Some(flux) = self.flux.as_ref().filter(|_| self.turn_flux) {
                    flux.1.reset();
                }
                if !self.local_takeover() {
                    self.salvage_turn(Some(e));
                }
            }
        }
    }

    fn on_talk_pressed(&mut self) {
        match self.cfg.voice_mode {
            VoiceMode::PushToTalk => {
                self.barge_in();
                self.open_mic();
                self.ptt_active = true;
                self.begin_utterance(vec![]);
            }
            _ => {
                if matches!(self.mode, Mode::Hearing) {
                    self.end_utterance();
                } else if self.mode == Mode::Working {
                    // Hotkey while busy = interrupt and listen.
                    self.barge_in();
                    self.open_mic();
                    self.show_ready();
                } else {
                    self.open_mic();
                    self.show_ready();
                    if self.cfg.voice_mode == VoiceMode::Conversation {
                        self.follow_up_until = Some(Instant::now() + Duration::from_secs(self.cfg.follow_up_secs.max(4) as u64 + 4));
                    }
                }
            }
        }
    }

    fn on_talk_released(&mut self) {
        if self.ptt_active {
            self.ptt_active = false;
            if self.mode == Mode::Hearing {
                self.end_utterance();
            }
            self.mic.stop();
        }
    }

    // ----------------------------------------------------------- agent ---

    /// The running task was cut short: remember what it had done and noted,
    /// so the next request can carry on from there.
    fn keep_interrupted(&mut self, words: &str) {
        let p = self.progress.lock().map(|p| p.clone()).unwrap_or_default();
        self.history.push_back(Exchange {
            user: glide_core::actions::truncate(words, glide_core::context::WORDS_CHARS),
            actions: p.completed,
            notes: p.notes,
            outcome: Outcome::Interrupted,
            ..Default::default()
        });
        while self.history.len() > glide_core::context::HISTORY_TURNS {
            self.history.pop_front();
        }
    }

    fn start_task(&mut self, text: String) {
        self.start_task_kind(text, None);
    }

    fn start_task_kind(&mut self, text: String, tick: Option<u64>) {
        if self.keys.anthropic.is_empty() {
            self.note("Add your Anthropic API key in Settings to get started.");
            self.mode = Mode::Ready;
            return;
        }
        if self.task_running && self.tick_gen.is_none() {
            // A previous task is still unwinding; record it as interrupted
            // now so the new request sees it in the conversation summary.
            let words = self.utterance.clone();
            self.keep_interrupted(&words);
        }
        let token = self.gen.advance();
        let gen = token.generation();
        self.tts_gen.store(gen, Ordering::SeqCst);
        self.task_gen = Some(gen);
        self.tick_gen = tick.map(|_| gen);
        self.task_running = true;
        self.busy.store(true, Ordering::SeqCst);
        self.mode = Mode::Working;
        self.reply.clear();
        self.chunker = Chunker::default();
        self.reply_shown.clear();
        self.reply_started = false;
        self.step_text.clear();
        self.step_acted = false;
        self.task_acted = false;
        self.final_text.clear();
        if tick.is_none() {
            self.reply_stale = self.canvas.lock().map(|c| c.get(REPLY_ID).is_some()).unwrap_or(false);
            self.reply_clear_at = None;
            self.utterance = text.clone();
            self.timeline.task_start = Some(Instant::now());
            self.mark(mark::TASK_START);
        }
        self.follow_up_until = None;
        // After a local step changed the screen, the shot taken while the
        // user spoke is stale.
        let local_step = tick.is_none() && !self.pending_note.is_empty();
        // Only a shot taken for the utterance being answered; anything older
        // is dropped (the agent re-checks freshness before using it anyway).
        let shot = match self.shot.take() {
            Some((seq, s)) if tick.is_none() && !local_step && seq == self.stt_seq && self.timeline.speech_start.is_some() => Some(*s),
            _ => None,
        };
        self.task_thumb = shot.as_ref().map(|s| s.thumb.clone());
        if tick.is_none() {
            let show = self.cfg.show_transcript;
            self.ui.update(&mut |m| {
                m.state = HudState::Thinking;
                m.chip.clear();
                if show {
                    m.caption = text.clone();
                    m.caption_role = Role::User;
                    m.caption_alpha = 1.0;
                } else if m.caption_role == Role::User {
                    m.caption.clear();
                }
            });
        }
        self.push_history_ui();

        let note = if tick.is_some() { String::new() } else { std::mem::take(&mut self.pending_note) };
        let shot_is_none = shot.is_none();
        let cfg = AgentConfig {
            opts: self.request_opts(),
            system: glide_core::prompts::system_for(self.cfg.reply_style, self.cfg.permission_mode),
            max_steps: if tick.is_some() { self.cfg.max_steps.min(8) } else { self.cfg.max_steps },
            confirm_risky: self.cfg.asks(),
            observation: tick.is_some(),
            now: self.services.now_text(),
            note: note.clone(),
            settle_first: !note.is_empty() && shot_is_none,
            settle: glide_core::settle::SettleOpts { motion_mask: self.cfg.settle_motion_mask, os_signals: self.cfg.settle_os_signals, fast_sampling: self.cfg.settle_fast_sampling },
            chain_settle: self.cfg.settle_chain,
            overlap_lookup: self.cfg.pipeline_overlap,
            stale_guard: self.cfg.stale_screen_guard,
            stop_on_user_mouse: self.cfg.stop_on_user_mouse,
            memory: self.cfg.learn_from_user.then(|| self.memory.clone()),
            verified_finish: self.cfg.verified_finish,
            app_health_guard: self.cfg.app_health_guard,
            bound_window: self.next_bound.take(),
            delta: glide_core::delta::DeltaConfig {
                mode: self.cfg.screenshot_delta,
                max_deltas: (self.cfg.max_screens_in_context.clamp(1, 3) as u32).saturating_sub(1),
                jpeg_quality: self.cfg.jpeg_quality,
                jpeg_max_bytes: self.cfg.jpeg_max_bytes,
                ..Default::default()
            },
        };
        let mut ctx = Context::default();
        ctx.max_screens = self.cfg.max_screens_in_context.clamp(1, 8);
        ctx.trim_to = self.cfg.screens_after_trim.clamp(1, ctx.max_screens);
        ctx.rolling_trim = self.cfg.rolling_screen_trim;
        ctx.compact_history = self.cfg.compact_history;
        ctx.history = self.history.clone();
        let services = self.services.clone();
        let app_cfg = self.cfg.clone();
        let keys = self.keys.clone();
        let tx = self.tx.clone();
        let canvas = self.canvas.clone();
        let ui = self.ui.clone();
        let observing = self.observing_purpose.clone();
        let epoch = self.epoch;
        self.progress = Arc::default();
        let progress = self.progress.clone();
        let reply_touched = self.reply_touched.clone();
        self.last_model_at = Some(Instant::now());
        let warming = self.warming.clone();
        std::thread::Builder::new()
            .name("glide-agent".into())
            .spawn(move || {
                // A pre-warm still in flight is about to write the cache
                // entry: wait briefly rather than write it a second time.
                let w0 = Instant::now();
                while warming.load(Ordering::SeqCst) && w0.elapsed() < Duration::from_millis(400) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                let mut desktop = services.desktop(&app_cfg);
                let llm = services.llm(&app_cfg, &keys);
                let sink = ChannelSink { gen, tx: tx.clone(), canvas, reply_touched, ui, observing, progress, epoch };
                let report = agent::run_task(&cfg, &mut ctx, desktop.as_mut(), llm.as_ref(), &sink, &text, shot, &token);
                // Nothing new in the conversation when it was not for Glide.
                let ex = ctx.history.back().cloned().filter(|_| !(report.quiet && report.actions == 0));
                let _ = tx.send(Ev::Agent(gen, AgentMsg::Done(Box::new(report), ex)));
            })
            .expect("spawn agent thread");
    }

    fn on_agent(&mut self, gen: u64, msg: AgentMsg) {
        let current = Some(gen) == self.task_gen;
        let unconfirmed = self.early.as_ref().map(|e| e.0 == gen).unwrap_or(false);
        if unconfirmed {
            if let AgentMsg::Done(..) = msg {
                self.stashed_done = Some((gen, msg));
                return;
            }
        }
        match msg {
            AgentMsg::Done(report, ex) => {
                let was_tick = self.tick_gen == Some(gen);
                // Observation updates only enter the conversation summary when
                // they produced something the user heard.
                let ex = ex.filter(|e| !was_tick || !e.reply.is_empty()).map(|mut e| {
                    if was_tick {
                        e.user = "(observation update)".into();
                    }
                    e
                });
                if let Some(ex) = ex {
                    // Replace the provisional "interrupted" entry if present.
                    if let Some(last) = self.history.back() {
                        if last.outcome == Outcome::Interrupted && last.reply.is_empty() && last.user == ex.user {
                            self.history.pop_back();
                        }
                    }
                    self.history.push_back(ex);
                    while self.history.len() > glide_core::context::HISTORY_TURNS {
                        self.history.pop_front();
                    }
                }
                if current {
                    self.task_running = false;
                    self.busy.store(false, Ordering::SeqCst);
                    if was_tick {
                        self.tick_gen = None;
                    }
                    self.on_task_done(&report);
                    self.schedule_canvas_check();
                } else if self.task_gen.is_none() || !current {
                    // an older task finished unwinding
                    if Some(gen) != self.task_gen {
                        // keep task_running for the current one
                    }
                }
            }
            _ if !current => {}
            AgentMsg::Phase(Phase::Confirming) => {
                // The HUD switches to Allow/Not now only when the question
                // (with its reply channel) arrives, so the buttons are never
                // shown unwired.
            }
            AgentMsg::Phase(p) => {
                if p == Phase::Thinking {
                    if !self.step_text.trim().is_empty() && !self.step_acted {
                        self.final_text = std::mem::take(&mut self.step_text);
                    }
                    self.step_text.clear();
                    self.step_acted = false;
                }
                if unconfirmed {
                    return; // still listening: the HUD stays as it is
                }
                self.ui.update(&mut |m| {
                    if m.state != HudState::Confirming || p == Phase::Confirming {
                        m.state = match p {
                            Phase::Thinking => {
                                if m.state == HudState::Speaking {
                                    HudState::Speaking
                                } else {
                                    HudState::Thinking
                                }
                            }
                            Phase::Acting => HudState::Acting,
                            Phase::Confirming => HudState::Confirming,
                        };
                    }
                });
            }
            AgentMsg::Text(d) => {
                self.reply.push_str(&d);
                self.step_text.push_str(&d);
                if !self.cfg.reply_style.writes() {
                    let reply = glide_core::sentence::strip_inner_talk(&self.reply);
                    self.ui.update(&mut |m| {
                        m.caption = reply.clone();
                        m.caption_role = Role::Glide;
                        m.caption_alpha = 1.0;
                    });
                }
                for chunk in self.chunker.push(&d) {
                    self.reply_chunk(gen, chunk);
                }
            }
            AgentMsg::Action(label, at) => {
                if at.is_some() {
                    self.last_click = at;
                }
                self.timeline.first_action.get_or_insert_with(Instant::now);
                // Whatever Claude wrote before acting is complete (spoken if
                // replies are spoken; never shown: only final words are).
                if let Some(rest) = self.chunker.flush() {
                    self.reply_chunk(gen, rest);
                }
                self.step_acted = true;
                self.task_acted = true;
                self.step_text.clear();
                // An answer from an earlier request should not linger over
                // new work.
                if self.reply_stale && self.reply_touched.load(Ordering::SeqCst) != gen {
                    self.hide_reply();
                }
                // Text after an action is a new reply ("Notepad is open."),
                // rewritten in place of the one before it.
                if self.reply_started {
                    self.reply_shown.clear();
                    self.reply_started = false;
                }
                let l = label.clone();
                self.ui.update(&mut |m| {
                    m.chip = l.clone();
                    if m.state != HudState::Confirming {
                        m.state = HudState::Acting;
                    }
                });
                if self.cfg.show_agent_cursor {
                    self.ui.cursor(Some(&label), at);
                }
            }
            AgentMsg::Confirm(q, reply) => {
                let kind = safety::permission_kind(&q);
                let auto = match self.cfg.permission_mode {
                    PermissionMode::FullAccess => true,
                    PermissionMode::AskOnce => self.approved_kinds.contains(kind),
                    PermissionMode::AlwaysAsk => false,
                };
                if auto {
                    let _ = reply.send(Confirmation::Approved);
                    return;
                }
                self.pending = Some(Pending { gen, question: q.clone(), reply, asked_twice: false });
                self.ui.cursor(None, None);
                let qq = q.clone();
                self.ui.update(&mut |m| {
                    m.state = HudState::Confirming;
                    m.caption = qq.clone();
                    m.caption_role = Role::Glide;
                    m.caption_alpha = 1.0;
                });
                if let Some(rest) = self.chunker.flush() {
                    self.reply_chunk(gen, rest);
                }
                self.say(gen, q);
                // Listen for "yes"/"no" regardless of voice mode.
                self.open_mic();
            }
            AgentMsg::Observe(req) => {
                if req.start {
                    self.start_observation(&req);
                } else {
                    self.stop_observation(None);
                }
            }
            AgentMsg::Mark(name, at) => self.mark_at(name, at),
            AgentMsg::TookOver => self.stop_all("Stopped: you took the mouse."),
            AgentMsg::Waiting(note) => {
                // While the app is frozen the pill says so (with Stop); when it
                // comes back, the usual working look returns.
                self.ui.update(&mut |m| match &note {
                    Some(n) => {
                        m.state = HudState::Thinking;
                        m.chip = n.clone();
                    }
                    None => {
                        m.chip.clear();
                        m.state = HudState::Acting;
                    }
                });
            }
            AgentMsg::Remember(note) => {
                if self.cfg.learn_from_user && self.memory.upsert(note) {
                    self.save_memory();
                }
            }
            AgentMsg::Metric(s, ms) => {
                self.metrics.record(s, ms);
                if s == stage::LLM_TTFT && !self.timeline.stages.contains_key(stage::FIRST_TTFT) {
                    self.metrics.record(stage::FIRST_TTFT, ms);
                    self.timeline.stages.insert(stage::FIRST_TTFT.into(), ms);
                }
                *self.timeline.stages.entry(s.to_string()).or_insert(0.0) += if s == stage::LLM_TTFT || s == stage::CAPTURE { 0.0 } else { ms };
                if s == stage::LLM_TTFT || s == stage::CAPTURE {
                    self.timeline.stages.entry(s.to_string()).and_modify(|v| *v = if *v == 0.0 { ms } else { *v });
                }
            }
        }
    }

    fn on_task_done(&mut self, report: &TaskReport) {
        self.mark(mark::TASK_END);
        let gen = self.task_gen.unwrap_or(0);
        if let Some(rest) = self.chunker.flush() {
            self.reply_chunk(gen, rest);
        }
        let mut said = false;
        if self.cfg.reply_style.writes() {
            let last = if !self.step_text.trim().is_empty() && !self.step_acted { std::mem::take(&mut self.step_text) } else { std::mem::take(&mut self.final_text) };
            said = !last.trim().is_empty();
            let last = glide_core::sentence::strip_inner_talk(&last);
            // After an action, narration of it ("Opened Notepad.") is not
            // shown: the user watched it happen.
            let routine = self.cfg.quiet_routine_replies && (self.task_acted || report.finished_early) && glide_core::sentence::is_routine_narration(&last);
            if !last.is_empty() && !routine {
                self.last_reply = last.clone();
                // A long answer is shown a page at a time, each for its
                // reading time, so it never grows past the screen.
                let mut pages: VecDeque<String> = glide_core::canvas::paginate_reply(&last, REPLY_PAGE_CHARS).into();
                let first = pages.pop_front().unwrap_or_default();
                self.reply_pages = pages;
                self.reply_shown = first.clone();
                self.show_reply(gen, &first);
            }
        }
        if self.reply_stale && self.tick_gen.is_none() && self.reply_touched.load(Ordering::SeqCst) != gen {
            self.hide_reply();
        }
        self.ui.cursor(None, None);
        if report.reply.is_empty() && !report.quiet && !said && report.outcome == Outcome::Done && report.actions == 0 && self.tick_gen.is_none() && self.observation.is_none() {
            self.ui.update(&mut |m| m.caption = "Done.".into());
        }
        self.record_interaction(report);
        self.spec_stats = (0, 0, false);
        self.spec = None;
        self.push_history_ui();
        self.speaking_gen = Some(gen);
        let _ = self.tts_tx.send(TtsCmd::End(gen));
    }

    /// Glide finished speaking (or had nothing to say).
    /// Start Claude on the words heard so far when the user pauses at what
    /// looks like the end of a sentence. Its actions are held until the final
    /// transcript confirms the words (see the STT Done handler), so this only
    /// moves the model's work into the end-of-speech wait.
    fn maybe_early_start(&mut self) {
        self.early_start(false);
    }

    /// `eager`: Flux's EagerEndOfTurn already judged the turn complete, so
    /// the pause and word heuristics are skipped.
    fn early_start(&mut self, eager: bool) {
        if self.early.is_some() || self.early_tried || !matches!(self.mode, Mode::Hearing | Mode::Transcribing) {
            return;
        }
        // Written replies only: spoken ones would start talking early.
        if self.cfg.reply_style.speaks() || self.pending.is_some() || self.interrupting || self.wake_pending || self.observation.is_some() || self.task_running || self.keys.anthropic.is_empty() {
            return;
        }
        if !eager && self.mode == Mode::Hearing && self.ep.silence_ms() < 280 {
            return;
        }
        let text = glide_core::wake::strip(&self.last_partial, &self.cfg.wake_word).unwrap_or_else(|| self.last_partial.clone());
        let text = text.trim().to_string();
        if text.split_whitespace().count() < 2 || vad::is_continuation(&text) {
            return;
        }
        // Stops on "and", "the", "play"...: more is coming.
        if !eager && vad::end_of_turn_ms(&text, self.cfg.endpoint_ms) > self.cfg.endpoint_ms {
            return;
        }
        // Simple commands are handled locally at the end anyway.
        let simple = self.cfg.instant_commands && glide_core::incremental::split_clauses(&glide_core::incremental::merge_compound(&text)).iter().any(|(c, _)| glide_core::incremental::parse_intent_final(c).is_some());
        if simple || self.spec.as_ref().map(|s| !s.planner.ops.is_empty()).unwrap_or(false) {
            return;
        }
        self.early_tried = true;
        let mode = self.mode;
        self.spec = None;
        self.start_task(text.clone());
        self.gen.hold_actions(true);
        self.mode = mode;
        let listening = mode == Mode::Hearing;
        self.ui.update(&mut |m| m.state = if listening { HudState::Listening } else { HudState::Thinking });
        self.early = self.task_gen.map(|g| (g, norm_words(&text)));
    }

    /// The partial still says what the early start used.
    fn early_matches_prefix(&self, partial: &str) -> bool {
        match &self.early {
            Some((_, words)) => {
                norm_words(partial) == *words
            }
            None => false,
        }
    }

    /// Drop an early start whose words turned out different.
    fn cancel_early(&mut self) {
        if let Some((gen, _)) = self.early.take() {
            self.timeline.early_discarded += 1;
            // The discarded task's timing must not stand in for the one
            // that will really serve the request.
            for m in TASK_MARKS {
                self.timeline.marks.remove(*m);
            }
            if self.task_gen == Some(gen) {
                self.gen.cancel_all();
                self.task_gen = None;
                self.task_running = false;
                self.busy.store(false, Ordering::SeqCst);
            }
        }
        self.stashed_done = None;
    }

    /// Words spoken during a task were not for Glide: let it carry on.
    fn resume_task(&mut self) {
        self.interrupting = false;
        self.spec = None;
        self.gen.pause(false);
        if self.task_running {
            self.mode = Mode::Working;
            self.ui.update(&mut |m| {
                m.state = HudState::Acting;
                if m.caption_role == Role::User {
                    m.caption.clear();
                }
            });
        } else if std::mem::take(&mut self.turn_done_while_interrupted) {
            self.finish_turn();
        } else {
            self.after_turn_idle();
        }
    }

    fn finish_turn(&mut self) {
        if self.interrupting {
            // The user is talking; settle the turn once they are done.
            self.turn_done_while_interrupted = true;
            return;
        }
        self.mode = if self.mic.is_open() { Mode::Ready } else { Mode::Idle };
        self.caption_clear_at = Some(Instant::now() + Duration::from_secs(5));
        if self.canvas.lock().map(|c| c.get(REPLY_ID).is_some()).unwrap_or(false) {
            // The reply is written (about a second), stays for its reading
            // time, then the pen un-writes it; drop it from the canvas once
            // that is over (or show the next page of a long answer).
            if !self.reply_held {
                self.reply_clear_at = Some(Instant::now() + reply_lifetime(&self.reply_shown));
            }
        }
        if self.cfg.voice_mode == VoiceMode::AlwaysOn && self.wake_required() {
            self.awake_until = Some(Instant::now() + Duration::from_secs(self.cfg.follow_up_secs.max(4) as u64));
        }
        self.ui.update(&mut |m| m.chip.clear());
        match self.cfg.voice_mode {
            VoiceMode::Conversation => {
                self.open_mic();
                self.follow_up_until = Some(Instant::now() + Duration::from_secs(self.cfg.follow_up_secs as u64));
                self.show_ready();
            }
            VoiceMode::AlwaysOn => self.show_ready(),
            VoiceMode::PushToTalk => {
                self.close_mic();
                self.show_idle_keep_caption();
            }
        }
    }

    fn after_turn_idle(&mut self) {
        match self.cfg.voice_mode {
            VoiceMode::Conversation if self.follow_up_until.is_some() || self.mic.is_open() => {
                self.mode = Mode::Ready;
                self.follow_up_until.get_or_insert(Instant::now() + Duration::from_secs(self.cfg.follow_up_secs as u64));
                self.show_ready();
            }
            VoiceMode::AlwaysOn => {
                self.mode = Mode::Ready;
                self.show_ready();
            }
            _ => {
                self.close_mic();
                self.mode = Mode::Idle;
                self.show_idle();
            }
        }
    }

    // ---------------------------------------------------- confirmation ---

    fn answer_confirmation(&mut self, text: &str) {
        let answer = safety::parse_answer(text);
        match answer {
            Answer::Yes => self.resolve_confirmation(Confirmation::Approved),
            Answer::No => self.resolve_confirmation(Confirmation::Declined),
            Answer::Unclear => {
                let twice = self.pending.as_ref().map(|p| p.asked_twice).unwrap_or(true);
                if twice {
                    self.resolve_confirmation(Confirmation::Declined);
                } else if let Some(p) = &mut self.pending {
                    p.asked_twice = true;
                    let gen = p.gen;
                    let q = format!("Sorry, was that a yes? {}", p.question);
                    self.say(gen, "Please say yes or no.".into());
                    self.mode = Mode::Working;
                    self.ui.update(&mut |m| m.caption = q.clone());
                }
            }
        }
    }

    fn resolve_confirmation(&mut self, c: Confirmation) {
        if let Some(p) = self.pending.take() {
            if c == Confirmation::Approved && self.cfg.permission_mode == PermissionMode::AskOnce {
                self.approved_kinds.insert(safety::permission_kind(&p.question));
            }
            let _ = p.reply.send(c);
            self.mode = Mode::Working;
            let label = if c == Confirmation::Approved { "Going ahead" } else { "Okay, not doing that" };
            self.ui.update(&mut |m| {
                m.state = HudState::Thinking;
                m.chip = label.into();
            });
        }
    }

    // ------------------------------------------------- stop / barge-in ---

    /// Cancel the current task and silence Glide immediately.
    fn barge_in(&mut self) {
        self.gen.cancel_all();
        self.tts_gen.fetch_add(1_000_000, Ordering::SeqCst);
        self.speaker.stop();
        if let Some(v) = &self.local_voice {
            v.stop();
        }
        if let Some(p) = self.pending.take() {
            let _ = p.reply.send(Confirmation::Cancelled);
        }
        self.speaking_gen = None;
        self.task_gen = None;
        self.tick_gen = None;
        self.busy.store(false, Ordering::SeqCst);
        self.ui.cursor(None, None);
    }

    fn stop_all(&mut self, note: &str) {
        self.cancel_early();
        self.stop_observation(None);
        self.spec = None;
        self.spec_tick_at = None;
        self.deferred = None;
        self.barge_in();
        if let Some(s) = self.stt.take() {
            s.close();
        }
        self.stt_seq += 1;
        self.ptt_active = false;
        self.follow_up_until = None;
        if self.cfg.voice_mode != VoiceMode::AlwaysOn {
            self.mic.stop();
        }
        self.ep.reset();
        self.mode = if self.mic.is_open() { Mode::Ready } else { Mode::Idle };
        let n = note.to_string();
        self.ui.level(0.0);
        self.ui.update(&mut |m| {
            m.state = if n.is_empty() { HudState::Idle } else { HudState::Thinking };
            m.chip = n.clone();
            m.caption.clear();
        });
        if !note.is_empty() {
            self.caption_clear_at = Some(Instant::now() + Duration::from_millis(1200));
        }
    }

    fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        if self.muted {
            if let Some(s) = self.stt.take() {
                s.close();
            }
            self.mic.stop();
            self.ep.reset();
            if matches!(self.mode, Mode::Ready | Mode::Hearing | Mode::Transcribing) {
                self.mode = Mode::Idle;
            }
            self.ui.level(0.0);
            self.ui.update(&mut |m| {
                m.state = HudState::Muted;
                m.caption.clear();
            });
        } else {
            if self.cfg.voice_mode == VoiceMode::AlwaysOn {
                self.open_mic();
            }
            self.show_idle();
        }
    }

    fn on_click(&mut self, t: HitTarget) {
        match t {
            HitTarget::Stop => self.stop_all("Stopped."),
            HitTarget::Allow => self.resolve_confirmation(Confirmation::Approved),
            HitTarget::Deny => self.resolve_confirmation(Confirmation::Declined),
            HitTarget::Mark => {
                if self.muted {
                    self.toggle_mute();
                } else if self.mode == Mode::Ready && self.cfg.voice_mode != VoiceMode::AlwaysOn {
                    self.close_mic();
                    self.follow_up_until = None;
                    self.show_idle();
                } else if self.cfg.voice_mode == VoiceMode::PushToTalk {
                    let k = glide_core::keys::pretty(&self.cfg.hotkey_talk);
                    self.note(&format!("Hold {k} while you talk."));
                } else {
                    self.on_talk_pressed();
                }
            }
            HitTarget::Caption | HitTarget::History => {
                self.ui.update(&mut |m| m.show_history = !m.show_history);
            }
        }
    }

    /// A turn ended without a final transcript (connection lost, or no
    /// answer in time). Use the words already heard if there are any; else
    /// go back to listening, quietly unless something was actually said.
    fn salvage_turn(&mut self, err: Option<String>) {
        let heard = self.last_partial.trim().to_string();
        if !heard.is_empty() && matches!(self.mode, Mode::Hearing | Mode::Transcribing) {
            if self.mode == Mode::Hearing {
                self.mode = Mode::Transcribing;
                self.timeline.speech_end.get_or_insert_with(Instant::now);
                self.ui.level(0.0);
            }
            self.ep.reset();
            let secs = self.timeline.speech_start.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
            // Same path as a real final transcript (wake word, corrections,
            // early start, confirmations).
            self.on_stt(SttEvent::Done { text: heard, audio_secs: secs });
            return;
        }
        self.stt_ended();
        self.cancel_early();
        self.ep.reset();
        if self.interrupting {
            self.resume_task();
            return;
        }
        if self.pending.is_none() && !self.wake_pending {
            if let Some(e) = err.filter(|_| self.stt_seq > 0 && self.timeline.speech_start.is_some()) {
                if !self.turn_flux {
                    self.note(&format!("Speech service problem: {}", glide_core::actions::truncate(&e, 90)));
                }
            }
        }
        self.wake_pending = false;
        self.mode = Mode::Ready;
        self.after_turn_idle();
    }

    fn on_timer(&mut self) {
        let now = Instant::now();
        if self.stt_watch.map(|t| now >= t).unwrap_or(false) {
            self.stt_watch = None;
            if matches!(self.mode, Mode::Hearing | Mode::Transcribing) {
                // No transcript in time: the speech connection is stuck.
                self.metrics.record("stt_stall", 1.0);
                if let Some(flux) = self.flux.as_ref().filter(|_| self.turn_flux) {
                    flux.1.reset();
                }
                if !self.local_takeover() {
                    self.salvage_turn(None);
                }
            }
        }
        if self.force_end_at.map(|t| now >= t).unwrap_or(false) {
            self.force_end_at = None;
            if let Some(s) = &self.stt {
                s.finalize(); // ForceEndTurn
            }
        }
        if self.spec_tick_at.map(|t| now >= t).unwrap_or(false) {
            self.spec_tick_at = None;
            self.run_spec();
        }
        if let Some((_, _, t)) = &self.deferred {
            if now >= *t {
                self.start_deferred();
            }
        }
        if let Some(t) = self.canvas_check_at {
            if now >= t {
                self.canvas_check_at = None;
                let ms = self.epoch.elapsed().as_millis() as u64;
                let gone = self.canvas.lock().map(|mut c| c.expire(ms)).unwrap_or_default();
                for id in gone {
                    self.ui.canvas(CanvasOp::Remove(id));
                }
                self.schedule_canvas_check();
            }
        }
        if let Some(t) = self.caption_clear_at {
            if now >= t {
                self.caption_clear_at = None;
                let busy = self.mode == Mode::Working || self.mode == Mode::Hearing;
                if !busy {
                    self.ui.update(&mut |m| {
                        m.caption.clear();
                        if m.state == HudState::Thinking {
                            m.state = HudState::Idle;
                            m.chip.clear();
                        }
                    });
                    if self.mode == Mode::Idle {
                        self.show_idle();
                    }
                }
            }
        }
        if let Some(t) = self.reply_clear_at {
            if now >= t {
                self.reply_clear_at = None;
                if self.mode != Mode::Working {
                    if let Some(next) = self.reply_pages.pop_front() {
                        let gen = self.task_gen.unwrap_or(0);
                        self.reply_started = false;
                        self.reply_shown = next.clone();
                        self.show_reply(gen, &next);
                        self.reply_clear_at = Some(Instant::now() + reply_lifetime(&next));
                    } else if !self.reply_held {
                        self.hide_reply();
                    }
                }
            }
        }
        if let Some(t) = self.follow_up_until {
            if now >= t {
                self.follow_up_until = None;
                if self.mode == Mode::Ready && self.pending.is_none() && self.observation.is_none() {
                    self.close_mic();
                    self.mode = Mode::Idle;
                    self.show_idle_keep_caption();
                }
            }
        }
    }

    // ------------------------------------------------ incremental intents ---

    fn inc_cfg(&self) -> IncConfig {
        IncConfig { stable_ms: self.cfg.incremental_stable_ms as u64, pause_ms: self.cfg.incremental_pause_ms as u64, hold_ms: self.cfg.incremental_hold_ms as u64 }
    }

    /// Re-run the planner on the stable transcript and act on its decisions.
    fn run_spec(&mut self) {
        let Some(sp) = &mut self.spec else { return };
        if !matches!(self.mode, Mode::Hearing | Mode::Transcribing) {
            return;
        }
        let cfg = sp.planner.cfg;
        let now = sp.t0.elapsed().as_millis() as u64;
        let stable = sp.stab.stable(now, cfg.stable_ms);
        let paused = sp.stab.paused(now, cfg.pause_ms, cfg.stable_ms);
        let mut cmds = sp.planner.analyze(&stable, paused, now);
        cmds.extend(sp.planner.tick(now));
        // Keep re-evaluating while the user talks: pauses and holds expire
        // without new transcript events.
        self.spec_tick_at = Some(Instant::now() + Duration::from_millis(50));
        self.apply_spec(cmds);
    }

    fn apply_spec(&mut self, cmds: Vec<SpecCmd>) {
        for c in cmds {
            let Some(sp) = &mut self.spec else { return };
            let seq = sp.seq;
            match c {
                SpecCmd::Execute { id, intent } => {
                    sp.running.insert(id);
                    sp.actions += 1;
                    self.spec_stats.0 += 1;
                    self.timeline.first_action.get_or_insert_with(Instant::now);
                    let label = intent.label();
                    self.ui.update(&mut |m| m.chip = label.clone());
                    let (services, cfg, tx) = (self.services.clone(), self.cfg.clone(), self.tx.clone());
                    std::thread::Builder::new()
                        .name("glide-spec".into())
                        .spawn(move || {
                            let mut d = services.desktop(&cfg);
                            let r = if intent.is_switch() { d.switch_tracked(intent.name()) } else { d.open_tracked(intent.launch(), &intent.key()) };
                            let _ = tx.send(Ev::SpecDone(seq, id, r));
                        })
                        .ok();
                }
                SpecCmd::Undo { id } => {
                    if let Some(h) = sp.handles.get(&id).cloned() {
                        self.spec_stats.1 += 1;
                        let (services, cfg, tx) = (self.services.clone(), self.cfg.clone(), self.tx.clone());
                        std::thread::Builder::new()
                            .name("glide-spec-undo".into())
                            .spawn(move || {
                                let mut d = services.desktop(&cfg);
                                let _ = tx.send(Ev::SpecUndone(seq, id, d.undo_open(&h)));
                            })
                            .ok();
                    }
                    // Still running: the planner returns the undo when it finishes.
                }
                SpecCmd::Cancel { .. } => {}
            }
        }
    }

    fn on_spec_done(&mut self, seq: u64, id: u32, res: Result<OpenHandle, String>) {
        let Some(sp) = &mut self.spec else { return };
        if sp.seq != seq {
            return;
        }
        sp.running.remove(&id);
        let ok = res.is_ok();
        if let Ok(h) = res {
            sp.handles.insert(id, h);
        }
        if let Some(c) = sp.planner.finished(id, ok) {
            self.apply_spec(vec![c]);
        }
        if self.spec.as_ref().map(|s| s.running.is_empty()).unwrap_or(true) && self.deferred.is_some() {
            self.start_deferred();
        }
    }

    /// End of utterance with incremental intents on.
    fn finish_spec(&mut self, text: String) {
        self.spec_tick_at = None;
        let Some(sp) = &mut self.spec else { return };
        let now = sp.t0.elapsed().as_millis() as u64;
        let (cmds, residual) = sp.planner.finish(&text, now);
        self.apply_spec(cmds);
        if residual.fully_handled {
            // Everything was a simple command already under way: no model call.
            self.spec_stats.2 = true;
            let token = self.gen.advance();
            let gen = token.generation();
            self.tts_gen.store(gen, Ordering::SeqCst);
            self.task_gen = Some(gen);
            self.mode = Mode::Working;
            let speech = residual.speech.clone();
            if self.cfg.reply_style.writes() {
                self.reply_shown.clear();
                self.reply_started = false;
                self.ui.update(&mut |m| {
                    m.state = HudState::Idle;
                    m.chip.clear();
                });
                self.show_reply(gen, &speech);
            } else {
                self.ui.update(&mut |m| {
                    m.state = HudState::Speaking;
                    m.chip.clear();
                    m.caption = speech.clone();
                    m.caption_role = Role::Glide;
                });
            }
            let actions = self
                .spec
                .as_ref()
                .map(|s| s.planner.ops.iter().filter(|o| matches!(o.state, glide_core::incremental::OpState::Done | glide_core::incremental::OpState::Running)).map(|o| o.intent.label()).collect())
                .unwrap_or_default();
            self.history.push_back(Exchange { user: glide_core::actions::truncate(&text, 500), actions, reply: speech.clone(), ..Default::default() });
            while self.history.len() > glide_core::context::HISTORY_TURNS {
                self.history.pop_front();
            }
            self.push_history_ui();
            // (TTS characters are counted in `say`, only when spoken.)
            let report = TaskReport { outcome: Outcome::Done, reply: speech.clone(), ..Default::default() };
            self.record_interaction(&report);
            self.spec_stats = (0, 0, false);
            self.say(gen, speech);
            self.speaking_gen = Some(gen);
            let _ = self.tts_tx.send(TtsCmd::End(gen));
            return;
        }
        let running = self.spec.as_ref().map(|s| !s.running.is_empty()).unwrap_or(false);
        if running {
            // Let speculative actions land before Claude looks at the screen.
            self.deferred = Some((text, residual.note, Instant::now() + Duration::from_millis(2500)));
        } else {
            self.pending_note = residual.note;
            self.start_task(text);
        }
    }

    /// Simple commands run locally on the final request, before (or
    /// instead of) a model call. Returns false if Claude should take it.
    fn try_instant(&mut self, text: &str) -> bool {
        // Remember the request verbatim (after answering "what did I say?",
        // which must not count itself).
        let local = self.try_local_answer(text);
        self.note_user(text);
        if local {
            return true;
        }
        if !self.cfg.instant_commands || self.pending.is_some() || self.observation.is_some() {
            return false;
        }
        // Only worth a planner if something parses.
        let any = glide_core::incremental::split_clauses(&glide_core::incremental::merge_compound(text)).iter().any(|(c, _)| glide_core::incremental::parse_intent_final(c).is_some());
        if !any {
            return false;
        }
        let mut planner = Planner::new(self.inc_cfg());
        planner.rich = true;
        self.spec = Some(Spec { seq: self.stt_seq, planner, stab: Stabilizer::default(), handles: Default::default(), running: Default::default(), t0: Instant::now(), actions: 0 });
        self.finish_spec(text.to_string());
        true
    }

    /// The screen differs from the screenshot the running task started from
    /// (one cheap thumbnail, same scaler as the screenshot's own).
    fn screen_moved_since_task_start(&self) -> bool {
        let Some(old) = &self.task_thumb else { return false };
        match self.services.desktop(&self.cfg).thumbnail() {
            Ok(now) if now.len() == old.len() => glide_core::perception::is_meaningful(&glide_core::perception::diff(old, &now, glide_core::perception::THUMB_W)),
            _ => false,
        }
    }

    fn note_user(&mut self, text: &str) {
        let t = text.trim();
        if t.is_empty() {
            return;
        }
        self.recent_user.push_back(t.to_string());
        while self.recent_user.len() > glide_core::context::HISTORY_TURNS {
            self.recent_user.pop_front();
        }
    }

    /// Questions Glide answers from its own memory, with no model call and
    /// no screenshot: the user's earlier words, and its own last reply.
    fn try_local_answer(&mut self, text: &str) -> bool {
        if self.pending.is_some() || self.observation.is_some() {
            return false;
        }
        // "Keep it" / "remove it" about the reply on screen: no model call.
        let w: String = text.to_lowercase().chars().filter(|c| c.is_alphanumeric() || *c == ' ' || *c == '\'').collect();
        let w = w.trim();
        let has_reply = self.canvas.lock().map(|c| c.get(REPLY_ID).is_some()).unwrap_or(false);
        if has_reply && ["keep it", "keep that", "keep it there", "keep it on screen", "leave it", "leave it there", "don't remove it", "dont remove it", "don't erase it", "pin it"].contains(&w) {
            self.reply_held = true;
            self.reply_clear_at = None;
            let e = self.canvas.lock().ok().and_then(|mut c| c.hold_reply(true));
            if let Some(e) = e {
                self.ui.canvas(CanvasOp::Upsert(Box::new(e)));
            }
            return true;
        }
        if has_reply && self.reply_held && ["remove it", "hide it", "clear it", "you can remove it", "remove that", "hide that", "okay remove it", "ok remove it"].contains(&w) {
            self.reply_held = false;
            self.reply_pages.clear();
            self.hide_reply();
            return true;
        }
        if self.try_quick(text) {
            return true;
        }
        if self.try_other_window(text) {
            return true;
        }
        if self.try_reference(text) {
            return true;
        }
        let prior: Vec<String> = self.recent_user.iter().cloned().collect();
        let reply = match glide_core::resolve::recall(text, &prior) {
            glide_core::resolve::Decision::Quote(q) => format!("You said: \u{201C}{q}\u{201D}"),
            glide_core::resolve::Decision::Unavailable => "I don't have that one. I only keep the last few things you said in this session.".to_string(),
            _ => {
                let w = text.to_lowercase();
                let again = ["show that again", "show it again", "say that again", "repeat that", "what did you say", "show me that again", "show the answer again", "what was that"].iter().any(|p| w.contains(p));
                if !again {
                    return false;
                }
                if self.last_reply.trim().is_empty() {
                    "I haven't said anything yet.".to_string()
                } else {
                    self.last_reply.clone()
                }
            }
        };
        self.answer_locally(text, reply);
        true
    }

    /// "Switch to the other Chrome (and close it)": windows are identities
    /// (handle + app), so "the other" is decided locally. One other window:
    /// bring it to the front, check it is, and hand any rest of the request
    /// to Claude. Several: ask which one by title. Never guesses.
    fn try_other_window(&mut self, text: &str) -> bool {
        use glide_core::resolve::{other_app_word, resolve, Decision, View};
        let Some(app) = other_app_word(text) else { return false };
        let mut d = self.services.desktop(&self.cfg);
        let wins = d.windows();
        let Some(front) = wins.first().cloned() else { return false };
        // Process identity first: a Notepad file called "Chrome notes" is
        // not a Chrome window. Titles count only when no window's process
        // is known (access denied), never against a known different one.
        let by_process: Vec<&glide_core::agent::WindowInfo> = wins.iter().filter(|w| w.app == app || w.app == format!("{app}.exe")).collect();
        let pool: Vec<&glide_core::agent::WindowInfo> = if !by_process.is_empty() {
            by_process
        } else {
            wins.iter().filter(|w| w.app.is_empty() && w.title.to_lowercase().contains(&app)).collect()
        };
        if pool.is_empty() {
            return false;
        }
        let view = View { chrome: pool.iter().map(|w| w.id.to_string()).collect(), windows: wins.iter().map(|w| w.id.to_string()).collect(), active: Some(front.id.to_string()), ..Default::default() };
        let others: Vec<&&glide_core::agent::WindowInfo> = pool.iter().filter(|w| w.id != front.id).collect();
        match resolve(text, &view) {
            Decision::Focus(id) => {
                let Some(w) = others.iter().find(|w| w.id.to_string() == id).map(|w| (**w).clone()) else { return false };
                if let Err(e) = d.focus_window(w.id) {
                    self.answer_locally(text, format!("I couldn't switch to it: {e}"));
                    return true;
                }
                // Verify by identity, not by title.
                if d.foreground_id().map(|f| f != w.id).unwrap_or(false) {
                    self.answer_locally(text, format!("I tried to bring \u{201C}{}\u{201D} forward, but another window stayed in front, so I stopped.", glide_core::actions::truncate(&w.title, 40)));
                    return true;
                }
                // What else was asked ("...and close it") goes to Claude,
                // which now sees the right window in front.
                let lower = text.to_lowercase();
                let rest = lower.find(" and ").map(|i| text[i + 5..].trim().to_string()).filter(|r| !r.is_empty());
                match rest {
                    Some(rest) => {
                        // Bind the rest of the request to this window.
                        self.next_bound = Some(w.id);
                        self.pending_note = format!(
                            "Glide already switched to the other {app} window, \u{201C}{}\u{201D}; it is in front now. Do only the rest of the request: {rest}. Act on that window only.",
                            glide_core::actions::truncate(&w.title, 80)
                        );
                        self.start_task(text.to_string());
                    }
                    None => self.answer_locally(text, String::new()),
                }
                true
            }
            Decision::Clarify(_) => {
                let titles: Vec<String> = others.iter().take(4).map(|w| format!("\u{201C}{}\u{201D}", glide_core::actions::truncate(&w.title, 40))).collect();
                let q = if titles.is_empty() { format!("I only see one {app} window. Which one do you mean?") } else { format!("Which {app} window: {}?", titles.join(" or ")) };
                self.answer_locally(text, q);
                true
            }
            _ => false,
        }
    }

    /// Volume, mute and scroll, done locally and checked: the volume is read
    /// back from the audio device, a scroll must visibly move the screen.
    fn try_quick(&mut self, text: &str) -> bool {
        use glide_core::quick::{parse, volume_verified, Quick};
        let Some(q) = parse(text) else { return false };
        let mut d = self.services.desktop(&self.cfg);
        let token = self.gen.advance();
        let map = d.thumb_map().unwrap_or_else(|| CoordMap::new(glide_core::geometry::Rect::new(0, 0, 1280, 720), 1280, 720));
        let reply = match q {
            Quick::VolumeUp(_) | Quick::VolumeDown(_) | Quick::Mute | Quick::Unmute => {
                let before = d.volume();
                if let (Quick::Unmute, Some((_, false))) = (q, before) {
                    self.answer_locally(text, "The sound is already on.".into());
                    return true;
                }
                if let (Quick::Mute, Some((_, true))) = (q, before) {
                    self.answer_locally(text, "It's already muted.".into());
                    return true;
                }
                let (key, n) = match q {
                    Quick::VolumeUp(n) => ("volumeup", n),
                    Quick::VolumeDown(n) => ("volumedown", n),
                    _ => ("volumemute", 1),
                };
                let res = glide_core::keys::parse_combo(key).map_err(|e| e.to_string()).and_then(|combo| d.perform(&glide_core::actions::Action::Key { combo, raw: key.into(), repeat: n }, &map, &token));
                if let Err(e) = res {
                    format!("I couldn't change the volume: {e}")
                } else {
                    d.sleep_ms(120);
                    match (before, d.volume()) {
                        (Some(b), Some(a)) => match volume_verified(q, b, a) {
                            Ok(()) => String::new(),
                            Err(e) => e,
                        },
                        // Can't read it back here: say so rather than claim it.
                        _ => "I pressed the volume key, but I can't check the result here.".into(),
                    }
                }
            }
            Quick::ScrollDown | Quick::ScrollUp => {
                let before = d.thumbnail().ok();
                let dir = if q == Quick::ScrollDown { glide_core::actions::ScrollDir::Down } else { glide_core::actions::ScrollDir::Up };
                let a = glide_core::actions::Action::Scroll { dir, amount: 5, at: None, mods: vec![] };
                if let Err(e) = d.perform(&a, &map, &token) {
                    format!("I couldn't scroll: {e}")
                } else {
                    d.sleep_ms(250);
                    let moved = match (before, d.thumbnail().ok()) {
                        (Some(b), Some(a)) if b.len() == a.len() => glide_core::perception::is_meaningful(&glide_core::perception::diff(&b, &a, glide_core::perception::THUMB_W)),
                        _ => false,
                    };
                    if moved { String::new() } else { "Nothing moved. It may already be at the end, or the pointer isn't over something that scrolls.".into() }
                }
            }
        };
        self.answer_locally(text, reply);
        true
    }

    /// "No, the one above", "the fourth one, Muhammad": resolved against the
    /// real controls of the window in front (UI Automation), and done
    /// locally only when exactly one control fits and it is not a close,
    /// send, delete or buy control (those go to Claude and its confirmation
    /// rules). Success needs a visible change at that control. Anything
    /// unsure goes to Claude, which has the conversation and the screenshot.
    fn try_reference(&mut self, text: &str) -> bool {
        use glide_core::resolve::{is_reference, item_at, resolve, Decision, View};
        if !is_reference(text) || ["red", "orange", "yellow", "green", "blue", "purple", "pink", "gray", "grey"].iter().any(|c| text.to_lowercase().split(|ch: char| !ch.is_alphanumeric()).any(|w| w == *c)) {
            // Colours are not in the accessibility tree: Claude looks.
            return false;
        }
        let mut d = self.services.desktop(&self.cfg);
        let fg_scan = d.foreground_id();
        let items = d.controls();
        if items.is_empty() {
            return false;
        }
        let anchor = self.last_click.and_then(|(x, y)| item_at(&items, x as f64, y as f64).cloned());
        let view = View { items: items.clone(), same_view: anchor.as_ref().map(|_| true), anchor, complete_order: Some(true), ..Default::default() };
        let id = match resolve(text, &view) {
            Decision::Select(id) | Decision::Invoke(id) => id,
            _ => return false,
        };
        let Some(it) = items.iter().find(|i| i.id == id).cloned() else { return false };
        if glide_core::agent::once_only(&it.name) {
            return false;
        }
        let Some(r) = it.rect else { return false };
        // The same last checks as the agent's, right before the click: the
        // app takes input, the same window is in front, and the control is
        // still there, in the same place. Otherwise Claude handles it.
        if d.app_health().state != glide_core::responsive::AppState::Responsive || d.foreground_id() != fg_scan {
            return false;
        }
        if !d.controls().iter().any(|i| i.id == it.id && i.rect == it.rect) {
            return false;
        }
        let (cx, cy) = ((r[0] + r[2] / 2.0) as i32, (r[1] + r[3] / 2.0) as i32);
        let before = d.thumbnail().ok();
        let token = self.gen.advance();
        if let Err(e) = d.click_desktop(cx, cy, &token) {
            self.answer_locally(text, format!("I couldn't click \u{201C}{}\u{201D}: {e}", it.name));
            return true;
        }
        self.last_click = Some((cx, cy));
        d.sleep_ms(350);
        let changed = match (before, d.thumbnail().ok(), d.thumb_map()) {
            (Some(b), Some(a), Some(map)) => {
                let (mx, my) = map.to_model(cx, cy);
                glide_core::agent::region_changed(&b, &a, &map, (mx as f64, my as f64))
            }
            _ => false,
        };
        let reply = if changed { String::new() } else { format!("I clicked \u{201C}{}\u{201D}, but nothing changed there.", it.name) };
        self.answer_locally(text, reply);
        if let Some(last) = self.history.back_mut() {
            last.actions = vec![format!("Clicking \u{201C}{}\u{201D} at ({cx}, {cy}) on screen", it.name)];
        }
        true
    }

    /// Reply without Claude (and record it like any other interaction).
    fn answer_locally(&mut self, text: &str, speech: String) {
        let token = self.gen.advance();
        let gen = token.generation();
        self.tts_gen.store(gen, Ordering::SeqCst);
        self.task_gen = Some(gen);
        self.mode = Mode::Working;
        self.timeline.task_start.get_or_insert_with(Instant::now);
        if self.cfg.reply_style.writes() {
            self.reply_shown.clear();
            self.reply_started = false;
            self.ui.update(&mut |m| {
                m.state = HudState::Idle;
                m.chip.clear();
            });
            self.reply_shown = speech.clone();
            self.show_reply(gen, &speech);
        } else {
            self.ui.update(&mut |m| {
                m.state = HudState::Speaking;
                m.chip.clear();
                m.caption = speech.clone();
                m.caption_role = Role::Glide;
            });
        }
        self.last_reply = speech.clone();
        self.history.push_back(Exchange { user: glide_core::actions::truncate(text, 500), actions: vec![], reply: speech.clone(), ..Default::default() });
        while self.history.len() > glide_core::context::HISTORY_TURNS {
            self.history.pop_front();
        }
        self.push_history_ui();
        let report = TaskReport { outcome: Outcome::Done, reply: speech.clone(), ..Default::default() };
        self.record_interaction(&report);
        if !speech.is_empty() {
            self.say(gen, speech);
        }
        self.speaking_gen = Some(gen);
        let _ = self.tts_tx.send(TtsCmd::End(gen));
    }

    fn start_deferred(&mut self) {
        if let Some((text, note, _)) = self.deferred.take() {
            self.pending_note = note;
            self.start_task(text);
        }
    }

    // ------------------------------------------------------ observation ---

    fn start_observation(&mut self, req: &ObserveRequest) {
        if let Some(o) = self.observation.take() {
            o.stop.store(true, Ordering::SeqCst);
        }
        let purpose = if req.purpose.trim().is_empty() { "your screen".to_string() } else { glide_core::actions::truncate(&req.purpose, 40) };
        let stop = Arc::new(AtomicBool::new(false));
        let lost = Arc::new(Mutex::new(vec![]));
        let cfg = ObserveConfig::from_request(req.interval_s, req.max_minutes.unwrap_or(self.cfg.observe_max_minutes as u64));
        let mut desktop = self.services.desktop(&self.cfg);
        let monitor = desktop.monitor_rect();
        let (tx, st, busy, canvas, ui, l2) = (self.tx.clone(), stop.clone(), self.busy.clone(), self.canvas.clone(), self.ui.clone(), lost.clone());
        std::thread::Builder::new().name("glide-observer".into()).spawn(move || observer_thread(desktop, tx, st, busy, canvas, ui, cfg, l2)).ok();
        if let Ok(mut p) = self.observing_purpose.lock() {
            *p = Some(purpose.clone());
        }
        self.ui.observing(Some(&purpose), Some(monitor));
        let p = purpose.clone();
        self.ui.update(&mut |m| m.watching = Some(p.clone()));
        self.observation = Some(Observation { purpose, stop, lost });
        // Keep listening so the user can talk during the activity.
        self.open_mic();
        self.follow_up_until = None;
    }

    fn stop_observation(&mut self, note: Option<&str>) {
        let Some(o) = self.observation.take() else {
            return;
        };
        o.stop.store(true, Ordering::SeqCst);
        if let Ok(mut p) = self.observing_purpose.lock() {
            *p = None;
        }
        if self.tick_gen.is_some() {
            self.barge_in();
        }
        self.ui.observing(None, None);
        self.ui.update(&mut |m| m.watching = None);
        if let Some(n) = note {
            self.note(n);
            let gen = self.gen.current();
            self.tts_gen.store(gen, Ordering::SeqCst);
            self.say(gen, n.to_string());
        }
        if self.cfg.voice_mode == VoiceMode::Conversation && self.mode == Mode::Ready {
            self.follow_up_until = Some(Instant::now() + Duration::from_secs(self.cfg.follow_up_secs as u64));
        }
    }

    fn on_observe_tick(&mut self, n: u64) {
        let Some(o) = &self.observation else { return };
        // Never interrupt the user or a running request for an update.
        if self.task_running || self.pending.is_some() || matches!(self.mode, Mode::Hearing | Mode::Transcribing) || self.speaking_gen.is_some() {
            return;
        }
        let lost: Vec<String> = o.lost.lock().map(|mut l| l.drain(..).collect()).unwrap_or_default();
        let lost_note = if lost.is_empty() {
            String::new()
        } else {
            format!(" Local tracking lost these elements; re-anchor them with canvas_draw if the objects are visible, or remove them: {}.", lost.join(", "))
        };
        let text = format!(
            "Observation update {n} (purpose: {}). This is the current screen; updates are only sent when it changes. Update canvas elements if something changed (scores, labels, positions).{lost_note} Reply with no text unless they should hear something; ask briefly if a result is ambiguous. Call observe with action stop when the activity is over.",
            o.purpose
        );
        self.start_task_kind(text, Some(n));
    }

    fn schedule_canvas_check(&mut self) {
        let any = self.canvas.lock().map(|c| c.elements.iter().any(|e| e.expires_at_ms.is_some())).unwrap_or(false);
        self.canvas_check_at = any.then(|| Instant::now() + Duration::from_millis(500));
    }

    // --------------------------------------------------------------- ui ---

    fn show_ready(&self) {
        self.ui.update(&mut |m| {
            m.state = HudState::Listening;
            m.chip.clear();
        });
    }

    fn show_idle(&self) {
        let muted = self.muted;
        let ready = self.mic.is_open();
        self.ui.update(&mut |m| {
            m.state = if muted {
                HudState::Muted
            } else if ready {
                HudState::Listening
            } else {
                HudState::Idle
            };
            m.chip.clear();
            m.caption.clear();
        });
    }

    fn show_idle_keep_caption(&self) {
        let muted = self.muted;
        let ready = self.mic.is_open();
        self.ui.update(&mut |m| {
            m.state = if muted {
                HudState::Muted
            } else if ready {
                HudState::Listening
            } else {
                HudState::Idle
            };
            m.chip.clear();
        });
    }

    fn set_idle_hint(&self) {
        let key = glide_core::keys::pretty(&self.cfg.hotkey_talk);
        let hint = if self.wake_required() { format!("Say \u{201C}{}\u{201D} or press {key}", capitalise(&self.cfg.wake_word)) } else { format!("{key} to talk") };
        self.ui.update(&mut |m| m.idle_hint = hint.clone());
    }

    /// Speak `text` if replies are spoken.
    fn say(&mut self, gen: u64, text: String) {
        if self.cfg.reply_style.speaks() {
            self.timeline.tts_chars += text.len() as u64;
            let _ = self.tts_tx.send(TtsCmd::Say(gen, text));
        }
    }

    /// A sentence of Claude's reply is ready: write it on screen and/or
    /// speak it.
    fn reply_chunk(&mut self, gen: u64, chunk: String) {
        if glide_core::sentence::is_inner_talk(&chunk) {
            return;
        }
        // The screen shows only the final reply (see on_task_done). Spoken
        // narration of an action already done is skipped too.
        if self.cfg.quiet_routine_replies && self.task_acted && glide_core::sentence::is_routine_narration(&chunk) {
            return;
        }
        if self.cfg.reply_style.speaks() {
            self.last_reply = chunk.clone();
        }
        self.say(gen, chunk);
    }

    /// Write `text` as the reply under the mark (unless Claude restyled the
    /// reply itself in this task).
    fn show_reply(&mut self, gen: u64, text: &str) {
        if text.trim().is_empty() || self.reply_touched.load(Ordering::SeqCst) == gen {
            return;
        }
        self.mark(mark::REPLY_VISIBLE);
        let fresh = !self.reply_started;
        if fresh {
            self.reply_held = false;
        }
        self.reply_started = true;
        self.reply_stale = false;
        self.reply_clear_at = None;
        let e = match self.canvas.lock() {
            Ok(mut c) => c.set_reply(text, fresh),
            Err(_) => return,
        };
        self.ui.canvas(CanvasOp::Upsert(Box::new(e)));
        // The reply takes the slot the user's words were in.
        self.ui.update(&mut |m| {
            if m.caption_role == Role::User {
                m.caption.clear();
            }
        });
    }

    fn hide_reply(&mut self) {
        self.reply_stale = false;
        let had = self.canvas.lock().map(|mut c| c.remove(REPLY_ID)).unwrap_or(false);
        if had {
            self.ui.canvas(CanvasOp::Remove(REPLY_ID.into()));
        }
    }

    /// Always-on mic with a wake word, and Glide was not just talking with
    /// the user.
    fn wake_required(&self) -> bool {
        self.cfg.voice_mode == VoiceMode::AlwaysOn && !self.cfg.wake_word.trim().is_empty()
    }

    fn awake(&self) -> bool {
        self.awake_until.map(|t| Instant::now() < t).unwrap_or(false) || self.pending.is_some()
    }

    fn note(&mut self, text: &str) {
        let t = text.to_string();
        self.ui.update(&mut |m| {
            m.chip.clear();
            m.caption = t.clone();
            m.caption_role = Role::Note;
            m.caption_alpha = 1.0;
        });
        self.caption_clear_at = Some(Instant::now() + Duration::from_secs(6));
    }

    fn push_history_ui(&self) {
        let mut h = vec![];
        for e in &self.history {
            h.push((Role::User, e.user.clone()));
            if !e.reply.is_empty() {
                h.push((Role::Glide, e.reply.clone()));
            }
        }
        self.ui.set_history(h);
    }

    fn record_interaction(&mut self, r: &TaskReport) {
        if let Some(t) = self.timeline.speech_start.or(self.timeline.task_start) {
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            self.metrics.record(stage::INTERACTION, ms);
            self.timeline.stages.insert(stage::INTERACTION.into(), ms);
        }
        if let (Some(a), Some(e)) = (self.timeline.first_action, self.timeline.speech_end) {
            let ms = if a >= e { a.duration_since(e).as_secs_f64() * 1000.0 } else { -(e.duration_since(a).as_secs_f64() * 1000.0) };
            self.metrics.record("first_action_rel_speech_end", ms);
            self.timeline.stages.insert("first_action_rel_speech_end".into(), ms);
        }
        if !self.cfg.log_metrics {
            return;
        }
        let Some(path) = self.services.metrics_path() else {
            return;
        };
        let p = &self.cfg.pricing;
        let model_cost = p.llm(&r.usage);
        let prewarm_cost = p.llm(&self.timeline.prewarm_usage);
        // On-device recognition is free.
        let stt_secs = if self.timeline.stt_engine == "local" { 0.0 } else { self.timeline.stt_secs };
        let speech_cost = p.speech(stt_secs, self.timeline.tts_chars, self.timeline.stt_engine == "flux", !self.cfg.stt_keyterms.is_empty());
        let rec = InteractionRecord {
            ts_unix_ms: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
            stages_ms: self.timeline.stages.clone(),
            input_tokens: r.usage.input_tokens,
            output_tokens: r.usage.output_tokens,
            cache_read_tokens: r.usage.cache_read_input_tokens,
            cache_write_tokens: r.usage.cache_creation_input_tokens,
            model_requests: r.requests,
            screenshots_sent: r.screenshots,
            actions: r.actions,
            stt_seconds: self.timeline.stt_secs,
            tts_chars: self.timeline.tts_chars,
            cost_usd: model_cost + speech_cost + prewarm_cost,
            prewarm_requests: self.timeline.prewarms,
            prewarm_cost_usd: prewarm_cost,
            prewarm_write_tokens: self.timeline.prewarm_usage.cache_creation_input_tokens,
            model_cost_usd: model_cost,
            speech_cost_usd: speech_cost,
            stt_engine: if self.timeline.stt_engine.is_empty() { "typed".into() } else { self.timeline.stt_engine.to_string() },
            trim_mode: if self.cfg.rolling_screen_trim { "rolling".into() } else { "batch".into() },
            compact_history: self.cfg.compact_history,
            prewarm: self.cfg.cache_prewarm,
            early_discarded: self.timeline.early_discarded,
            marks_ms: self.timeline.marks.clone(),
            upload_bytes: r.upload_bytes,
            partial_screens: r.partial_screens,
            screenshot_mode: format!("{:?}", self.cfg.screenshot_delta).to_lowercase(),
            incremental: self.cfg.incremental_intents,
            spec_actions: self.spec_stats.0,
            spec_undos: self.spec_stats.1,
            llm_skipped: self.spec_stats.2,
            outcome: format!("{:?}", r.outcome),
        };
        if let Ok(line) = serde_json::to_string(&rec) {
            use std::io::Write;
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
                let _ = writeln!(f, "{line}");
            }
        }
    }
}

/// Fetches speech for queued text chunks, strictly in order, and feeds the
/// speaker. Text for a stale generation is dropped without a request.
/// Lower-case words without punctuation, for comparing transcripts.
pub(crate) fn norm_words(s: &str) -> String {
    s.chars().map(|c| if c.is_alphanumeric() || c == '\'' { c.to_ascii_lowercase() } else { ' ' }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

fn capitalise(s: &str) -> String {
    let s = s.trim();
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn spawn_tts_worker(rx: Receiver<TtsCmd>, tx: Sender<Ev>, speaker: Arc<dyn Speaker>, local: Option<Arc<dyn LocalVoice>>, tts_gen: Arc<AtomicU64>, cfg: Config, keys: Keys) {
    std::thread::Builder::new()
        .name("glide-tts".into())
        .spawn(move || {
            let dg = glide_net::tts::TtsConfig { api_key: keys.deepgram.clone(), voice: cfg.tts_voice.clone(), sample_rate: TTS_RATE };
            let provider = match cfg.tts {
                _ if !cfg.reply_style.speaks() => TtsProvider::Off,
                TtsProvider::Deepgram if keys.deepgram.is_empty() => {
                    if local.is_some() {
                        TtsProvider::Windows
                    } else {
                        TtsProvider::Off
                    }
                }
                p => p,
            };
            let mut first_sent: Option<u64> = None;
            for cmd in rx.iter() {
                match cmd {
                    TtsCmd::Say(gen, text) => {
                        if tts_gen.load(Ordering::SeqCst) != gen {
                            continue;
                        }
                        match provider {
                            TtsProvider::Deepgram => {
                                let mut first = first_sent != Some(gen);
                                let r = glide_net::tts::speak(&dg, &text, &tts_gen, gen, &mut |pcm| {
                                    if tts_gen.load(Ordering::SeqCst) == gen {
                                        speaker.play(pcm);
                                        if first {
                                            first = false;
                                            let _ = tx.send(Ev::TtsFirstAudio(gen));
                                        }
                                    }
                                });
                                if r.is_err() {
                                    // Fall back to the local voice for this chunk.
                                    if let Some(l) = &local {
                                        l.speak(&text);
                                    }
                                }
                                first_sent = Some(gen);
                            }
                            TtsProvider::Windows => {
                                if let Some(l) = &local {
                                    l.speak(&text);
                                    if first_sent != Some(gen) {
                                        first_sent = Some(gen);
                                        let _ = tx.send(Ev::TtsFirstAudio(gen));
                                    }
                                }
                            }
                            TtsProvider::Off => {}
                        }
                    }
                    TtsCmd::End(gen) => match provider {
                        TtsProvider::Deepgram if tts_gen.load(Ordering::SeqCst) == gen => speaker.mark(gen),
                        TtsProvider::Windows => {
                            if let Some(l) = &local {
                                while l.speaking() && tts_gen.load(Ordering::SeqCst) == gen {
                                    std::thread::sleep(Duration::from_millis(40));
                                }
                            }
                            let _ = tx.send(Ev::SpeakerMark(gen));
                        }
                        _ => {
                            let _ = tx.send(Ev::SpeakerMark(gen));
                        }
                    },
                }
            }
        })
        .expect("spawn tts thread");
}

#[cfg(test)]
impl Orchestrator {
    /// Pretend the user started talking (no microphone or STT socket).
    pub fn test_begin_speech(&mut self) -> u64 {
        self.stt_seq += 1;
        self.wake_pending = self.wake_required() && !self.awake();
        self.mode = Mode::Hearing;
        self.timeline = Timeline { speech_start: Some(Instant::now()), ..Default::default() };
        self.mark(mark::SPEECH_START);
        self.spec = (SPECULATIVE_INPUT && self.cfg.incremental_intents && !self.wake_pending).then(|| Spec {
            seq: self.stt_seq,
            planner: Planner::new(self.inc_cfg()),
            stab: Stabilizer::default(),
            handles: Default::default(),
            running: Default::default(),
            t0: Instant::now(),
            actions: 0,
        });
        self.stt_seq
    }
    pub fn test_speech_start_warm(&mut self) {
        self.maybe_warm_cache();
    }
    /// Arm the no-transcript safety net to fire after `ms`.
    pub fn test_stt_watch(&mut self, ms: u64) {
        self.stt_watch = Some(Instant::now() + Duration::from_millis(ms));
    }
    pub fn test_mode_ready(&self) -> bool {
        matches!(self.mode, Mode::Ready | Mode::Idle)
    }
    /// What the local endpointer does when the user stops (Nova path).
    pub fn test_local_end(&mut self) {
        self.end_utterance();
    }
    /// The current interaction's critical-path marks.
    pub fn test_marks(&self) -> BTreeMap<String, f64> {
        self.timeline.marks.clone()
    }
    pub fn test_early_discarded(&self) -> u32 {
        self.timeline.early_discarded
    }
    /// Like `test_begin_speech`, for an utterance on Flux.
    pub fn test_begin_flux_speech(&mut self) -> u64 {
        let seq = self.test_begin_speech();
        self.turn_flux = true;
        self.timeline.stt_engine = "flux";
        seq
    }
    /// A Flux utterance on a connection that never answers.
    pub fn test_begin_dead_cloud_speech(&mut self) -> u64 {
        let seq = self.test_begin_flux_speech();
        self.stt_heard = false;
        self.turn_local = false;
        self.turn_audio = Some(vec![]);
        self.stt = Some(SttSession::silent().0);
        seq
    }
    pub fn test_hear(&mut self, pcm: &[i16]) {
        self.hear(pcm);
    }
    /// The user stopped, on the Flux path.
    pub fn test_soft_end(&mut self) {
        self.soft_end_utterance(&[0; 320]);
    }
    pub fn test_engine(&self) -> &'static str {
        self.timeline.stt_engine
    }
    pub fn test_end_speech(&mut self) {
        self.mode = Mode::Transcribing;
        self.timeline.speech_end = Some(Instant::now());
    }
    /// Process one queued event (tests drive the loop synchronously).
    pub fn pump_once(&mut self, timeout: Duration) -> bool {
        match self.rx.recv_timeout(timeout) {
            Ok(ev) => {
                self.handle(ev);
                true
            }
            Err(_) => {
                self.on_timer();
                false
            }
        }
    }
    pub fn is_working(&self) -> bool {
        self.mode == Mode::Working
    }
    /// The user starts talking mid-task (what on_audio does on speech start).
    pub fn test_interrupt_begin(&mut self) -> bool {
        if self.mode == Mode::Working && self.pending.is_none() && self.task_running {
            self.gen.pause(true);
            self.interrupting = true;
            self.turn_done_while_interrupted = false;
            self.test_begin_speech();
            self.test_end_speech();
            return true;
        }
        false
    }
    pub fn test_is_paused(&self) -> bool {
        self.gen.is_paused()
    }
    pub fn test_stt_seq(&self) -> u64 {
        self.stt_seq
    }
    pub fn history_len(&self) -> usize {
        self.history.len()
    }
}
