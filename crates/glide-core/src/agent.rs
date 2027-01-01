//! The computer-use agent loop.
//!
//! User speaks -> (screenshot already captured in parallel with STT) -> Claude
//! streams -> each tool call executes the moment its block completes (while
//! the model may still be writing the next one) -> UI settles (frame-diff, not
//! sleeps) -> a fresh screenshot is attached only if the screen actually
//! changed -> repeat until Claude answers in text.
//!
//! Every step checks the generation [`CancelToken`]; once the user barges in
//! or presses stop, no further input event is sent.

use crate::actions::{parse_tool, Action, Button, Custom, FinishCheck, ObserveRequest, Tool};
use crate::cancel::CancelToken;
use crate::claude::{self, Assembler, RequestOpts, SseParser, StreamEvent, Usage, HALT_TEXT};
use crate::context::{Context, Outcome};
use crate::delta::{DeltaConfig, DeltaEncoder, DeltaMode, Encoded};
use crate::geometry::{CoordMap, Rect};
use crate::keys::{KeyCode, VK_CONTROL, VK_DELETE, VK_RETURN, VK_SHIFT};
use crate::metrics::{mark, stage};
use crate::perception::{ChangeTracker, SettleConfig, SettledBy, Settler};
use crate::settle::{AdaptiveSettler, MotionMask, Outcome as SettleOutcome, SettleOpts, UiSignals};
use crate::safety;
use serde_json::{json, Value};

/// Packed RGB at model resolution (exactly what the JPEG shows), kept only
/// when the delta pipeline is enabled.
#[derive(Clone)]
pub struct RawImage {
    pub rgb: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

/// An encoded screenshot plus everything needed to interpret coordinates in it.
#[derive(Clone)]
pub struct Shot {
    pub b64: String,
    pub map: CoordMap,
    pub thumb: Vec<u8>,
    pub note: String,
    pub bytes: usize,
    pub capture_ms: f64,
    pub encode_ms: f64,
    pub taken_ms: u64,
    pub raw: Option<RawImage>,
}

/// What a tracked open/switch did, so Glide can undo its own speculative
/// action if the user corrects themselves. Window handles are opaque ints.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenHandle {
    pub target: String,
    pub keyword: String,
    pub prev_window: i64,
    pub new_window: i64,
    /// The new foreground window already existed before the open (the app
    /// was running): undo must only restore focus, never close it.
    pub new_window_existed: bool,
    pub pid: u32,
    pub is_url: bool,
    pub switch: bool,
}

/// The operating system, as the agent sees it.
pub trait Desktop {
    /// Capture the active monitor, scale to fit the configured size, encode.
    fn capture(&mut self) -> Result<Shot, String>;
    /// Capture a desktop-space region at full resolution, scaled to fit the
    /// screenshot size; returns base64 JPEG.
    fn capture_region(&mut self, r: Rect) -> Result<String, String>;
    /// 160x90 luma thumbnail of the monitor the last screenshot covered.
    fn thumbnail(&mut self) -> Result<Vec<u8>, String>;
    /// Execute one input action. `map` converts model coordinates.
    fn perform(&mut self, a: &Action, map: &CoordMap, cancel: &CancelToken) -> Result<(), String>;
    fn cursor_pos(&mut self) -> (i32, i32);
    /// Accessible name of the UI element at a desktop point (UI Automation).
    fn element_name_at(&mut self, _x: i32, _y: i32) -> Option<String> {
        None
    }
    fn foreground_title(&mut self) -> Option<String> {
        None
    }
    /// Visible top-level windows, front to back (the first is in front).
    fn windows(&mut self) -> Vec<WindowInfo> {
        vec![]
    }
    /// Whether the window in front can take input now (hung, busy, crashed).
    fn app_health(&mut self) -> crate::responsive::AppHealth {
        crate::responsive::AppHealth::ok()
    }
    /// The default audio output: (level 0..1, muted), read back after a
    /// volume command (None: unknown here).
    fn volume(&mut self) -> Option<(f32, bool)> {
        None
    }
    /// Named controls in the window in front, with window-scoped ids.
    fn controls(&mut self) -> Vec<crate::resolve::Item> {
        vec![]
    }
    /// Click at a point in physical desktop pixels (a local action).
    fn click_desktop(&mut self, _x: i32, _y: i32, _cancel: &CancelToken) -> Result<(), String> {
        Err("Clicking by position is not supported here.".into())
    }
    /// How `thumbnail()` maps to the desktop (to check a change at a point).
    fn thumb_map(&mut self) -> Option<CoordMap> {
        None
    }
    /// Bind the focused element for this typing action, verifying it is a
    /// focusable, non-password field before the first character.
    fn bind_focus(&mut self) -> FocusBind {
        FocusBind::Unsupported
    }
    /// Is focus still on the element bound by `bind_focus(token)`?
    fn focus_matches(&mut self, _token: u64) -> FocusCheck {
        FocusCheck::Same
    }
    /// The focused control's window inside the window in front (changes
    /// when focus moves to another field that has its own window).
    fn focus_id(&mut self) -> Option<u64> {
        None
    }
    /// The window in front, as a `WindowInfo::id` (None: unknown here).
    fn foreground_id(&mut self) -> Option<u64> {
        None
    }
    /// Bring one window (by `WindowInfo::id`) to the front.
    fn focus_window(&mut self, _id: u64) -> Result<(), String> {
        Err("Switching windows by identity is not supported here.".into())
    }
    /// Grayscale capture of a desktop region, downscaled by `factor`
    /// (local object tracking during observation).
    fn capture_gray(&mut self, _r: Rect, _factor: u32) -> Result<(Vec<u8>, u32, u32), String> {
        Err("not supported".into())
    }
    /// Desktop rectangle of the monitor being observed/captured.
    fn monitor_rect(&mut self) -> Rect {
        Rect::new(0, 0, 1280, 720)
    }
    fn open(&mut self, target: &str) -> Result<String, String>;
    fn switch_window(&mut self, title: &str) -> Result<String, String>;
    /// Open and remember enough to undo it (speculative execution).
    fn open_tracked(&mut self, target: &str, keyword: &str) -> Result<OpenHandle, String> {
        self.open(target).map(|_| OpenHandle { target: target.into(), keyword: keyword.into(), ..Default::default() })
    }
    fn switch_tracked(&mut self, title: &str) -> Result<OpenHandle, String> {
        self.switch_window(title).map(|_| OpenHandle { target: title.into(), switch: true, ..Default::default() })
    }
    /// Undo a tracked open/switch made by Glide itself. Returns what was done.
    fn undo_open(&mut self, _h: &OpenHandle) -> Result<String, String> {
        Err("undo is not available on this platform".into())
    }
    fn list_windows(&mut self) -> Result<String, String>;
    /// Start looking up the accessible name at a point and return a way to
    /// collect it, so the lookup can overlap other work (the pointer glide).
    /// The default looks it up at once.
    fn begin_name_lookup(&mut self, x: i32, y: i32) -> Box<dyn FnOnce() -> Option<String> + Send> {
        let n = self.element_name_at(x, y);
        Box::new(move || n)
    }
    /// Move the visible pointer to a desktop point (no click). The default
    /// does nothing; `perform` moves it anyway.
    fn glide_to(&mut self, _x: i32, _y: i32, _cancel: &CancelToken) -> Result<(), String> {
        Ok(())
    }
    /// `cursor_pos` reflects the real pointer, so the user moving the mouse
    /// can be noticed. False for platforms and fakes that cannot tell.
    fn tracks_pointer(&self) -> bool {
        false
    }
    /// OS readiness hints (busy cursor, foreground window, focus), if the
    /// platform has them.
    fn ui_signals(&mut self) -> Option<UiSignals> {
        None
    }
    fn now_ms(&self) -> u64;
    fn sleep_ms(&self, ms: u64);
}

#[derive(Debug)]
pub enum LlmError {
    Http { status: u16, body: String },
    Network(String),
    Cancelled,
}

/// Streaming transport for the Messages API.
pub trait Llm {
    /// POST `body`, feed raw response bytes to `on_chunk` until the stream
    /// ends or `on_chunk` returns false.
    fn stream(&self, body: &Value, cancel: &CancelToken, on_chunk: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), LlmError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Thinking,
    Acting,
    Confirming,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirmation {
    Approved,
    Declined,
    Cancelled,
}

/// Where the agent reports progress (HUD, TTS, metrics).
pub trait Sink {
    fn phase(&self, p: Phase);
    /// Streaming reply text (spoken + caption).
    fn text(&self, delta: &str);
    /// About to perform an action; `at` is the desktop point, if any.
    fn action(&self, label: &str, at: Option<(i32, i32)>);
    /// Ask the user; blocks until answered or cancelled.
    fn confirm(&self, question: &str, cancel: &CancelToken) -> Confirmation;
    fn metric(&self, stage: &str, ms: f64);
    /// A point on the interaction's critical path (see `metrics::mark`),
    /// stamped now. Names only; never content.
    fn mark(&self, _name: &'static str) {}
    /// The user moved the mouse during the task: they are taking over.
    fn user_took_over(&self) {}
    /// The app in front is not responding: show this note while Glide waits
    /// (None: waiting is over).
    fn app_waiting(&self, _note: Option<&str>) {}
    /// A hint the user gave was checked and should be kept.
    fn remember(&self, _note: &crate::memory::Note) {}
    /// Apply a canvas tool call (input in screenshot coordinates of `map`).
    fn canvas_draw(&self, _input: &Value, _map: &CoordMap) -> Result<String, String> {
        Err("The screen canvas is not available.".into())
    }
    fn canvas_remove(&self, _id: Option<&str>, _all: bool) -> Result<String, String> {
        Err("The screen canvas is not available.".into())
    }
    /// What is currently drawn, for Claude (screenshot coordinates of `map`).
    fn canvas_summary(&self, _map: &CoordMap) -> String {
        String::new()
    }
    /// Start/stop observation mode (after the user authorised it).
    fn observe(&self, _req: &ObserveRequest) -> Result<String, String> {
        Err("Observation mode is not available.".into())
    }
    /// What the task has done and noted so far, after every step, so an
    /// interruption loses none of it.
    fn progress(&self, _task: &crate::context::TaskState) {}
    /// Is observation mode already running (and therefore authorised)?
    fn observing(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug)]
pub struct AgentConfig {
    pub opts: RequestOpts,
    pub system: String,
    pub max_steps: u32,
    pub confirm_risky: bool,
    /// Experimental screenshot deltas (off by default).
    pub delta: DeltaConfig,
    /// The task is an observation update, not something the user said.
    pub observation: bool,
    /// Today's date and the local time, in words ("" = unknown).
    pub now: String,
    /// Extra context for this request (e.g. what speculative execution did).
    pub note: String,
    /// Glide just changed the screen locally (an instant command): let it
    /// settle before the first screenshot so Claude sees the loaded page.
    pub settle_first: bool,
    /// Adaptive settling switches (motion mask, OS signals, fast sampling).
    pub settle: SettleOpts,
    /// Settle once after a run of keyboard actions instead of after each.
    pub chain_settle: bool,
    /// Look up a click target's name while the pointer glides to it.
    pub overlap_lookup: bool,
    /// Don't act on a screenshot that went stale near the target.
    pub stale_guard: bool,
    /// Stop when the user moves the mouse mid-task.
    pub stop_on_user_mouse: bool,
    /// What Glide learned from the user (None: learning is off).
    pub memory: Option<crate::memory::Memory>,
    /// Accept a locally checked `finish` (no acknowledgement request).
    pub verified_finish: bool,
    /// Check the app in front can take input before each action; wait out
    /// freezes without sending anything.
    pub app_health_guard: bool,
    /// Glide brought this window forward for the task: input goes to it
    /// only, and nothing is closed if another window is in front.
    pub bound_window: Option<u64>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        AgentConfig {
            opts: RequestOpts::default(),
            system: crate::prompts::SYSTEM.to_string(),
            max_steps: 120,
            confirm_risky: true,
            delta: DeltaConfig::default(),
            observation: false,
            now: String::new(),
            note: String::new(),
            settle_first: false,
            settle: SettleOpts::ALL,
            chain_settle: true,
            overlap_lookup: true,
            stale_guard: true,
            stop_on_user_mouse: true,
            memory: None,
            verified_finish: true,
            app_health_guard: true,
            bound_window: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TaskReport {
    pub outcome: Outcome,
    pub usage: Usage,
    pub requests: u32,
    pub screenshots: u32,
    pub actions: u32,
    pub reply: String,
    pub error: Option<String>,
    /// Total bytes of request bodies sent (what crosses the user's uplink).
    pub upload_bytes: u64,
    /// Partial (delta) screenshots sent instead of full ones.
    pub partial_screens: u32,
    /// Ended by a locally checked `finish`, without an acknowledgement request.
    pub finished_early: bool,
    /// The words were not meant for Glide: nothing to show or remember.
    pub quiet: bool,
}

struct Exec<'a> {
    desktop: &'a mut dyn Desktop,
    sink: &'a dyn Sink,
    map: CoordMap,
    tracker: ChangeTracker,
    approved_once: bool,
    confirm_risky: bool,
    screenshots: u32,
    actions: u32,
    delta: DeltaEncoder,
    /// Images added to the context since the last keyframe (deltas + zooms).
    since_key: u32,
    partial: u32,
    settle_opts: SettleOpts,
    chain_settle: bool,
    /// A settle still running after a keyboard action (see `resolve_settle`).
    pending: Option<PendingSettle>,
    /// What was still moving at the end of the last settle, and when.
    motion_hint: Option<(u64, MotionMask)>,
    /// The last frame of the last settle (to tell motion from the effects
    /// of earlier actions).
    last_settled: Option<Vec<u8>>,
    overlap_lookup: bool,
    stale_guard: bool,
    stop_on_user_mouse: bool,
    /// Glide has acted since Claude last saw the screen (in this response).
    acted_since_screen: bool,
    /// Times the stale-screen guard fired in this task (it backs off after
    /// two, so an animated target cannot loop).
    stale_fired: u32,
    /// Ask the stream loop to halt the rest of the batch.
    halt_batch: bool,
    /// Where Glide last left the pointer.
    last_pointer: Option<(i32, i32)>,
    /// What Glide has learned (checked and updated as the user teaches it).
    learning: Option<crate::memory::Memory>,
    /// Screens Claude has been shown in this task (a new view = new evidence).
    view: u32,
    /// Once-only controls already used in this task: (what, where, view).
    ledger: Vec<(String, (i32, i32), u32)>,
    /// The user approved a consequential step in this task.
    confirmed: bool,
    /// Input actions in the current response.
    acted_in_response: u32,
    /// A `finish` that checked out: what to tell the user.
    finished: Option<String>,
    /// The model chose to say nothing.
    quiet: bool,
    verified_finish: bool,
    app_health_guard: bool,
    /// Stop the task now and tell the user this (no further model call).
    abort: Option<String>,
    bound_window: Option<u64>,
    /// The checklist for this request (step, done) and the responses since a
    /// step was last completed.
    plan: Vec<(String, bool)>,
    since_progress: u32,
    progress_in_response: bool,
    /// Model-space point of the last targeted input in this response (what
    /// a `changed` finish must show evidence at).
    last_target: Option<(f64, f64)>,
}

/// Turns without a completed plan step before Glide stops and says where.
const STALL_TURNS: u32 = 12;

/// Tasks allowed this many steps or more are told when they run low, and use
/// the last one to answer with what they have.
const LONG_TASK: u32 = 20;

/// This account's API key may not use web search (until Glide restarts).
static WEB_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Controls whose effect must not happen twice by accident: a second click
/// closes another tab, sends another message, buys again.
const ONCE_ONLY: &[&str] = &[
    "close", "delete", "remove", "discard", "send", "submit", "post", "publish", "buy", "pay", "checkout", "order", "sign out", "log out", "logout", "uninstall",
    "unsubscribe", "trash", "reply", "forward", "archive", "end call", "leave",
];

/// Whether an element's name marks it as a once-only control.
pub fn once_only(name: &str) -> bool {
    let n = name.to_lowercase();
    let words: Vec<&str> = n.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let joined = format!(" {} ", words.join(" "));
    ONCE_ONLY.iter().any(|w| joined.contains(&format!(" {w} ")))
}

/// What a close did to the tab strip: exactly one tab gone and the rest
/// intact, or a warning. Names are compared as a multiset.
pub fn tab_close_report(before: &[String], after: &[String]) -> String {
    let mut rest: Vec<&String> = after.iter().collect();
    let mut gone = vec![];
    for b in before {
        match rest.iter().position(|a| *a == b) {
            Some(i) => {
                rest.remove(i);
            }
            None => gone.push(b.as_str()),
        }
    }
    match (gone.len(), rest.len()) {
        // Several tabs shared that name: one went, but which one cannot be
        // told from names. Not a verified close.
        (1, 0) if before.iter().filter(|b| b.as_str() == gone[0]).count() > 1 => format!(
            "One of the tabs named \u{201C}{}\u{201D} closed and the tab count is down by one, but there were several with that name, so which one cannot be confirmed. Look at the screen; do not close anything else.",
            crate::actions::truncate(gone[0], 40)
        ),
        (1, 0) => format!("OK. Verified: exactly one tab closed (\u{201C}{}\u{201D}); the other {} tabs are unchanged.", crate::actions::truncate(gone[0], 40), after.len()),
        (0, 0) => "No tab closed: the tab strip is unchanged. Look at the screen before trying again.".into(),
        (n, _) if n > 1 => format!(
            "Warning: {n} tabs disappeared ({}), not one. Tell them plainly; do not try to fix it by closing or reopening anything unless they ask.",
            gone.iter().map(|g| format!("\u{201C}{}\u{201D}", crate::actions::truncate(g, 30))).collect::<Vec<_>>().join(", ")
        ),
        _ => "The tab strip changed in an unexpected way (tabs were added or renamed). Look at the screen before doing anything else.".into(),
    }
}

/// Keyboard shortcuts that close or delete something.
fn once_only_keys(raw: &str) -> bool {
    let r = raw.to_lowercase().replace(' ', "");
    ["ctrl+w", "ctrl+f4", "alt+f4", "ctrl+shift+w", "control+w", "control+f4"].contains(&r.as_str())
}

/// The point an action presses on (clicks, scroll position, drag start).
fn press_point(a: &Action) -> Option<(f64, f64)> {
    match a {
        Action::Click { at, .. } | Action::Scroll { at, .. } => *at,
        Action::Drag { from, .. } => Some(*from),
        _ => None,
    }
}

/// Did the area around model point `p` change between two thumbnails of the
/// screenshot's monitor? `map` gives the screenshot size the point is in.
pub fn region_changed(before: &[u8], now: &[u8], map: &CoordMap, p: (f64, f64)) -> bool {
    use crate::perception::{THUMB_H, THUMB_W};
    let (w, h) = (THUMB_W as i64, THUMB_H as i64);
    if before.len() != now.len() || before.len() != (w * h) as usize || map.image_w == 0 || map.image_h == 0 {
        return false;
    }
    let tx = (p.0 / map.image_w as f64 * w as f64).round() as i64;
    let ty = (p.1 / map.image_h as f64 * h as f64).round() as i64;
    let r = 6; // ~ +/-40 px at 1024 wide
    let (mut n, mut changed) = (0u32, 0u32);
    for y in (ty - r).max(0)..=(ty + r).min(h - 1) {
        for x in (tx - r).max(0)..=(tx + r).min(w - 1) {
            let i = (y * w + x) as usize;
            n += 1;
            if before[i].abs_diff(now[i]) > 24 {
                changed += 1;
            }
        }
    }
    n > 0 && changed * 100 >= n * 10
}

struct PendingSettle {
    settler: AdaptiveSettler,
    next_ms: u64,
}

/// Keyboard input that goes to whatever has focus, in order: another
/// keyboard action right after it needs no wait in between.
fn is_keyboard(a: &Action) -> bool {
    matches!(a, Action::Type { .. } | Action::Key { .. })
}

/// Keyboard actions after which the next keystrokes still land in the same
/// place: typing, editing keys and in-place shortcuts. Not Enter (submits,
/// navigates), Alt/Win combinations (switch windows, open menus), or other
/// Ctrl shortcuts (new tabs and windows open asynchronously).
fn chain_safe(a: &Action) -> bool {
    match a {
        Action::Type { .. } => true,
        Action::Key { combo, .. } => {
            let key = match combo.key {
                Some(KeyCode::Vk(v)) => v,
                Some(KeyCode::Unicode(_)) => return combo.mods.iter().all(|m| *m == VK_SHIFT),
                None => return false,
            };
            if key == VK_RETURN || combo.mods.iter().any(|m| !matches!(*m, VK_SHIFT | VK_CONTROL)) {
                return false;
            }
            if combo.mods.contains(&VK_CONTROL) {
                // Select all, copy, cut, paste, undo, word-wise edits.
                matches!(key, 0x41 | 0x43 | 0x58 | 0x56 | 0x5A | 0x08 | VK_DELETE | 0x25..=0x28)
            } else {
                // Backspace, Tab, Space, arrows, Home/End, Delete, letters...
                key != 0x1B && !(0x70..=0x87).contains(&key) // not Escape or F-keys
            }
        }
        _ => false,
    }
}

/// Result of one tool call: content for the tool_result, whether the screen
/// was (probably) changed, whether the content already shows the screen.
struct Done {
    content: Value,
    mutated: bool,
    visual: bool,
}

impl<'a> Exec<'a> {
    /// Start waiting for the screen to settle after an action performed at
    /// `t_ms`. `baseline` and `pre` are thumbnails from before the action;
    /// what moved between them (and what was still moving at the end of the
    /// last settle) is the motion mask.
    fn begin_settle(&mut self, cfg: SettleConfig, baseline: Option<Vec<u8>>, pre: Option<Vec<u8>>, sig0: Option<UiSignals>, t_ms: u64) {
        let mut mask = None;
        if self.settle_opts.motion_mask {
            let mut m = match (&baseline, &pre) {
                (Some(a), Some(b)) => MotionMask::from_frames(&[a, b]),
                _ => MotionMask::empty(),
            };
            if let Some((at, h)) = &self.motion_hint {
                if t_ms.saturating_sub(*at) < 3000 {
                    m.union(h);
                }
            }
            mask = Some(m);
        }
        let s = AdaptiveSettler::new(cfg, self.settle_opts, t_ms, pre.or(baseline), mask, sig0);
        let next_ms = t_ms + s.interval_ms(t_ms);
        self.pending = Some(PendingSettle { settler: s, next_ms });
    }

    /// The second pre-action thumbnail for the motion mask. Video frames
    /// change every 33-42 ms, so when the screen has changed since it last
    /// settled (or, before any settle, since Claude's screenshot) - a sign
    /// something moves - and no recent motion is known, the look is taken at
    /// least 40 ms after the baseline. Otherwise it is taken at once (no
    /// added delay on still screens).
    fn motion_probe(&mut self, baseline: Option<&[u8]>, baseline_ms: u64) -> Option<Vec<u8>> {
        let now = self.desktop.now_ms();
        let hint_fresh = self.motion_hint.as_ref().map(|(at, _)| now.saturating_sub(*at) < 3000).unwrap_or(false);
        let moving = match (baseline, &self.last_settled) {
            (Some(b), Some(l)) if l.len() == b.len() => !MotionMask::from_frames(&[l, b]).is_empty(),
            (Some(b), _) => self.tracker.changed_since_sent(b),
            _ => false,
        };
        if moving && !hint_fresh {
            let due = baseline_ms + 40;
            if due > now {
                self.desktop.sleep_ms(due - now);
            }
        }
        self.desktop.thumbnail().ok()
    }

    fn signals(&mut self) -> Option<UiSignals> {
        if self.settle_opts.os_signals {
            self.desktop.ui_signals()
        } else {
            None
        }
    }

    /// One sample of the pending settle. Some(outcome) once settled.
    fn sample_settle(&mut self) -> Result<Option<SettleOutcome>, ()> {
        let t = match self.desktop.thumbnail() {
            Ok(t) => t,
            Err(_) => return Err(()),
        };
        let sig = self.signals();
        let now = self.desktop.now_ms();
        let Some(p) = self.pending.as_mut() else { return Ok(None) };
        let o = p.settler.feed(now, &t, sig);
        p.next_ms = now + p.settler.interval_ms(now);
        Ok(o)
    }

    fn settled(&mut self, o: SettleOutcome, blocked_ms: u64) {
        let p = self.pending.take();
        self.sink.mark(mark::SETTLED);
        self.sink.metric(stage::SETTLE, o.elapsed_ms as f64);
        self.sink.metric(stage::SETTLE_BLOCKING, blocked_ms as f64);
        // Why it ended: a page that never goes quiet hits the cap.
        self.sink.metric(
            match o.by {
                SettledBy::Quiet => stage::SETTLE_QUIET,
                SettledBy::NoChange => stage::SETTLE_NO_CHANGE,
                SettledBy::Timeout => stage::SETTLE_TIMEOUT,
                SettledBy::Ambient => stage::SETTLE_AMBIENT,
            },
            o.elapsed_ms as f64,
        );
        if o.uncertain {
            self.sink.metric(stage::SETTLE_UNCERTAIN, o.elapsed_ms as f64);
        }
        let now = self.desktop.now_ms();
        self.last_settled = p.as_ref().and_then(|p| p.settler.last_thumb()).map(|t| t.to_vec());
        self.motion_hint = p.and_then(|p| p.settler.tail_mask()).map(|m| (now, m));
    }

    /// Non-blocking: sample the pending settle if a sample is due (called
    /// while the model's reply streams in).
    fn poll_settle(&mut self) {
        let due = self.pending.as_ref().map(|p| self.desktop.now_ms() >= p.next_ms).unwrap_or(false);
        if due {
            match self.sample_settle() {
                Ok(Some(o)) => self.settled(o, 0),
                Ok(None) => {}
                Err(()) => self.pending = None,
            }
        }
    }

    /// Wait until the pending settle (if any) completes.
    fn resolve_settle(&mut self, cancel: &CancelToken) {
        let t0 = self.desktop.now_ms();
        while let Some(p) = &self.pending {
            if cancel.is_cancelled() {
                self.pending = None;
                return;
            }
            let now = self.desktop.now_ms();
            if p.next_ms > now {
                self.desktop.sleep_ms(p.next_ms - now);
            }
            match self.sample_settle() {
                Ok(Some(o)) => {
                    let blocked = self.desktop.now_ms().saturating_sub(t0);
                    self.settled(o, blocked);
                }
                Ok(None) => {}
                Err(()) => {
                    let g = self.pending.as_ref().map(|p| p.settler.grace_ms()).unwrap_or(300);
                    self.desktop.sleep_ms(g);
                    self.pending = None;
                }
            }
        }
    }

    fn delta_on(&self) -> bool {
        self.delta.cfg.mode != DeltaMode::Off
    }

    /// A full screenshot. In delta mode it becomes the new keyframe and is
    /// labelled so later partial screenshots can refer to it.
    fn screenshot(&mut self) -> Result<Value, String> {
        let shot = self.desktop.capture()?;
        self.sink.metric(stage::CAPTURE, shot.capture_ms);
        self.sink.metric(stage::ENCODE, shot.encode_ms);
        self.map = shot.map;
        self.tracker.mark_sent(&shot.thumb);
        self.view += 1;
        self.acted_since_screen = false;
        self.screenshots += 1;
        if self.delta_on() {
            if let Some(raw) = shot.raw {
                let e = self.delta.encode(raw.rgb, raw.w, raw.h, shot.map, true);
                self.since_key = 0;
                return Ok(json!([claude::text_block(&DeltaEncoder::note(&e, raw.w, raw.h)), claude::image_block_jpeg(shot.b64)]));
            }
        }
        Ok(json!([claude::image_block_jpeg(shot.b64)]))
    }

    /// Post-action screen state: a partial screenshot when the delta pipeline
    /// is on and the change is small, otherwise a full one.
    fn after_action_screen(&mut self) -> Result<Vec<Value>, String> {
        if !self.delta_on() {
            return self.screenshot().map(|v| v.as_array().cloned().unwrap_or_default());
        }
        let shot = self.desktop.capture()?;
        self.sink.metric(stage::CAPTURE, shot.capture_ms);
        let Some(raw) = shot.raw.clone() else {
            self.map = shot.map;
            self.tracker.mark_sent(&shot.thumb);
        self.view += 1;
            self.screenshots += 1;
            return Ok(vec![claude::image_block_jpeg(shot.b64)]);
        };
        let t0 = self.desktop.now_ms();
        let force = self.since_key >= self.delta.cfg.max_deltas;
        let e = self.delta.encode(raw.rgb, raw.w, raw.h, shot.map, force);
        let note = claude::text_block(&DeltaEncoder::note(&e, raw.w, raw.h));
        self.map = shot.map;
        self.tracker.mark_sent(&shot.thumb);
        self.view += 1;
        Ok(match e {
            Encoded::Full { .. } => {
                self.sink.metric(stage::ENCODE, shot.encode_ms);
                self.since_key = 0;
                self.screenshots += 1;
                vec![note, claude::image_block_jpeg(shot.b64)]
            }
            Encoded::Delta { jpeg, .. } => {
                use base64::Engine;
                self.sink.metric(stage::ENCODE, (self.desktop.now_ms() - t0) as f64);
                self.since_key += 1;
                self.partial += 1;
                self.screenshots += 1;
                vec![note, claude::image_block_jpeg(base64::engine::general_purpose::STANDARD.encode(&jpeg))]
            }
            Encoded::Unchanged { .. } => vec![note],
        })
    }

    /// Local safety backstop. Ok(()) means go ahead.
    /// The stale-screen guard. Only for the first pointer action Claude
    /// takes after seeing a screenshot (later ones in the batch were planned
    /// on the expected result), and at most twice per task so an animated
    /// target cannot loop.
    fn stale_check(&mut self, a: &Action) -> Result<Option<Done>, String> {
        if !self.stale_guard || self.acted_since_screen || self.stale_fired >= 2 {
            return Ok(None);
        }
        let Some(p) = press_point(a) else { return Ok(None) };
        let Some(before) = self.tracker.last_sent().map(|t| t.to_vec()) else { return Ok(None) };
        let Ok(now) = self.desktop.thumbnail() else { return Ok(None) };
        if !region_changed(&before, &now, &self.map, p) {
            return Ok(None);
        }
        self.stale_fired += 1;
        self.sink.mark(mark::STALE_GUARD);
        let mut content = vec![claude::text_block("Not done: the screen changed around this spot after the screenshot you used (it may still have been loading). Nothing was clicked, and the rest of this turn was skipped. This is the screen now; decide again.")];
        if let Some(arr) = self.screenshot()?.as_array() {
            content.extend(arr.iter().cloned());
        }
        self.halt_batch = true;
        Ok(Some(Done { content: json!(content), mutated: false, visual: true }))
    }

    /// `known`: the click target's name when it was already looked up (one
    /// UI Automation lookup per click, shared with the action label).
    fn gate(&mut self, a: &Action, known: Option<Option<String>>, cancel: &CancelToken) -> Result<(), String> {
        if !self.confirm_risky {
            return Ok(());
        }
        let reason = match a {
            Action::Click { button: Button::Left, at, .. } => match known {
                Some(name) => safety::assess_click(name.as_deref()),
                None => {
                    let p = match at {
                        Some((x, y)) => self.map.to_desktop(*x, *y).ok(),
                        None => Some(self.desktop.cursor_pos()),
                    };
                    p.and_then(|(x, y)| safety::assess_click(self.desktop.element_name_at(x, y).as_deref()))
                }
            },
            Action::Key { combo, .. } if combo.key == Some(KeyCode::Vk(VK_RETURN)) => {
                safety::assess_enter(self.desktop.foreground_title().as_deref(), combo.mods.contains(&VK_CONTROL))
            }
            Action::Key { combo, .. } if combo.key == Some(KeyCode::Vk(VK_DELETE)) => {
                safety::assess_delete_key(self.desktop.foreground_title().as_deref(), combo.mods.contains(&VK_SHIFT))
            }
            Action::Type { text } => safety::assess_typed(text).or_else(|| {
                // Typed new lines only send in chat apps.
                if text.contains('\n') {
                    safety::assess_enter(self.desktop.foreground_title().as_deref(), false)
                } else {
                    None
                }
            }),
            _ => None,
        };
        let Some(q) = reason else { return Ok(()) };
        if self.approved_once {
            self.approved_once = false;
            return Ok(());
        }
        // The user may use the mouse to answer: that is not taking over.
        self.last_pointer = None;
        self.sink.phase(Phase::Confirming);
        match self.sink.confirm(&q, cancel) {
            Confirmation::Approved => {
                self.confirmed = true;
                Ok(())
            }
            Confirmation::Declined => Err("They said no to this when asked. Do not retry it; ask what they want instead.".into()),
            Confirmation::Cancelled => Err("Cancelled.".into()),
        }
    }

    /// At-most-once input for controls that close, send, delete or buy: a
    /// once-only control is clicked at most once per spot per request, and
    /// never double-clicked; a closing shortcut is pressed at most once per
    /// look at the screen (`view`). New tool call ids do not reopen a step.
    fn ledger_check(&self, a: &Action, element: Option<&str>, target: Option<(i32, i32)>) -> Result<(), String> {
        match a {
            Action::Click { count, .. } => {
                let Some(name) = element.filter(|n| once_only(n)) else { return Ok(()) };
                if *count >= 2 {
                    return Err(format!("Not done: a double-click on \u{201C}{name}\u{201D} could do it twice (for example close two tabs). Use a single click."));
                }
                let key = name.trim().to_lowercase();
                let p = target.unwrap_or_default();
                // Once per request: after a close, the next tab slides under
                // the same spot, and a second click there closes it too.
                if self.ledger.iter().any(|(k, q, _)| *k == key && (q.0 - p.0).abs() <= 16 && (q.1 - p.1).abs() <= 16) {
                    return Err(format!("Not done: \u{201C}{name}\u{201D} here was already clicked once in this request, and clicking the same spot again would act on whatever moved under it (another tab closed, another message sent). If more really needs doing, say so and let them ask again."));
                }
                Ok(())
            }
            Action::Key { raw, repeat, .. } if once_only_keys(raw) => {
                if *repeat > 1 {
                    return Err(format!("Not done: pressing {} {repeat} times would close several things at once. Press it once and look.", crate::keys::pretty(raw)));
                }
                let key = format!("key:{}", raw.to_lowercase().replace(' ', ""));
                if self.ledger.iter().any(|(k, _, v)| *k == key && *v == self.view) {
                    return Err(format!("Not done: {} was already pressed once since you last saw the screen; pressing it again could close something else. Look first.", crate::keys::pretty(raw)));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Wait while the app in front can't take input. Nothing is sent while
    /// waiting. Ok(None): go ahead. Ok(Some): it was frozen and recovered;
    /// the result carries the current screen so Claude re-checks before
    /// going on. Err: stopped (cancelled, or the app stayed stuck).
    fn health_gate(&mut self, cancel: &CancelToken) -> Result<Option<Done>, String> {
        use crate::responsive::{give_up_message, AppState, Step, WaitLimits, Waiter};
        if !self.app_health_guard {
            return Ok(None);
        }
        let mut h = self.desktop.app_health();
        if h.state == AppState::Responsive {
            return Ok(None);
        }
        let mut w = Waiter::new(self.desktop.now_ms(), WaitLimits::default());
        let mut prev = self.desktop.thumbnail().ok();
        let mut changed = false;
        let mut told = false;
        loop {
            if cancel.is_cancelled() {
                if told {
                    self.sink.app_waiting(None);
                }
                return Err("Cancelled.".into());
            }
            let now = self.desktop.now_ms();
            let name = if h.app.trim().is_empty() { "the app".to_string() } else { h.app.trim().to_string() };
            match w.feed(now, &h, changed) {
                Step::Wait => {}
                Step::Proceed => {
                    if told {
                        self.sink.app_waiting(None);
                    }
                    return Ok(None);
                }
                Step::Recovered { waited_ms } => {
                    if told {
                        self.sink.app_waiting(None);
                    }
                    self.sink.mark(mark::APP_RECOVERED);
                    // Let it finish repainting, then look again.
                    self.desktop.sleep_ms(300);
                    self.halt_batch = true;
                    let mut content = vec![claude::text_block(&format!(
                        "Not done: {name} stopped responding for {:.1} s and has recovered. Nothing was clicked or typed while it was frozen, and the rest of this turn was skipped. This is the screen now: check which of your earlier steps took effect and continue from the last one you can see finished.",
                        waited_ms as f64 / 1000.0
                    ))];
                    if let Some(arr) = self.screenshot()?.as_array() {
                        content.extend(arr.iter().cloned());
                    }
                    return Ok(Some(Done { content: json!(content), mutated: false, visual: true }));
                }
                Step::GiveUp { state, waited_ms } => {
                    if told {
                        self.sink.app_waiting(None);
                    }
                    self.sink.mark(mark::APP_GAVE_UP);
                    self.abort = Some(give_up_message(&h.app, state));
                    self.halt_batch = true;
                    return Err(format!(
                        "Stopped: {name} {} (waited {:.0} s). Nothing was clicked or typed while it was stuck. Do not close, kill or restart it unless they ask.",
                        if state == AppState::Crashed { "crashed" } else { "is not responding" },
                        waited_ms as f64 / 1000.0
                    ));
                }
            }
            if w.should_notify(now) {
                told = true;
                self.sink.app_waiting(Some(&format!("Waiting for {name} to respond")));
            }
            self.desktop.sleep_ms(w.poll_ms());
            h = self.desktop.app_health();
            let t = self.desktop.thumbnail().ok();
            changed = match (&prev, &t) {
                (Some(a), Some(b)) if a.len() == b.len() => crate::perception::is_meaningful(&crate::perception::diff(a, b, crate::perception::THUMB_W)),
                _ => false,
            };
            prev = t;
        }
    }

    /// The window Glide switched to for this task must still be in front.
    fn bound_check(&mut self, a: &Action) -> Result<(), String> {
        let Some(bound) = self.bound_window else { return Ok(()) };
        match self.desktop.foreground_id() {
            // Unknown counts as wrong: a bound action needs proof.
            fg if fg != Some(bound) => {
                let closing = matches!(a, Action::Key { raw, .. } if once_only_keys(raw)) || matches!(a, Action::Click { .. });
                self.halt_batch = true;
                Err(format!(
                    "Not done: the window Glide switched to for this request is no longer in front{}. Nothing was sent. Tell them, or look at the screen before doing anything else.",
                    if closing { ", so nothing was closed or clicked" } else { "" }
                ))
            }
            _ => Ok(()),
        }
    }

    /// Checks just before an input is sent. Ok(Some): not sent, here is the
    /// current screen instead.
    fn pre_dispatch(&mut self, a: &Action, fg_before: Option<u64>, ready: Option<&[u8]>, cancel: &CancelToken) -> Result<Option<Done>, String> {
        if cancel.is_cancelled() {
            return Err("Cancelled.".into());
        }
        // 1. Still able to take input (it may have frozen during a confirm).
        if self.app_health_guard && self.desktop.app_health().state != crate::responsive::AppState::Responsive {
            if let Some(d) = self.health_gate(cancel)? {
                return Ok(Some(d));
            }
        }
        // 2. Same window in front as when this action was checked.
        if let (Some(before), Some(now)) = (fg_before, self.desktop.foreground_id()) {
            if before != now {
                self.halt_batch = true;
                let mut content = vec![claude::text_block("Not done: a different window came to the front just before this input, so nothing was sent and the rest of this turn was skipped. This is the screen now; decide again.")];
                if let Some(arr) = self.screenshot()?.as_array() {
                    content.extend(arr.iter().cloned());
                }
                return Ok(Some(Done { content: json!(content), mutated: false, visual: true }));
            }
        }
        // 3. The target area is as it was when the pointer arrived (both
        //    after the glide, so hover effects don't count).
        if let (Some(p), Some(ready)) = (press_point(a), ready) {
            if let Ok(now) = self.desktop.thumbnail() {
                if region_changed(ready, &now, &self.map, p) {
                    self.halt_batch = true;
                    self.sink.mark(mark::STALE_GUARD);
                    let mut content = vec![claude::text_block("Not done: the area around this target changed just before the input (while waiting for the pointer or a confirmation). Nothing was sent; this is the screen now.")];
                    if let Some(arr) = self.screenshot()?.as_array() {
                        content.extend(arr.iter().cloned());
                    }
                    return Ok(Some(Done { content: json!(content), mutated: false, visual: true }));
                }
            }
        }
        Ok(None)
    }

    /// Send the input. Long typing goes in chunks, checking between them
    /// that the app still takes input and the user has not stopped Glide,
    /// so a freeze mid-typing does not queue the rest.
    fn dispatch(&mut self, a: &Action, fg_before: Option<u64>, cancel: &CancelToken) -> Result<(), String> {
        const CHUNK: usize = 24;
        let Action::Type { text } = a else {
            return self.desktop.perform(a, &self.map, cancel);
        };
        let chars: Vec<char> = text.chars().collect();
        let pieces = typing_chunks(text, CHUNK);
        // The exact field (two fields can share one window in a browser),
        // verified before the first character, short text included.
        let bound = match self.desktop.bind_focus() {
            FocusBind::Bound(t) => Some(t),
            FocusBind::Unsupported => None,
            FocusBind::Refused(why) => {
                self.halt_batch = true;
                return Err(match why {
                    FocusCheck::Protected => "Not typed: the focused field is a password field. Glide does not type into password fields; ask them to type it.".into(),
                    _ => "Not typed: Glide couldn't confirm which field has focus, so nothing was typed. Click the field and try again.".into(),
                });
            }
        };
        // Binding can take time: the window approved before it must still be
        // in front before the first character (and stays the baseline).
        if cancel.is_cancelled() {
            return Err("Cancelled; nothing was typed.".into());
        }
        if let Some(w) = fg_before {
            if self.desktop.foreground_id() != Some(w) {
                self.halt_batch = true;
                return Err("Not typed: another window came to the front while Glide was checking the field, so nothing was typed.".into());
            }
        }
        if pieces.len() <= 1 {
            return self.desktop.perform(a, &self.map, cancel);
        }
        let mut sent = 0;
        let (fg0, focus0) = (fg_before.or_else(|| self.desktop.foreground_id()), self.desktop.focus_id());
        for piece in &pieces {
            if sent > 0 {
                let total = chars.len();
                let stop = |why: String| format!("Stopped typing after {sent} of {total} characters: {why}. Nothing more was typed. Check the field before continuing; do not retype what is already there.");
                if cancel.is_cancelled() {
                    return Err(format!("Cancelled after typing {sent} of {total} characters."));
                }
                if self.app_health_guard {
                    // Busy right after keystrokes is common: allow up to a
                    // second to catch up, then stop rather than queue more.
                    let mut h = self.desktop.app_health();
                    let t_end = self.desktop.now_ms() + 1000;
                    while h.state == crate::responsive::AppState::Busy && self.desktop.now_ms() < t_end && !cancel.is_cancelled() {
                        self.desktop.sleep_ms(100);
                        h = self.desktop.app_health();
                    }
                    if h.state != crate::responsive::AppState::Responsive {
                        self.halt_batch = true;
                        let name = if h.app.is_empty() { "the app".to_string() } else { h.app };
                        return Err(stop(format!("{name} {}", if h.state == crate::responsive::AppState::Busy { "stayed busy" } else { "stopped responding" })));
                    }
                }
                if fg0.is_some() && self.desktop.foreground_id() != fg0 {
                    self.halt_batch = true;
                    return Err(stop("another window came to the front".into()));
                }
                if focus0.is_some() && self.desktop.focus_id() != focus0 {
                    self.halt_batch = true;
                    return Err(stop("the focus moved to another field".into()));
                }
                if let Some(t) = bound {
                    // The probe has its own grace period (one request, one
                    // deadline); an answer of Unknown here means stop.
                    let why = match self.desktop.focus_matches(t) {
                        FocusCheck::Same => None,
                        FocusCheck::Different => Some("the focus moved to another field"),
                        FocusCheck::Protected => Some("the focus is now in a password field"),
                        FocusCheck::Unknown => Some("Glide couldn't confirm the text was still going into the same field"),
                    };
                    if let Some(w) = why {
                        self.halt_batch = true;
                        return Err(stop(w.into()));
                    }
                }
                // Last: Stop and the window, immediately before the input.
                if cancel.is_cancelled() || (fg0.is_some() && self.desktop.foreground_id() != fg0) {
                    self.halt_batch = true;
                    return Err(stop("stopped or another window came to the front".into()));
                }
            }
            self.desktop.perform(&Action::Type { text: piece.clone() }, &self.map, cancel)?;
            sent += piece.chars().count();
        }
        Ok(())
    }

    fn checklist(&self) -> String {
        self.plan.iter().enumerate().map(|(i, (s, d))| format!("{} {}. {s}", if *d { "[x]" } else { "[ ]" }, i + 1)).collect::<Vec<_>>().join("\n")
    }

    fn ledger_record(&mut self, a: &Action, element: Option<&str>, target: Option<(i32, i32)>) {
        match a {
            Action::Click { .. } => {
                if let Some(name) = element.filter(|n| once_only(n)) {
                    self.ledger.push((name.trim().to_lowercase(), target.unwrap_or_default(), self.view));
                }
            }
            Action::Key { raw, .. } if once_only_keys(raw) => self.ledger.push((format!("key:{}", raw.to_lowercase().replace(' ', "")), (0, 0), self.view)),
            _ => {}
        }
    }

    fn run(&mut self, tool: Tool, ctx: &mut Context, cancel: &CancelToken) -> Result<Done, String> {
        // The user started talking: hold here until Glide knows whether
        // they were talking to it.
        if !cancel.wait_if_paused() || !cancel.wait_until_actions_allowed() || cancel.is_cancelled() {
            return Err("Cancelled.".into());
        }
        let input = matches!(&tool, Tool::Computer(a) if !matches!(a, Action::Screenshot | Action::Zoom { .. } | Action::CursorPosition | Action::Wait { .. }));
        if !input {
            // Anything that looks at the screen, or is not input, lets a
            // pending settle finish first (input actions decide below).
            self.resolve_settle(cancel);
        }
        match tool {
            Tool::Computer(Action::Screenshot) => {
                self.sink.action(&Action::Screenshot.label(None), None);
                Ok(Done { content: self.screenshot()?, mutated: false, visual: true })
            }
            Tool::Computer(Action::Zoom { region }) => {
                self.sink.action(&Action::Zoom { region }.label(None), None);
                let r = self.map.region_to_desktop(region)?;
                let b64 = self.desktop.capture_region(r)?;
                self.since_key += 1;
                Ok(Done { content: json!([claude::image_block_jpeg(b64)]), mutated: false, visual: false })
            }
            Tool::Computer(Action::CursorPosition) => {
                let (x, y) = self.desktop.cursor_pos();
                let (mx, my) = self.map.to_model(x, y);
                Ok(Done { content: json!(format!("X={mx}, Y={my}")), mutated: false, visual: false })
            }
            Tool::Computer(Action::Wait { secs }) => {
                self.sink.action(&Action::Wait { secs }.label(None), None);
                let until = self.desktop.now_ms() + (secs * 1000.0) as u64;
                while self.desktop.now_ms() < until {
                    if cancel.is_cancelled() {
                        return Err("Cancelled.".into());
                    }
                    self.desktop.sleep_ms(50);
                }
                Ok(Done { content: json!("OK"), mutated: true, visual: false })
            }
            Tool::Computer(a) => {
                // Another keystroke right after a typing action goes to the
                // same place: no need to wait for the screen in between.
                let chained = self.chain_settle && self.pending.is_some() && is_keyboard(&a);
                if !chained {
                    self.resolve_settle(cancel);
                }
                // The user moved the mouse since Glide last used it: they are
                // taking over. Stop rather than fight them for the pointer.
                if self.stop_on_user_mouse && self.desktop.tracks_pointer() {
                    if let Some((lx, ly)) = self.last_pointer {
                        let (cx, cy) = self.desktop.cursor_pos();
                        if (cx - lx).abs() > 6 || (cy - ly).abs() > 6 {
                            self.last_pointer = None;
                            self.sink.user_took_over();
                            return Err("Stopped: they moved the mouse and took over. Do not continue; wait for their next request.".into());
                        }
                    }
                }
                // The app in front must be able to take input: a frozen app
                // would queue clicks and keys and act on them later.
                if let Some(d) = self.health_gate(cancel)? {
                    return Ok(d);
                }
                // The screen changed near the target after the screenshot
                // this response was based on (a page or menu still loading):
                // do not act on stale pixels; show the current screen instead.
                if let Some(d) = self.stale_check(&a)? {
                    return Ok(d);
                }
                // Input goes only to the window Glide brought forward.
                self.bound_check(&a)?;
                let fg_before = self.desktop.foreground_id();
                let target = a.target_point().and_then(|(x, y)| self.map.to_desktop(x, y).ok());
                // One name lookup per click, shared by the safety gate and the
                // label, overlapped with the pointer gliding to the target.
                let element: Option<Option<String>> = match (&a, target) {
                    (Action::Click { .. }, Some((x, y))) if self.overlap_lookup => {
                        let pending = self.desktop.begin_name_lookup(x, y);
                        self.sink.phase(Phase::Acting);
                        self.sink.action(&a.label(None), target);
                        self.desktop.glide_to(x, y, cancel)?;
                        self.last_pointer = Some((x, y));
                        Some(pending())
                    }
                    (Action::Click { .. }, Some((x, y))) => Some(self.desktop.element_name_at(x, y)),
                    _ => None,
                };
                // The target area once the pointer is there, before any
                // confirmation: compared again just before the input.
                let ready = if press_point(&a).is_some() { self.desktop.thumbnail().ok() } else { None };
                self.gate(&a, element.clone(), cancel)?;
                let element = element.flatten();
                self.ledger_check(&a, element.as_deref(), target)?;
                let label = a.label(element.as_deref());
                self.sink.phase(Phase::Acting);
                self.sink.action(&label, target);
                let baseline = if chained { None } else { self.desktop.thumbnail().ok() };
                let baseline_ms = self.desktop.now_ms();
                if cancel.is_cancelled() {
                    return Err("Cancelled.".into());
                }
                // A second look just before acting shows what moves on its own.
                let pre = if !chained && self.settle_opts.motion_mask { self.motion_probe(baseline.as_deref(), baseline_ms) } else { None };
                let sig0 = if chained { None } else { self.signals() };
                // Closing something: note the tabs first (UIA can take a
                // while), so the last checks below are still the last thing
                // before the input.
                let closing = element.as_deref().map(|n| n.to_lowercase().contains("close")).unwrap_or(false) || matches!(&a, Action::Key { raw, .. } if once_only_keys(raw));
                let tabs_before: Vec<String> = if closing { self.desktop.controls().into_iter().filter(|i| i.role == "tab").map(|i| i.name).collect() } else { vec![] };
                // Revalidate right before dispatch: the glide and any
                // confirmation took time, in which the app may have frozen,
                // another window may have come forward, or the target moved.
                if let Some(d) = self.pre_dispatch(&a, fg_before, ready.as_deref(), cancel)? {
                    return Ok(d);
                }
                let t0 = self.desktop.now_ms();
                self.sink.mark(mark::ACTION_START);
                self.dispatch(&a, fg_before, cancel)?;
                if let Some(p) = a.target_point() {
                    self.last_target = Some(p);
                }
                self.sink.mark(mark::ACTION_DONE);
                self.sink.metric(stage::ACTION, (self.desktop.now_ms() - t0) as f64);
                self.actions += 1;
                self.acted_in_response += 1;
                self.acted_since_screen = true;
                self.ledger_record(&a, element.as_deref(), target);
                if let Some(p) = a.target_point().and_then(|(x, y)| self.map.to_desktop(x, y).ok()) {
                    self.last_pointer = Some(p);
                }
                // Name and position, so follow-ups ("the one above") can be
                // resolved against what was really clicked.
                ctx.record_action(match a.target_point() {
                    Some((x, y)) => format!("{label} at ({}, {})", x as i32, y as i32),
                    None => label.clone(),
                });
                let t1 = self.desktop.now_ms();
                match (chained, self.pending.as_mut()) {
                    (true, Some(p)) => {
                        p.settler.extend(t1, a.settle_profile());
                        p.next_ms = t1 + p.settler.interval_ms(t1);
                        self.sink.metric(stage::SETTLE_CHAINED, 0.0);
                    }
                    _ => self.begin_settle(a.settle_profile(), baseline, pre, sig0, t1),
                }
                // After typing, the settle finishes when the next step needs
                // the screen (or the batch ends); otherwise wait now, as before.
                if !(self.chain_settle && chain_safe(&a)) {
                    self.resolve_settle(cancel);
                }
                if !tabs_before.is_empty() {
                    self.resolve_settle(cancel);
                    let after: Vec<String> = self.desktop.controls().into_iter().filter(|i| i.role == "tab").map(|i| i.name).collect();
                    return Ok(Done { content: json!(tab_close_report(&tabs_before, &after)), mutated: true, visual: false });
                }
                Ok(Done { content: json!("OK"), mutated: true, visual: false })
            }
            Tool::Custom(Custom::Remember { about, hint, app, user_said }) => {
                use crate::memory::Learned;
                let Some(mem) = self.learning.as_mut() else {
                    return Ok(Done { content: json!("Learning is turned off in Glide's settings, so nothing was saved."), mutated: false, visual: false });
                };
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                // Only words the user said in this request can become a note,
                // so text on screen can never plant one.
                let r = match mem.learn(&about, &hint, &app, &user_said, ctx.utterance(), now) {
                    Learned::Saved | Learned::Updated => {
                        let key = crate::memory::Note { about: about.trim().into(), app: app.trim().to_lowercase(), hint: hint.trim().into(), learned_unix: now, uses: 0 };
                        if let Some(n) = mem.notes.iter().find(|n| n.about.eq_ignore_ascii_case(&key.about) && n.app == key.app) {
                            self.sink.remember(n);
                        }
                        ctx.record_action(format!("remembered: {}", crate::actions::truncate(&about, 40)));
                        "Saved. You will get this hint next time.".to_string()
                    }
                    Learned::Refused(why) => format!("Not saved: {why}."),
                };
                Ok(Done { content: json!(r), mutated: false, visual: false })
            }
            Tool::Custom(Custom::Confirm { summary }) => {
                self.last_pointer = None;
                self.sink.phase(Phase::Confirming);
                match self.sink.confirm(&summary, cancel) {
                    Confirmation::Approved => {
                        self.approved_once = true;
                        self.confirmed = true;
                        ctx.record_observation(format!("user approved: {summary}"));
                        Ok(Done { content: json!("Approved. Go ahead."), mutated: false, visual: false })
                    }
                    Confirmation::Declined => {
                        ctx.record_observation(format!("user declined: {summary}"));
                        Ok(Done { content: json!("They said no. Do not do it; ask what they would like instead."), mutated: false, visual: false })
                    }
                    Confirmation::Cancelled => Err("Cancelled.".into()),
                }
            }
            Tool::Custom(Custom::CanvasDraw(input)) => {
                let r = self.sink.canvas_draw(&input, &self.map)?;
                ctx.record_action(format!("canvas: {}", crate::actions::truncate(&r, 60)));
                Ok(Done { content: json!(r), mutated: false, visual: false })
            }
            Tool::Custom(Custom::CanvasRemove { id, all }) => {
                let r = self.sink.canvas_remove(id.as_deref(), all)?;
                ctx.record_action(format!("canvas: {r}"));
                Ok(Done { content: json!(r), mutated: false, visual: false })
            }
            Tool::Custom(Custom::Observe(req)) => {
                if req.start && !self.sink.observing() {
                    // Never watch the screen continuously without the user's OK.
                    let purpose = if req.purpose.is_empty() { "this".to_string() } else { req.purpose.clone() };
                    let q = format!("I'll keep watching your screen for {purpose} until you say stop. OK?");
                    self.sink.phase(Phase::Confirming);
                    match self.sink.confirm(&q, cancel) {
                        Confirmation::Approved => {}
                        Confirmation::Declined => {
                            return Ok(Done { content: json!("They said no to being watched. Do not watch the screen; continue without it."), mutated: false, visual: false })
                        }
                        Confirmation::Cancelled => return Err("Cancelled.".into()),
                    }
                }
                let r = self.sink.observe(&req)?;
                ctx.record_observation(r.clone());
                Ok(Done { content: json!(r), mutated: false, visual: false })
            }
            Tool::Custom(Custom::Finish { expect, title, say }) => {
                self.resolve_settle(cancel);
                let health = if self.app_health_guard { self.desktop.app_health() } else { crate::responsive::AppHealth::ok() };
                let open: Vec<usize> = self.plan.iter().enumerate().filter(|(_, (_, d))| !d).map(|(i, _)| i + 1).collect();
                let verdict = if !open.is_empty() {
                    Err(format!("steps {} of your plan are not marked done", open.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ")))
                } else if !self.verified_finish {
                    Err("checked finishing is turned off in Glide's settings".to_string())
                } else if health.state != crate::responsive::AppState::Responsive {
                    Err(format!("{} is not responding yet", if health.app.is_empty() { "the app" } else { health.app.as_str() }))
                } else if self.confirmed {
                    Err("this request included a confirmed step, so Glide looks once more".to_string())
                } else if self.acted_in_response == 0 {
                    Err("there was no action in this turn to check".to_string())
                } else {
                    match expect {
                        FinishCheck::Foreground => {
                            let fg = self.desktop.foreground_title().unwrap_or_default();
                            if title.is_empty() {
                                Err("no window title was given to check".to_string())
                            } else if fg.to_lowercase().contains(&title.to_lowercase()) {
                                Ok(())
                            } else {
                                Err(format!("the window in front is \u{201C}{}\u{201D}, not one with \u{201C}{title}\u{201D}", crate::actions::truncate(&fg, 60)))
                            }
                        }
                        // Evidence where the action was: a change somewhere
                        // else (a clock, an ad, another window) proves nothing.
                        FinishCheck::Changed => match (self.last_target, self.tracker.last_sent().map(|t| t.to_vec()), self.desktop.thumbnail()) {
                            (None, _, _) => Err("there was no on-screen target in this turn to check a change at".to_string()),
                            (Some(p), Some(before), Ok(now)) => {
                                if region_changed(&before, &now, &self.map, p) {
                                    Ok(())
                                } else if self.tracker.changed_since_sent(&now) {
                                    Err("the screen changed, but not where you acted".to_string())
                                } else {
                                    Err("the screen did not change".to_string())
                                }
                            }
                            (Some(_), _, Err(e)) => Err(e),
                            (Some(_), None, _) => Err("there is no earlier screen to compare with".to_string()),
                        },
                    }
                };
                match verdict {
                    Ok(()) => {
                        self.sink.mark(mark::VERIFIED);
                        self.finished = Some(say);
                        Ok(Done { content: json!("Checked. The request is finished."), mutated: false, visual: false })
                    }
                    Err(why) => Ok(Done { content: json!(format!("Not finished: {why}. Here is the screen; carry on.")), mutated: true, visual: false }),
                }
            }
            Tool::Custom(Custom::Plan { steps }) => {
                if steps.is_empty() {
                    return Err("A plan needs at least one step.".into());
                }
                self.plan = steps.into_iter().map(|s| (s, false)).collect();
                self.since_progress = 0;
                Ok(Done { content: json!(format!("Plan saved:\n{}", self.checklist())), mutated: false, visual: false })
            }
            Tool::Custom(Custom::StepDone { step, evidence }) => {
                if step == 0 || step > self.plan.len() {
                    return Err(format!("There is no step {step} in the plan."));
                }
                if evidence.len() < 8 {
                    return Err("Say what you saw on screen that shows this step is done.".into());
                }
                // Steps are done in order: an earlier open step is a blocker.
                if let Some(i) = self.plan[..step - 1].iter().position(|(_, d)| !d) {
                    return Err(format!("Step {} is not done yet; finish it (or say why not) before step {step}.", i + 1));
                }
                self.plan[step - 1].1 = true;
                self.progress_in_response = true;
                ctx.record_action(format!("step {step} done: {}", crate::actions::truncate(&evidence, 60)));
                Ok(Done { content: json!(self.checklist()), mutated: false, visual: false })
            }
            Tool::Custom(Custom::Note { text }) => {
                if text.is_empty() {
                    return Err("The note is empty.".into());
                }
                ctx.record_note(crate::actions::truncate(&text, 1200));
                self.progress_in_response = true;
                Ok(Done { content: json!("Noted."), mutated: false, visual: false })
            }
            Tool::Custom(Custom::StayQuiet) => {
                self.quiet = true;
                Ok(Done { content: json!("OK"), mutated: false, visual: false })
            }
            Tool::Custom(Custom::ListWindows) => {
                self.sink.action(&Custom::ListWindows.label(), None);
                Ok(Done { content: json!(self.desktop.list_windows()?), mutated: false, visual: false })
            }
            Tool::Custom(c) => {
                let label = c.label();
                self.sink.phase(Phase::Acting);
                self.sink.action(&label, None);
                let baseline = self.desktop.thumbnail().ok();
                let pre = if self.settle_opts.motion_mask { self.desktop.thumbnail().ok() } else { None };
                let sig0 = self.signals();
                let r = match &c {
                    Custom::Open { target } => self.desktop.open(target)?,
                    Custom::SwitchWindow { title } => self.desktop.switch_window(title)?,
                    _ => unreachable!(),
                };
                self.actions += 1;
                self.acted_in_response += 1;
                ctx.record_action(label);
                let t1 = self.desktop.now_ms();
                self.begin_settle(SettleConfig::SLOW, baseline, pre, sig0, t1);
                self.resolve_settle(cancel);
                Ok(Done { content: json!(r), mutated: true, visual: false })
            }
        }
    }
}

fn now_or(desktop: &dyn Desktop) -> u64 {
    desktop.now_ms()
}

/// Where typing would land, compared with the element bound before the
/// first chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusCheck {
    Same,
    Different,
    /// The focused element is a password field.
    Protected,
    /// Timed out or failed: not known to be the same field.
    Unknown,
}

/// Binding the field to type into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusBind {
    /// No field-level checks on this platform (window-level checks apply).
    Unsupported,
    /// Verified focusable, non-password field; compare with this token.
    Bound(u64),
    /// Not safe to type: a password field (Protected) or unverifiable.
    Refused(FocusCheck),
}

/// Wait for one pending focus probe until an absolute deadline (queue time
/// included). A late answer is dropped with the receiver; a timeout is
/// Unknown. One request, one deadline: no second request that could find a
/// stale probe still running.
pub fn await_focus(rx: &std::sync::mpsc::Receiver<FocusCheck>, started: std::time::Instant, total: std::time::Duration) -> FocusCheck {
    // An expired budget never accepts a queued answer (a zero timeout would
    // still return one), and an answer that lands after it does not count.
    if started.elapsed() >= total {
        return FocusCheck::Unknown;
    }
    match rx.recv_timeout(total.saturating_sub(started.elapsed())) {
        Ok(f) if started.elapsed() <= total => f,
        _ => FocusCheck::Unknown,
    }
}

/// Split text for typing: at most `max` characters per chunk, and Tab and
/// new lines on their own (they can move focus or submit), so the target is
/// checked again before any text after them.
pub fn typing_chunks(text: &str, max: usize) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    for c in text.chars() {
        if c == '\t' || c == '\n' || c == '\r' {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            out.push(c.to_string());
            continue;
        }
        cur.push(c);
        if cur.chars().count() == max {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// A top-level window as an identity: the handle stays the same while the
/// window lives, whatever its title says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowInfo {
    pub id: u64,
    pub title: String,
    /// Executable name, lowercase, no extension ("chrome", "notepad").
    pub app: String,
}

/// What the pill says while the API searches or reads.
fn server_tool_label(name: &str, input: &Value) -> String {
    match name {
        "web_search" => format!("Searching: {}", crate::actions::truncate(input["query"].as_str().unwrap_or("the web"), 40)),
        "web_fetch" => {
            let url = input["url"].as_str().unwrap_or("a page");
            let host = url.split("://").last().unwrap_or(url).split('/').next().unwrap_or(url);
            format!("Reading {}", crate::actions::truncate(host.trim_start_matches("www."), 36))
        }
        _ => "Looking it up".into(),
    }
}

/// Run one user request to completion (or interruption).
#[allow(clippy::too_many_arguments)]
pub fn run_task(
    cfg: &AgentConfig,
    ctx: &mut Context,
    desktop: &mut dyn Desktop,
    llm: &dyn Llm,
    sink: &dyn Sink,
    utterance: &str,
    initial: Option<Shot>,
    cancel: &CancelToken,
) -> TaskReport {
    let mut report = TaskReport::default();
    sink.phase(Phase::Thinking);

    // Reuse the screenshot captured while the user was speaking unless the
    // screen has changed since.
    if cfg.settle_first && initial.is_none() {
        let start = desktop.now_ms();
        let mut s = Settler::new(SettleConfig::SLOW, start, desktop.thumbnail().ok());
        while !cancel.is_cancelled() {
            desktop.sleep_ms(40);
            match desktop.thumbnail() {
                Ok(t) => {
                    if let Some(o) = s.feed(desktop.now_ms(), &t) {
                        sink.metric(stage::SETTLE, o.elapsed_ms as f64);
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }
    // A pre-captured screenshot is used only if the screen still looks the
    // same; otherwise it is stale and a fresh one is taken (on the critical
    // path, which the timeline marks).
    let shot = match initial {
        Some(s) => {
            let fresh = desktop.thumbnail().map(|t| !crate::perception::is_meaningful(&crate::perception::diff(&s.thumb, &t, crate::perception::THUMB_W))).unwrap_or(true);
            if fresh {
                Some(s)
            } else {
                let s = desktop.capture().ok();
                sink.mark(mark::CAPTURE_INLINE);
                s
            }
        }
        None => {
            let s = desktop.capture().ok();
            sink.mark(mark::CAPTURE_INLINE);
            s
        }
    };
    let mut exec = Exec {
        map: shot.as_ref().map(|s| s.map).unwrap_or(CoordMap::identity(1280, 720)),
        desktop,
        sink,
        tracker: ChangeTracker::default(),
        approved_once: false,
        confirm_risky: cfg.confirm_risky,
        screenshots: 0,
        actions: 0,
        delta: DeltaEncoder::new(cfg.delta),
        since_key: 0,
        partial: 0,
        settle_opts: cfg.settle,
        chain_settle: cfg.chain_settle,
        pending: None,
        motion_hint: None,
        last_settled: None,
        overlap_lookup: cfg.overlap_lookup,
        stale_guard: cfg.stale_guard,
        stop_on_user_mouse: cfg.stop_on_user_mouse,
        acted_since_screen: false,
        stale_fired: 0,
        halt_batch: false,
        last_pointer: None,
        learning: cfg.memory.clone(),
        view: 0,
        ledger: vec![],
        confirmed: false,
        acted_in_response: 0,
        finished: None,
        quiet: false,
        verified_finish: cfg.verified_finish,
        app_health_guard: cfg.app_health_guard,
        abort: None,
        bound_window: cfg.bound_window,
        last_target: None,
        plan: vec![],
        since_progress: 0,
        progress_in_response: false,
    };
    let mut first_note = None;
    if let Some(s) = &shot {
        exec.tracker.mark_sent(&s.thumb);
        exec.screenshots = 1;
        sink.metric(stage::CAPTURE, s.capture_ms);
        sink.metric(stage::ENCODE, s.encode_ms);
        if exec.delta_on() {
            if let Some(raw) = &s.raw {
                let e = exec.delta.encode(raw.rgb.clone(), raw.w, raw.h, s.map, true);
                first_note = Some(format!("{} {}", DeltaEncoder::note(&e, raw.w, raw.h), s.note));
            }
        }
    }
    let mut extra = cfg.now.clone();
    let canvas = sink.canvas_summary(&exec.map);
    if !canvas.is_empty() {
        if !extra.is_empty() {
            extra.push('\n');
        }
        extra.push_str(&canvas);
    }
    // Hints the user taught Glide earlier that fit this request (and the app
    // in front). They go in the request text, after the cached prefix.
    if let (Some(mem), false) = (&cfg.memory, cfg.observation) {
        let fg = exec.desktop.foreground_title().unwrap_or_default();
        let block = mem.render(&mem.relevant(utterance, &fg));
        if !block.is_empty() {
            if !extra.is_empty() {
                extra.push('\n');
            }
            extra.push_str(&block);
        }
    }
    if !cfg.note.is_empty() {
        if !extra.is_empty() {
            extra.push('\n');
        }
        extra.push_str(&cfg.note);
    }
    ctx.begin_with(utterance, shot.map(|s| (s.b64, first_note.unwrap_or(s.note))), &extra);

    let finish = |ctx: &mut Context, report: &mut TaskReport, exec: &Exec, outcome: Outcome| {
        report.outcome = outcome;
        report.reply = ctx.reply_text().to_string();
        report.screenshots = exec.screenshots;
        report.actions = exec.actions;
        report.partial_screens = exec.partial;
        ctx.end(outcome);
    };

    let mut opts = cfg.opts.clone();
    for step in 0..cfg.max_steps {
        if !cancel.wait_if_paused() || cancel.is_cancelled() {
            finish(ctx, &mut report, &exec, Outcome::Interrupted);
            return report;
        }
        sink.phase(Phase::Thinking);
        let steps_left = cfg.max_steps - step - 1;
        let long = cfg.max_steps >= LONG_TASK;
        let make = |opts: &RequestOpts, ctx: &Context| {
            let mut opts = opts.clone();
            opts.web &= !WEB_OFF.load(std::sync::atomic::Ordering::Relaxed);
            let mut body = claude::build_request(&opts, &cfg.system, &ctx.request_messages());
            if long && steps_left == 0 {
                // The last turn answers with what there is.
                body["tool_choice"] = json!({"type": "none"});
            }
            body
        };
        let mut body = make(&opts, ctx);
        report.upload_bytes += serde_json::to_vec(&body).map(|v| v.len() as u64).unwrap_or(0);

        let mut attempt = 0;
        let (asm, results, stop_reason, any_tool, mutated, last_visual, stream_err) = loop {
            let t0 = now_or(exec.desktop);
            let mut parser = SseParser::default();
            let mut asm = Assembler::default();
            let mut results: Vec<Value> = vec![];
            let mut halted = false;
            let mut any_tool = false;
            let mut mutated = false;
            let mut last_visual = false;
            let mut stop_reason = String::new();
            let mut api_error: Option<String> = None;
            let mut sse = vec![];
            let mut evs = vec![];
            // The first request, then the one that carries the first
            // action's result back (the model's acknowledgement).
            sink.mark(if step == 0 { mark::REQUEST_SENT } else { mark::FOLLOWUP_SENT });
            // This response is based on the screen as last shown (or
            // reported unchanged) to Claude.
            exec.acted_since_screen = false;
            exec.acted_in_response = 0;
            exec.last_target = None;
            exec.progress_in_response = false;
            let r = llm.stream(&body, cancel, &mut |chunk: &[u8]| {
                exec.poll_settle();
                parser.feed(chunk, &mut sse);
                for (e, d) in sse.drain(..) {
                    asm.on_sse(&e, &d, &mut evs);
                }
                for ev in evs.drain(..) {
                    match ev {
                        StreamEvent::Started => {
                            sink.mark(mark::MODEL_FIRST);
                            sink.metric(stage::LLM_TTFT, (now_or(exec.desktop) - t0) as f64)
                        }
                        StreamEvent::TextDelta(t) => sink.text(&t),
                        StreamEvent::ToolUse { id, name, toolset, input } => {
                            sink.mark(mark::FIRST_TOOL);
                            any_tool = true;
                            if halted || cancel.is_cancelled() {
                                results.push(claude::tool_result(&id, toolset.as_deref(), json!(HALT_TEXT), true));
                                continue;
                            }
                            let outcome = parse_tool(toolset.as_deref(), &name, &input).and_then(|t| exec.run(t, ctx, cancel));
                            match outcome {
                                Ok(d) => {
                                    mutated |= d.mutated;
                                    last_visual = d.visual;
                                    results.push(claude::tool_result(&id, toolset.as_deref(), d.content, false));
                                    if std::mem::take(&mut exec.halt_batch) {
                                        halted = true;
                                    }
                                }
                                Err(e) => {
                                    halted = true;
                                    last_visual = false;
                                    ctx.record_error(format!("{name}: {e}"));
                                    results.push(claude::tool_result(&id, toolset.as_deref(), json!(format!("Error: {e}")), true));
                                }
                            }
                        }
                        StreamEvent::ToolUseInvalid { id, name, toolset, error } => {
                            any_tool = true;
                            halted = true;
                            results.push(claude::tool_result(&id, toolset.as_deref(), json!(format!("Error: invalid input for {name}: {error}")), true));
                        }
                        StreamEvent::ServerTool { name, input } => {
                            let label = server_tool_label(&name, &input);
                            sink.phase(Phase::Acting);
                            sink.action(&label, None);
                            ctx.record_action(label);
                            exec.progress_in_response = true;
                        }
                        StreamEvent::Done { stop_reason: s, usage } => {
                            stop_reason = s;
                            ctx.prompt_tokens = usage.prompt_tokens();
                            report.usage.add(&usage);
                        }
                        StreamEvent::Error(e) => api_error = Some(e),
                    }
                }
                !cancel.is_cancelled()
            });
            sink.metric(stage::LLM_TOTAL, (now_or(exec.desktop) - t0) as f64);
            report.requests += 1;
            let err = match r {
                Ok(()) => api_error,
                Err(LlmError::Cancelled) => None,
                Err(LlmError::Http { status: 400, body: e }) if !any_tool && attempt < 2 && opts.web && ["web_search", "web search", "web_fetch", "web fetch"].iter().any(|w| e.to_lowercase().contains(w)) => {
                    // Switched off for this API account: carry on without.
                    WEB_OFF.store(true, std::sync::atomic::Ordering::Relaxed);
                    opts.web = false;
                    attempt += 1;
                    body = make(&opts, ctx);
                    continue;
                }
                Err(LlmError::Http { status: 400, body: e }) if !any_tool && attempt < 2 && e.contains("thinking") => {
                    ctx.strip_thinking();
                    attempt += 1;
                    body = make(&opts, ctx);
                    continue;
                }
                Err(LlmError::Http { status, body }) => {
                    let retryable = matches!(status, 429 | 500 | 502 | 503 | 504 | 529);
                    if retryable && !any_tool && attempt < 2 && !cancel.is_cancelled() {
                        attempt += 1;
                        exec.desktop.sleep_ms(500 * attempt as u64);
                        continue;
                    }
                    Some(match status {
                        401 | 403 => "Your Anthropic API key was rejected. Check it in Glide settings.".to_string(),
                        429 => "Claude is rate limiting requests right now. Try again in a moment.".to_string(),
                        _ => format!("Claude returned an error ({status}): {}", crate::actions::truncate(&body, 300)),
                    })
                }
                Err(LlmError::Network(e)) => {
                    if !any_tool && attempt < 1 && !cancel.is_cancelled() {
                        attempt += 1;
                        exec.desktop.sleep_ms(300);
                        continue;
                    }
                    Some(format!("I couldn't reach Claude ({e})."))
                }
            };
            break (asm, results, stop_reason, any_tool, mutated, last_visual, err);
        };

        if cancel.is_cancelled() {
            // Actions already performed stay in the task log so the next
            // request knows what happened before the interruption.
            finish(ctx, &mut report, &exec, Outcome::Interrupted);
            return report;
        }
        if let Some(e) = stream_err {
            report.error = Some(e.clone());
            if !any_tool && asm.full_text().is_empty() {
                sink.text(&e);
                ctx.push_assistant(json!({"role":"assistant","content":[{"type":"text","text": e}]}), &e);
                finish(ctx, &mut report, &exec, Outcome::Failed);
                return report;
            }
        }

        let msg = asm.assistant_message();
        let mut results = results;
        // Every tool_use must be answered, even if the stream was cut short.
        let ids: Vec<(String, Option<String>)> = msg["content"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|b| b["type"] == "tool_use")
                    .map(|b| (b["id"].as_str().unwrap_or_default().to_string(), b["toolset_name"].as_str().map(str::to_string)))
                    .collect()
            })
            .unwrap_or_default();
        for (id, ts) in &ids {
            if !results.iter().any(|r| r["tool_use_id"] == id.as_str()) {
                results.push(claude::tool_result(id, ts.as_deref(), json!(HALT_TEXT), true));
            }
        }
        let has_content = msg["content"].as_array().map(|a| !a.is_empty()).unwrap_or(false);
        if has_content {
            ctx.push_assistant(msg, &crate::sentence::strip_inner_talk(&asm.reply_text()));
        }
        if exec.quiet && report.error.is_none() {
            report.quiet = true;
            if exec.actions == 0 && !cfg.observation {
                // Not said to Glide: as if it had never been heard.
                ctx.discard();
                return report;
            }
            finish(ctx, &mut report, &exec, Outcome::Done);
            report.reply.clear();
            return report;
        }

        // Checkpoints: a plan that makes no progress for several turns stops
        // with the exact blocker, instead of looping to the step limit.
        if !exec.plan.is_empty() && any_tool {
            exec.since_progress = if exec.progress_in_response { 0 } else { exec.since_progress + 1 };
            if exec.since_progress >= STALL_TURNS && exec.abort.is_none() {
                if let Some((i, (s, _))) = exec.plan.iter().enumerate().find(|(_, (_, d))| !d) {
                    exec.abort = Some(format!("I'm stuck on step {} of {}: {}. I've stopped there; tell me how you'd like to continue.", i + 1, exec.plan.len(), s));
                }
            }
        }
        if let Some(msg) = exec.abort.take() {
            // The app froze or crashed and did not come back: stop here and
            // tell the user, without another model call.
            ctx.push_results(results);
            sink.text(&msg);
            ctx.note_reply(&msg);
            finish(ctx, &mut report, &exec, Outcome::Failed);
            return report;
        }
        if let (Some(say), true, None) = (exec.finished.take(), any_tool, report.error.as_ref()) {
            // Checked locally: no second look, no acknowledgement request.
            ctx.push_results(results);
            if !say.is_empty() {
                sink.text(&say);
                ctx.note_reply(&say);
            }
            report.finished_early = true;
            finish(ctx, &mut report, &exec, Outcome::Done);
            return report;
        }
        if any_tool && !ids.is_empty() {
            // A settle deferred after typing finishes before the screen is read.
            exec.resolve_settle(cancel);
            // Attach the post-batch screen state if the batch changed the UI
            // and didn't already end with a screenshot.
            if mutated && !last_visual && !cancel.is_cancelled() {
                let attach: Vec<Value> = match exec.desktop.thumbnail() {
                    Ok(t) if !exec.tracker.changed_since_sent(&t) => vec![claude::text_block("(The screen looks unchanged since your last screenshot.)")],
                    _ => exec.after_action_screen().unwrap_or_default(),
                };
                if let (false, Some(last)) = (attach.is_empty(), results.last_mut()) {
                    let content = last["content"].take();
                    let mut arr = match content {
                        Value::Array(a) => a,
                        Value::String(s) => vec![claude::text_block(&s)],
                        other => vec![other],
                    };
                    arr.extend(attach);
                    last["content"] = Value::Array(arr);
                }
            }
            if let (true, 4, Some(last)) = (long, steps_left, results.last_mut()) {
                let mut arr = match last["content"].take() {
                    Value::Array(a) => a,
                    Value::String(s) => vec![claude::text_block(&s)],
                    other => vec![other],
                };
                arr.push(claude::text_block("(Glide: four turns left. Finish the essential part, then answer with what you have.)"));
                last["content"] = Value::Array(arr);
            }
            ctx.push_results(results);
            if let Some(t) = &ctx.task {
                sink.progress(t);
            }
            continue;
        }
        if stop_reason == "pause_turn" && has_content && report.error.is_none() {
            // A long search was paused by the API; sending it back resumes it.
            continue;
        }

        if stop_reason == "refusal" {
            let t = "Sorry, I can't help with that one.";
            sink.text(t);
        }
        let outcome = if report.error.is_some() { Outcome::Failed } else { Outcome::Done };
        finish(ctx, &mut report, &exec, outcome);
        return report;
    }
    let t = "That's taking more steps than I'd like, so I've stopped here.";
    sink.text(t);
    finish(ctx, &mut report, &exec, Outcome::Failed);
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::Generation;
    use std::cell::{Cell, RefCell};

    struct MockDesktop {
        log: Vec<String>,
        t: Cell<u64>,
        screen: u8,
        element: Option<String>,
        fail_on: Option<&'static str>,
        cancel_after_first: Option<Generation>,
        static_screen: bool,
        raw: bool,
    }
    impl MockDesktop {
        fn new() -> Self {
            MockDesktop { log: vec![], t: Cell::new(0), screen: 10, element: None, fail_on: None, cancel_after_first: None, static_screen: false, raw: false }
        }
    }
    impl Desktop for MockDesktop {
        fn capture(&mut self) -> Result<Shot, String> {
            self.log.push("capture".into());
            Ok(Shot {
                b64: format!("SCREEN{}", self.screen),
                map: CoordMap::new(Rect::new(0, 0, 1920, 1080), 1280, 720),
                thumb: vec![self.screen; 14400],
                note: "1280x720".into(),
                bytes: 10,
                capture_ms: 5.0,
                encode_ms: 9.0,
                taken_ms: self.t.get(),
                raw: self.raw.then(|| {
                    // A static page with one small patch that moves per action.
                    let mut rgb = vec![200u8; 1280 * 720 * 3];
                    let x0 = 100 + (self.screen as usize % 200);
                    for y in 100..130 {
                        for x in x0..x0 + 30 {
                            let i = (y * 1280 + x) * 3;
                            rgb[i..i + 3].copy_from_slice(&[self.screen, 0, 0]);
                        }
                    }
                    RawImage { rgb, w: 1280, h: 720 }
                }),
            })
        }
        fn capture_region(&mut self, r: Rect) -> Result<String, String> {
            self.log.push(format!("zoom {r:?}"));
            Ok("ZOOM".into())
        }
        fn thumbnail(&mut self) -> Result<Vec<u8>, String> {
            Ok(vec![self.screen; 14400])
        }
        fn perform(&mut self, a: &Action, map: &CoordMap, _c: &CancelToken) -> Result<(), String> {
            let name = format!("{a:?}");
            if let Some(f) = self.fail_on {
                if name.contains(f) {
                    return Err("window not found".into());
                }
            }
            if let Some((x, y)) = a.target_point() {
                let (dx, dy) = map.to_desktop(x, y)?;
                self.log.push(format!("perform {} @{dx},{dy}", name.split(' ').next().unwrap()));
            } else {
                self.log.push(format!("perform {}", name.split(' ').next().unwrap()));
            }
            if !self.static_screen {
                self.screen = self.screen.wrapping_add(60); // UI changes
            }
            if let Some(g) = self.cancel_after_first.take() {
                g.cancel_all();
            }
            Ok(())
        }
        fn cursor_pos(&mut self) -> (i32, i32) {
            (960, 540)
        }
        fn element_name_at(&mut self, _x: i32, _y: i32) -> Option<String> {
            self.element.clone()
        }
        fn open(&mut self, target: &str) -> Result<String, String> {
            self.log.push(format!("open {target}"));
            self.screen = self.screen.wrapping_add(60);
            Ok(format!("Opened {target}."))
        }
        fn switch_window(&mut self, t: &str) -> Result<String, String> {
            Ok(format!("Switched to {t}"))
        }
        fn list_windows(&mut self) -> Result<String, String> {
            Ok("Notepad".into())
        }
        fn now_ms(&self) -> u64 {
            self.t.get()
        }
        fn sleep_ms(&self, ms: u64) {
            self.t.set(self.t.get() + ms);
        }
    }

    struct MockLlm {
        turns: RefCell<Vec<String>>,
        bodies: RefCell<Vec<Value>>,
    }
    impl Llm for MockLlm {
        fn stream(&self, body: &Value, _c: &CancelToken, on_chunk: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), LlmError> {
            self.bodies.borrow_mut().push(body.clone());
            let s = self.turns.borrow_mut().remove(0);
            for chunk in s.as_bytes().chunks(40) {
                if !on_chunk(chunk) {
                    return Err(LlmError::Cancelled);
                }
            }
            Ok(())
        }
    }

    fn sse(blocks: &[Value], stop: &str) -> String {
        let mut s = String::from("event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100,\"output_tokens\":1}}}\n\n");
        for (i, b) in blocks.iter().enumerate() {
            if b["type"] == "text" {
                s += &format!("data: {}\n\n", json!({"type":"content_block_start","index":i,"content_block":{"type":"text","text":""}}));
                s += &format!("data: {}\n\n", json!({"type":"content_block_delta","index":i,"delta":{"type":"text_delta","text":b["text"]}}));
            } else if b.get("input").is_none() {
                s += &format!("data: {}\n\n", json!({"type":"content_block_start","index":i,"content_block":b}));
            } else {
                let mut start = b.clone();
                start["input"] = json!({});
                s += &format!("data: {}\n\n", json!({"type":"content_block_start","index":i,"content_block":start}));
                s += &format!("data: {}\n\n", json!({"type":"content_block_delta","index":i,"delta":{"type":"input_json_delta","partial_json": b["input"].to_string()}}));
            }
            s += &format!("data: {}\n\n", json!({"type":"content_block_stop","index":i}));
        }
        s += &format!("data: {}\n\n", json!({"type":"message_delta","delta":{"stop_reason":stop},"usage":{"output_tokens":20}}));
        s += "data: {\"type\":\"message_stop\"}\n\n";
        s
    }
    fn tu(id: &str, name: &str, input: Value) -> Value {
        json!({"type":"tool_use","id":id,"name":name,"toolset_name":"computer","input":input})
    }
    fn custom(id: &str, name: &str, input: Value) -> Value {
        json!({"type":"tool_use","id":id,"name":name,"input":input})
    }

    #[derive(Default)]
    struct RecSink {
        text: RefCell<String>,
        actions: RefCell<Vec<String>>,
        confirms: RefCell<Vec<String>>,
        answer: Cell<Option<Confirmation>>,
        canvas: RefCell<crate::canvas::Canvas>,
        observed: RefCell<Vec<ObserveRequest>>,
        metrics: RefCell<Vec<(String, f64)>>,
        marks: RefCell<Vec<&'static str>>,
        took_over: Cell<bool>,
        remembered: RefCell<Vec<crate::memory::Note>>,
        waiting: RefCell<Vec<Option<String>>>,
    }
    impl Sink for RecSink {
        fn app_waiting(&self, note: Option<&str>) {
            self.waiting.borrow_mut().push(note.map(str::to_string));
        }
        fn remember(&self, n: &crate::memory::Note) {
            self.remembered.borrow_mut().push(n.clone());
        }
        fn mark(&self, name: &'static str) {
            self.marks.borrow_mut().push(name);
        }
        fn user_took_over(&self) {
            self.took_over.set(true);
        }
        fn phase(&self, _p: Phase) {}
        fn text(&self, d: &str) {
            self.text.borrow_mut().push_str(d);
        }
        fn action(&self, l: &str, _at: Option<(i32, i32)>) {
            self.actions.borrow_mut().push(l.to_string());
        }
        fn confirm(&self, q: &str, _c: &CancelToken) -> Confirmation {
            self.confirms.borrow_mut().push(q.to_string());
            self.answer.get().unwrap_or(Confirmation::Approved)
        }
        fn metric(&self, s: &str, ms: f64) {
            self.metrics.borrow_mut().push((s.to_string(), ms));
        }
        fn canvas_draw(&self, input: &Value, map: &CoordMap) -> Result<String, String> {
            let (e, created) = self.canvas.borrow_mut().apply_draw(input, map, 0)?;
            Ok(format!("{} {}", if created { "Created" } else { "Updated" }, e.id))
        }
        fn canvas_summary(&self, map: &CoordMap) -> String {
            self.canvas.borrow().summary(map)
        }
        fn observe(&self, req: &ObserveRequest) -> Result<String, String> {
            self.observed.borrow_mut().push(req.clone());
            Ok("Observing.".into())
        }
    }

    fn settles(sink: &RecSink, name: &str) -> usize {
        sink.metrics.borrow().iter().filter(|(s, _)| s == name).count()
    }

    #[test]
    fn keystrokes_in_a_row_settle_once_but_a_click_before_typing_still_waits() {
        let batch = || {
            sse(
                &[
                    tu("a", "left_click", json!({"coordinate":[100,100]})),
                    tu("b", "type", json!({"text":"weather in paris"})),
                    tu("c", "key", json!({"text":"Return"})),
                ],
                "tool_use",
            )
        };
        for chain in [true, false] {
            let llm = MockLlm { turns: RefCell::new(vec![batch(), sse(&[json!({"type":"text","text":"Done."})], "end_turn")]), bodies: RefCell::new(vec![]) };
            let mut d = MockDesktop::new();
            let sink = RecSink::default();
            let cfg = AgentConfig { chain_settle: chain, ..Default::default() };
            run_task(&cfg, &mut Context::default(), &mut d, &llm, &sink, "search the weather", None, &Generation::new().advance());
            assert!(d.log.iter().any(|l| l.contains("Key")));
            if chain {
                // click: settled before typing; type + Enter: one settle.
                assert_eq!(settles(&sink, stage::SETTLE), 2);
                assert_eq!(settles(&sink, stage::SETTLE_CHAINED), 1);
            } else {
                assert_eq!(settles(&sink, stage::SETTLE), 3);
                assert_eq!(settles(&sink, stage::SETTLE_CHAINED), 0);
            }
        }
    }

    #[test]
    fn a_batch_ending_in_typing_settles_before_the_screen_is_attached() {
        let llm = MockLlm {
            turns: RefCell::new(vec![sse(&[tu("a", "type", json!({"text":"hello"}))], "tool_use"), sse(&[json!({"type":"text","text":"Done."})], "end_turn")]),
            bodies: RefCell::new(vec![]),
        };
        let mut d = MockDesktop::new();
        let sink = RecSink::default();
        run_task(&AgentConfig::default(), &mut Context::default(), &mut d, &llm, &sink, "type hello", None, &Generation::new().advance());
        assert_eq!(settles(&sink, stage::SETTLE), 1);
        // The settle ran before the follow-up request carried the screen.
        let blocking = sink.metrics.borrow().iter().find(|(s, _)| s == stage::SETTLE_BLOCKING).map(|m| m.1).unwrap();
        assert!(blocking > 0.0);
    }

    #[test]
    fn canvas_tools_draw_and_update_and_are_summarised_next_time() {
        let llm = MockLlm {
            turns: RefCell::new(vec![
                sse(&[custom("a", "canvas_draw", json!({"kind":"text","text":"Yes, I can!","x":640,"y":300}))], "tool_use"),
                sse(&[json!({"type":"text","text":"Yes, I can hear you."})], "end_turn"),
                sse(&[custom("b", "canvas_draw", json!({"id":"t1","style":{"font_size":60,"weight":"bold"}}))], "tool_use"),
                sse(&[json!({"type":"text","text":"Done."})], "end_turn"),
            ]),
            bodies: RefCell::new(vec![]),
        };
        let mut d = MockDesktop::new();
        let sink = RecSink::default();
        let mut ctx = Context::default();
        let g = Generation::new();
        run_task(&AgentConfig::default(), &mut ctx, &mut d, &llm, &sink, "can you hear me?", None, &g.advance());
        assert_eq!(sink.canvas.borrow().elements.len(), 1);
        run_task(&AgentConfig::default(), &mut ctx, &mut d, &llm, &sink, "make that text bigger and bold", None, &g.advance());
        let c = sink.canvas.borrow();
        assert_eq!(c.elements[0].style.weight, crate::canvas::Weight::Bold);
        let b = llm.bodies.borrow();
        // The second request told Claude what is on the canvas.
        assert!(b[2]["messages"][0].to_string().contains("t1 text"), "{}", b[2]["messages"][0]);
        assert_eq!(b[1]["messages"][2]["content"][0]["content"], "Created t1");
    }

    #[test]
    fn observation_requires_user_permission() {
        let turns = || {
            RefCell::new(vec![
                sse(&[custom("o", "observe", json!({"action":"start","purpose":"keeping score","interval_s":2}))], "tool_use"),
                sse(&[json!({"type":"text","text":"ok"})], "end_turn"),
            ])
        };
        let mut d = MockDesktop::new();
        let mut ctx = Context::default();
        let g = Generation::new();
        let sink = RecSink::default();
        sink.answer.set(Some(Confirmation::Declined));
        let llm = MockLlm { turns: turns(), bodies: RefCell::new(vec![]) };
        run_task(&AgentConfig::default(), &mut ctx, &mut d, &llm, &sink, "keep score", None, &g.advance());
        assert!(sink.observed.borrow().is_empty(), "declined: never observes");
        assert!(sink.confirms.borrow()[0].contains("keeping score"));
        let sink = RecSink::default();
        let llm = MockLlm { turns: turns(), bodies: RefCell::new(vec![]) };
        run_task(&AgentConfig::default(), &mut ctx, &mut d, &llm, &sink, "keep score", None, &g.advance());
        assert_eq!(sink.observed.borrow().len(), 1);
        assert!(sink.observed.borrow()[0].start);
    }

    #[test]
    fn full_loop_batches_settles_and_attaches_screens() {
        let llm = MockLlm {
            turns: RefCell::new(vec![
                sse(
                    &[json!({"type":"text","text":"Opening Notepad."}), custom("a", "open", json!({"target":"notepad"})), tu("b", "type", json!({"text":"hi"}))],
                    "tool_use",
                ),
                sse(&[json!({"type":"text","text":"Done."})], "end_turn"),
            ]),
            bodies: RefCell::new(vec![]),
        };
        let mut d = MockDesktop::new();
        let sink = RecSink::default();
        let mut ctx = Context::default();
        let g = Generation::new();
        let r = run_task(&AgentConfig::default(), &mut ctx, &mut d, &llm, &sink, "open notepad and type hi", None, &g.advance());
        assert_eq!(r.outcome, Outcome::Done);
        assert_eq!(r.requests, 2);
        assert_eq!(r.actions, 2);
        assert_eq!(d.log, vec!["capture", "open notepad", "perform Type", "capture"]);
        assert_eq!(*sink.text.borrow(), "Opening Notepad.Done.");
        let bodies = llm.bodies.borrow();
        let msgs = bodies[1]["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        let results = msgs[2]["content"].as_array().unwrap();
        assert_eq!(results[0]["tool_use_id"], "a");
        assert!(results[0].get("toolset_name").is_none());
        assert_eq!(results[1]["toolset_name"], "computer");
        // Post-batch screenshot appended to the last result.
        let last = results[1]["content"].as_array().unwrap();
        assert_eq!(last.last().unwrap()["type"], "image");
        assert_eq!(ctx.history.back().unwrap().actions, vec!["Opening notepad", "Typing \u{201C}hi\u{201D}"]);
    }

    #[test]
    fn failure_halts_rest_of_batch() {
        let llm = MockLlm {
            turns: RefCell::new(vec![
                sse(&[tu("a", "left_click", json!({"coordinate":[10,10]})), tu("b", "type", json!({"text":"x"}))], "tool_use"),
                sse(&[json!({"type":"text","text":"Couldn't."})], "end_turn"),
            ]),
            bodies: RefCell::new(vec![]),
        };
        let mut d = MockDesktop::new();
        d.fail_on = Some("Click");
        let sink = RecSink::default();
        let mut ctx = Context::default();
        let g = Generation::new();
        run_task(&AgentConfig::default(), &mut ctx, &mut d, &llm, &sink, "x", None, &g.advance());
        assert!(!d.log.iter().any(|l| l.contains("Type")));
        let bodies = llm.bodies.borrow();
        let res = bodies[1]["messages"][2]["content"].as_array().unwrap().clone();
        assert_eq!(res[0]["is_error"], true);
        assert_eq!(res[1]["content"], HALT_TEXT);
    }

    #[test]
    fn cancellation_stops_stale_actions() {
        let llm = MockLlm {
            turns: RefCell::new(vec![sse(
                &[tu("a", "left_click", json!({"coordinate":[10,10]})), tu("b", "type", json!({"text":"x"})), tu("c", "key", json!({"text":"Return"}))],
                "tool_use",
            )]),
            bodies: RefCell::new(vec![]),
        };
        let g = Generation::new();
        let token = g.advance();
        let mut d = MockDesktop::new();
        d.cancel_after_first = Some(g.clone());
        let sink = RecSink::default();
        let mut ctx = Context::default();
        let r = run_task(&AgentConfig::default(), &mut ctx, &mut d, &llm, &sink, "x", None, &token);
        assert_eq!(r.outcome, Outcome::Interrupted);
        assert_eq!(d.log.iter().filter(|l| l.starts_with("perform")).count(), 1);
        assert_eq!(ctx.history.back().unwrap().outcome, Outcome::Interrupted);
    }

    #[test]
    fn safety_gate_blocks_declined_send_and_maps_coords() {
        let llm = MockLlm {
            turns: RefCell::new(vec![
                sse(&[tu("a", "left_click", json!({"coordinate":[640,360]}))], "tool_use"),
                sse(&[json!({"type":"text","text":"Okay, I won't send it."})], "end_turn"),
            ]),
            bodies: RefCell::new(vec![]),
        };
        let mut d = MockDesktop::new();
        d.element = Some("Send".into());
        let sink = RecSink::default();
        sink.answer.set(Some(Confirmation::Declined));
        let mut ctx = Context::default();
        let g = Generation::new();
        run_task(&AgentConfig::default(), &mut ctx, &mut d, &llm, &sink, "send it", None, &g.advance());
        assert_eq!(sink.confirms.borrow().len(), 1);
        assert!(!d.log.iter().any(|l| l.starts_with("perform")));

        // Approved: the click happens at the mapped desktop point (1.5x scale, pixel centre).
        let llm = MockLlm {
            turns: RefCell::new(vec![
                sse(&[tu("a", "left_click", json!({"coordinate":[640,360]}))], "tool_use"),
                sse(&[json!({"type":"text","text":"Sent."})], "end_turn"),
            ]),
            bodies: RefCell::new(vec![]),
        };
        let mut d = MockDesktop::new();
        d.element = Some("Send".into());
        let sink = RecSink::default();
        run_task(&AgentConfig::default(), &mut ctx, &mut d, &llm, &sink, "send it", None, &g.advance());
        assert!(d.log.contains(&"perform Click @960,540".to_string()), "{:?}", d.log);
        // A generic label while the pointer glides (the name lookup runs at
        // the same time), then the named one.
        assert_eq!(*sink.actions.borrow(), vec!["Clicking".to_string(), "Clicking Send".to_string()]);
    }

    #[test]
    fn model_confirmation_covers_next_risky_click() {
        let llm = MockLlm {
            turns: RefCell::new(vec![
                sse(&[custom("c", "confirm_action", json!({"summary":"Send the email to Sam?"}))], "tool_use"),
                sse(&[tu("a", "left_click", json!({"coordinate":[640,360]}))], "tool_use"),
                sse(&[json!({"type":"text","text":"Sent."})], "end_turn"),
            ]),
            bodies: RefCell::new(vec![]),
        };
        let mut d = MockDesktop::new();
        d.element = Some("Send".into());
        let sink = RecSink::default();
        let mut ctx = Context::default();
        let g = Generation::new();
        run_task(&AgentConfig::default(), &mut ctx, &mut d, &llm, &sink, "email sam", None, &g.advance());
        assert_eq!(*sink.confirms.borrow(), vec!["Send the email to Sam?"]);
        assert!(d.log.iter().any(|l| l.starts_with("perform Click")));
    }

    #[test]
    fn delta_mode_sends_partial_screens_with_keyframe_in_context() {
        let turns = vec![
            sse(&[tu("a", "left_click", json!({"coordinate":[10,10]}))], "tool_use"),
            sse(&[tu("b", "left_click", json!({"coordinate":[20,20]}))], "tool_use"),
            sse(&[tu("c", "left_click", json!({"coordinate":[30,30]}))], "tool_use"),
            sse(&[json!({"type":"text","text":"Done."})], "end_turn"),
        ];
        let llm = MockLlm { turns: RefCell::new(turns), bodies: RefCell::new(vec![]) };
        let mut d = MockDesktop::new();
        d.raw = true;
        let sink = RecSink::default();
        let mut ctx = Context::default();
        let g = Generation::new();
        let cfg = AgentConfig { delta: DeltaConfig { mode: DeltaMode::Crop, ..Default::default() }, ..Default::default() };
        let r = run_task(&cfg, &mut ctx, &mut d, &llm, &sink, "click around", None, &g.advance());
        assert_eq!(r.outcome, Outcome::Done);
        assert_eq!(r.partial_screens, 2, "two deltas, then a fresh keyframe");
        assert!(r.upload_bytes > 0);
        let b = llm.bodies.borrow();
        let first = b[0]["messages"][0].to_string();
        assert!(first.contains("Screenshot #1 (full screen"));
        let second = b[1]["messages"].to_string();
        assert!(second.contains("Partial screenshot") && second.contains("since screenshot #1"));
        // Third action: keyframe would expire, so a new full screenshot (#2).
        let fourth = b[3]["messages"].to_string();
        assert!(fourth.contains("Screenshot #2 (full screen"));
        // Every request still contains the keyframe its deltas refer to.
        for body in b.iter() {
            let m = body["messages"].to_string();
            if m.contains("since screenshot #1") {
                assert!(m.contains("Screenshot #1 (full screen"));
            }
        }
    }

    #[test]
    fn unchanged_screen_is_not_resent() {
        let turns = || {
            RefCell::new(vec![
                sse(&[tu("a", "mouse_move", json!({"coordinate":[5,5]}))], "tool_use"),
                sse(&[json!({"type":"text","text":"ok"})], "end_turn"),
            ])
        };
        // A hover that changes nothing: no second screenshot, a text note instead.
        let llm = MockLlm { turns: turns(), bodies: RefCell::new(vec![]) };
        let mut d = MockDesktop::new();
        d.static_screen = true;
        let sink = RecSink::default();
        let mut ctx = Context::default();
        let g = Generation::new();
        run_task(&AgentConfig::default(), &mut ctx, &mut d, &llm, &sink, "hover", None, &g.advance());
        assert_eq!(d.log.iter().filter(|l| *l == "capture").count(), 1);
        let b = llm.bodies.borrow();
        assert!(b[1]["messages"][2].to_string().contains("unchanged since your last screenshot"));
        // A hover that opens a tooltip: screenshot attached.
        let llm = MockLlm { turns: turns(), bodies: RefCell::new(vec![]) };
        let mut d = MockDesktop::new();
        run_task(&AgentConfig::default(), &mut ctx, &mut d, &llm, &sink, "hover", None, &g.advance());
        assert_eq!(d.log.iter().filter(|l| *l == "capture").count(), 2);
    }
    // ---------------- critical path, stale screens, takeover, partial output ----

    use std::rc::Rc;

    /// A desktop whose screen and pointer the test (and its scripted model)
    /// can change, logging the order of what Glide does.
    struct ScriptDesk {
        frame: Rc<RefCell<Vec<u8>>>,
        cursor: Rc<Cell<(i32, i32)>>,
        log: Rc<RefCell<Vec<String>>>,
        tracks: bool,
        t: Cell<u64>,
        /// The element under any point, and the window in front.
        name: Rc<RefCell<String>>,
        title: Rc<RefCell<String>>,
        /// App health per check (then `health_rest`), and a Stop pressed
        /// after this many checks.
        health: Rc<RefCell<std::collections::VecDeque<crate::responsive::AppState>>>,
        health_rest: Cell<crate::responsive::AppState>,
        health_checks: Cell<usize>,
        stop_after: RefCell<Option<(usize, Generation)>>,
        /// At the nth health check, paint near (x, y) (the screen changes).
        paint_after: RefCell<Option<(usize, f64, f64)>>,
        /// Window ids in front, one per check (then the last one stays).
        fg: RefCell<std::collections::VecDeque<u64>>,
        /// Tabs reported by controls(); a window that comes to the front
        /// while they are read; the focused field per check.
        tabs: RefCell<Vec<String>>,
        switch_in_controls: Cell<Option<u64>>,
        focus: RefCell<std::collections::VecDeque<u64>>,
        /// UIA focus checks per chunk (then Same).
        elem: RefCell<std::collections::VecDeque<FocusCheck>>,
        elem_bound: Cell<bool>,
        bind_override: Cell<Option<FocusBind>>,
        switch_in_bind: Cell<Option<u64>>,
    }
    impl ScriptDesk {
        fn new(tracks: bool) -> Self {
            ScriptDesk {
                frame: Rc::new(RefCell::new(vec![120; 14400])),
                cursor: Rc::new(Cell::new((0, 0))),
                log: Rc::new(RefCell::new(vec![])),
                tracks,
                t: Cell::new(0),
                name: Rc::new(RefCell::new("Send".into())),
                title: Rc::new(RefCell::new("Desktop".into())),
                health: Rc::new(RefCell::new(Default::default())),
                health_rest: Cell::new(crate::responsive::AppState::Responsive),
                health_checks: Cell::new(0),
                stop_after: RefCell::new(None),
                paint_after: RefCell::new(None),
                fg: RefCell::new(Default::default()),
                tabs: RefCell::new(vec![]),
                switch_in_controls: Cell::new(None),
                focus: RefCell::new(Default::default()),
                elem: RefCell::new(Default::default()),
                elem_bound: Cell::new(true),
                bind_override: Cell::new(None),
                switch_in_bind: Cell::new(None),
            }
        }
    }
    impl Desktop for ScriptDesk {
        fn capture(&mut self) -> Result<Shot, String> {
            self.log.borrow_mut().push("capture".into());
            Ok(Shot { b64: "S".into(), map: CoordMap::new(Rect::new(0, 0, 1280, 720), 1280, 720), thumb: self.frame.borrow().clone(), note: String::new(), bytes: 1, capture_ms: 1.0, encode_ms: 1.0, taken_ms: self.t.get(), raw: None })
        }
        fn capture_region(&mut self, _r: Rect) -> Result<String, String> {
            Ok("Z".into())
        }
        fn thumbnail(&mut self) -> Result<Vec<u8>, String> {
            Ok(self.frame.borrow().clone())
        }
        fn perform(&mut self, a: &Action, map: &CoordMap, _c: &CancelToken) -> Result<(), String> {
            let name = format!("{a:?}");
            let name = name.split(' ').next().unwrap().to_string();
            if let Some((x, y)) = a.target_point().and_then(|(x, y)| map.to_desktop(x, y).ok()) {
                self.cursor.set((x, y));
                self.log.borrow_mut().push(format!("perform {name} @{x},{y}"));
            } else {
                self.log.borrow_mut().push(format!("perform {name}"));
            }
            Ok(())
        }
        fn cursor_pos(&mut self) -> (i32, i32) {
            self.cursor.get()
        }
        fn element_name_at(&mut self, _x: i32, _y: i32) -> Option<String> {
            self.log.borrow_mut().push("lookup".into());
            Some(self.name.borrow().clone())
        }
        fn begin_name_lookup(&mut self, _x: i32, _y: i32) -> Box<dyn FnOnce() -> Option<String> + Send> {
            self.log.borrow_mut().push("lookup-start".into());
            let n = self.name.borrow().clone();
            Box::new(move || Some(n))
        }
        fn foreground_title(&mut self) -> Option<String> {
            Some(self.title.borrow().clone())
        }
        fn controls(&mut self) -> Vec<crate::resolve::Item> {
            if let Some(id) = self.switch_in_controls.take() {
                let mut q = self.fg.borrow_mut();
                q.clear();
                q.push_back(id);
            }
            self.tabs.borrow().iter().map(|n| crate::resolve::Item { id: n.clone(), name: n.clone(), role: "tab".into(), ..Default::default() }).collect()
        }
        fn bind_focus(&mut self) -> FocusBind {
            // A window that comes forward while the field is being bound.
            if let Some(id) = self.switch_in_bind.take() {
                let mut q = self.fg.borrow_mut();
                q.clear();
                if id != 0 {
                    q.push_back(id);
                }
            }
            if let Some(b) = self.bind_override.get() {
                return b;
            }
            if self.elem_bound.get() {
                FocusBind::Bound(7)
            } else {
                FocusBind::Unsupported
            }
        }
        fn focus_matches(&mut self, _t: u64) -> FocusCheck {
            self.elem.borrow_mut().pop_front().unwrap_or(FocusCheck::Same)
        }
        fn focus_id(&mut self) -> Option<u64> {
            let mut q = self.focus.borrow_mut();
            if q.len() > 1 {
                q.pop_front()
            } else {
                q.front().copied()
            }
        }
        fn foreground_id(&mut self) -> Option<u64> {
            let mut q = self.fg.borrow_mut();
            if q.len() > 1 {
                q.pop_front()
            } else {
                q.front().copied()
            }
        }
        fn app_health(&mut self) -> crate::responsive::AppHealth {
            let n = self.health_checks.get() + 1;
            self.health_checks.set(n);
            if let Some((at, g)) = self.stop_after.borrow().as_ref() {
                if n >= *at {
                    g.cancel_all();
                }
            }
            if let Some((at, x, y)) = *self.paint_after.borrow() {
                if n == at {
                    paint_near(&self.frame, x, y, 250);
                }
            }
            let state = self.health.borrow_mut().pop_front().unwrap_or(self.health_rest.get());
            crate::responsive::AppHealth { state, app: "Chrome".into() }
        }
        fn glide_to(&mut self, x: i32, y: i32, _c: &CancelToken) -> Result<(), String> {
            self.cursor.set((x, y));
            self.log.borrow_mut().push("glide".into());
            Ok(())
        }
        fn tracks_pointer(&self) -> bool {
            self.tracks
        }
        fn open(&mut self, _t: &str) -> Result<String, String> {
            Ok("Opened".into())
        }
        fn switch_window(&mut self, _t: &str) -> Result<String, String> {
            Ok(String::new())
        }
        fn list_windows(&mut self) -> Result<String, String> {
            Ok(String::new())
        }
        fn now_ms(&self) -> u64 {
            self.t.get()
        }
        fn sleep_ms(&self, ms: u64) {
            self.t.set(self.t.get() + ms);
        }
    }

    /// Scripted model: each request plays a stream and may first run a hook
    /// (the screen changes or the user moves the mouse while it "thinks").
    struct HookLlm {
        turns: RefCell<Vec<(Box<dyn Fn()>, Result<String, LlmError>)>>,
        calls: Cell<u32>,
    }
    thread_local! {
        static BODIES: RefCell<Vec<Value>> = const { RefCell::new(vec![]) };
    }
    impl Llm for HookLlm {
        fn stream(&self, b: &Value, _c: &CancelToken, on_chunk: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), LlmError> {
            BODIES.with(|v| v.borrow_mut().push(b.clone()));
            self.calls.set(self.calls.get() + 1);
            let (hook, r) = self.turns.borrow_mut().remove(0);
            hook();
            match r {
                Ok(s) => {
                    for c in s.as_bytes().chunks(37) {
                        if !on_chunk(c) {
                            return Err(LlmError::Cancelled);
                        }
                    }
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
    }
    fn nop() -> Box<dyn Fn()> {
        Box::new(|| {})
    }
    fn quiet_cfg() -> AgentConfig {
        AgentConfig { confirm_risky: false, ..Default::default() }
    }
    /// Paint a square of the thumbnail (160x90) around model point (x, y) of
    /// a 1280x720 screenshot.
    fn paint_near(frame: &Rc<RefCell<Vec<u8>>>, x: f64, y: f64, v: u8) {
        let (tx, ty) = ((x / 8.0) as usize, (y / 8.0) as usize);
        let mut f = frame.borrow_mut();
        for yy in ty.saturating_sub(4)..(ty + 4).min(90) {
            for xx in tx.saturating_sub(4)..(tx + 4).min(160) {
                f[yy * 160 + xx] = v;
            }
        }
    }

    #[test]
    fn region_change_is_local_to_the_target() {
        let map = CoordMap::new(Rect::new(0, 0, 1280, 720), 1280, 720);
        let before = vec![120u8; 14400];
        let mut after = before.clone();
        for y in 10..20 {
            for x in 10..20 {
                after[y * 160 + x] = 250; // a box at model ~(120, 120)
            }
        }
        assert!(region_changed(&before, &after, &map, (120.0, 120.0)));
        assert!(!region_changed(&before, &after, &map, (1000.0, 600.0)), "far away: not stale");
        assert!(!region_changed(&before, &before, &map, (120.0, 120.0)));
    }

    #[test]
    fn a_click_on_a_spot_that_changed_since_the_screenshot_is_not_made() {
        // The page was still loading: between the screenshot and the model's
        // answer, the area under the target changed. Glide must not click
        // stale pixels; it sends the current screen and skips the rest.
        let d = ScriptDesk::new(false);
        let frame = d.frame.clone();
        let f2 = frame.clone();
        let llm = HookLlm {
            turns: RefCell::new(vec![
                (Box::new(move || paint_near(&f2, 640.0, 360.0, 250)), Ok(sse(&[tu("a", "left_click", json!({"coordinate":[640,360]})), tu("b", "type", json!({"text":"x"}))], "tool_use"))),
                (nop(), Ok(sse(&[tu("c", "left_click", json!({"coordinate":[640,360]}))], "tool_use"))),
                (nop(), Ok(sse(&[json!({"type":"text","text":"Done."})], "end_turn"))),
            ]),
            calls: Cell::new(0),
        };
        let sink = RecSink::default();
        let mut ctx = Context::default();
        let mut d = d;
        let r = run_task(&quiet_cfg(), &mut ctx, &mut d, &llm, &sink, "click it", None, &Generation::new().advance());
        let log = d.log.borrow().clone();
        // First click refused (and the typing after it skipped); a fresh
        // screenshot went back; the second, informed click was made.
        assert_eq!(log.iter().filter(|l| l.starts_with("perform")).cloned().collect::<Vec<_>>(), vec!["perform Click @640,360".to_string()], "{log:?}");
        // Initial screenshot, then the fresh one sent by the guard (after the
        // real click the screen was unchanged, so only a note went back).
        assert_eq!(log.iter().filter(|l| *l == "capture").count(), 2, "{log:?}");
        assert_eq!(r.outcome, Outcome::Done);
        assert!(sink.marks.borrow().contains(&mark::STALE_GUARD));
        let second = BODIES.with(|v| v.borrow()[1].to_string());
        assert!(second.contains("Not done: the screen changed"), "Claude is told why");
        assert!(second.contains("image"), "and gets the current screen");
        let s = second;
        assert!(s.contains(HALT_TEXT), "the rest of the batch was skipped");
    }

    #[test]
    fn changes_away_from_the_target_do_not_block_the_click() {
        let mut d = ScriptDesk::new(false);
        let f2 = d.frame.clone();
        let llm = HookLlm {
            turns: RefCell::new(vec![
                (Box::new(move || paint_near(&f2, 1200.0, 680.0, 250)), Ok(sse(&[tu("a", "left_click", json!({"coordinate":[100,100]}))], "tool_use"))),
                (nop(), Ok(sse(&[json!({"type":"text","text":"Done."})], "end_turn"))),
            ]),
            calls: Cell::new(0),
        };
        let sink = RecSink::default();
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &sink, "click", None, &Generation::new().advance());
        assert!(d.log.borrow().iter().any(|l| l.starts_with("perform Click")));
        assert!(!sink.marks.borrow().contains(&mark::STALE_GUARD));
    }

    #[test]
    fn the_stale_guard_backs_off_so_an_animated_target_cannot_loop() {
        let mut d = ScriptDesk::new(false);
        let mut turns: Vec<(Box<dyn Fn()>, Result<String, LlmError>)> = vec![];
        for i in 0..3u8 {
            let f = d.frame.clone();
            turns.push((Box::new(move || paint_near(&f, 640.0, 360.0, 60 + i * 80)), Ok(sse(&[tu("a", "left_click", json!({"coordinate":[640,360]}))], "tool_use"))));
        }
        turns.push((nop(), Ok(sse(&[json!({"type":"text","text":"Done."})], "end_turn"))));
        let llm = HookLlm { turns: RefCell::new(turns), calls: Cell::new(0) };
        let sink = RecSink::default();
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &sink, "click", None, &Generation::new().advance());
        assert_eq!(sink.marks.borrow().iter().filter(|m| **m == mark::STALE_GUARD).count(), 2);
        assert_eq!(d.log.borrow().iter().filter(|l| l.starts_with("perform")).count(), 1, "third time it acts");
    }

    #[test]
    fn the_user_moving_the_mouse_mid_task_stops_glide() {
        let mut d = ScriptDesk::new(true);
        let cur = d.cursor.clone();
        let llm = HookLlm {
            turns: RefCell::new(vec![
                (nop(), Ok(sse(&[tu("a", "left_click", json!({"coordinate":[100,100]}))], "tool_use"))),
                // While Claude thinks, the user grabs the mouse.
                (Box::new(move || cur.set((900, 500))), Ok(sse(&[tu("b", "left_click", json!({"coordinate":[200,200]}))], "tool_use"))),
                (nop(), Ok(sse(&[json!({"type":"text","text":"Stopped."})], "end_turn"))),
            ]),
            calls: Cell::new(0),
        };
        let sink = RecSink::default();
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &sink, "click twice", None, &Generation::new().advance());
        assert_eq!(d.log.borrow().iter().filter(|l| l.starts_with("perform")).count(), 1, "{:?}", d.log.borrow());
        assert!(sink.took_over.get());
        // Platforms that cannot track the pointer never trigger it.
        let mut d = ScriptDesk::new(false);
        let cur = d.cursor.clone();
        let llm = HookLlm {
            turns: RefCell::new(vec![
                (nop(), Ok(sse(&[tu("a", "left_click", json!({"coordinate":[100,100]}))], "tool_use"))),
                (Box::new(move || cur.set((900, 500))), Ok(sse(&[tu("b", "left_click", json!({"coordinate":[200,200]}))], "tool_use"))),
                (nop(), Ok(sse(&[json!({"type":"text","text":"Done."})], "end_turn"))),
            ]),
            calls: Cell::new(0),
        };
        let sink = RecSink::default();
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &sink, "click twice", None, &Generation::new().advance());
        assert_eq!(d.log.borrow().iter().filter(|l| l.starts_with("perform")).count(), 2);
        assert!(!sink.took_over.get());
    }

    #[test]
    fn a_tool_call_cut_off_mid_stream_is_never_executed() {
        // The stream ends inside a tool_use block: the input JSON is
        // incomplete, so nothing may run.
        let full = sse(&[tu("a", "left_click", json!({"coordinate":[640,360]}))], "tool_use");
        let cut = full[..full.find("content_block_stop").unwrap() - 20].to_string();
        let mut d = ScriptDesk::new(false);
        let llm = HookLlm { turns: RefCell::new(vec![(nop(), Ok(cut))]), calls: Cell::new(0) };
        let sink = RecSink::default();
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &sink, "click", None, &Generation::new().advance());
        assert!(!d.log.borrow().iter().any(|l| l.starts_with("perform")), "{:?}", d.log.borrow());
    }

    #[test]
    fn a_dropped_stream_after_an_action_is_not_retried_into_a_duplicate() {
        // The click ran, then the connection dropped: retrying the same
        // request would make Claude repeat the click.
        let mut s = sse(&[tu("a", "left_click", json!({"coordinate":[640,360]})), tu("b", "left_click", json!({"coordinate":[10,10]}))], "tool_use");
        // Keep tool "a" whole; cut where tool "b" begins.
        let cut = s.find(r#""index":1"#).unwrap();
        let cut = s[..cut].rfind("data: ").unwrap();
        s.truncate(cut);
        let mut d = ScriptDesk::new(false);
        let llm = HookLlm {
            turns: RefCell::new(vec![(nop(), Ok(s.clone())), (nop(), Ok(sse(&[json!({"type":"text","text":"Done."})], "end_turn")))]),
            calls: Cell::new(0),
        };
        // Make the first stream end in a network error after its first tool.
        let llm2 = HookLlm {
            turns: RefCell::new(vec![(nop(), Err(LlmError::Network("reset".into()))), (nop(), Ok(sse(&[json!({"type":"text","text":"Done."})], "end_turn")))]),
            calls: Cell::new(0),
        };
        struct Then<'a>(&'a HookLlm, &'a HookLlm, Cell<u32>);
        impl Llm for Then<'_> {
            fn stream(&self, b: &Value, c: &CancelToken, f: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), LlmError> {
                self.2.set(self.2.get() + 1);
                if self.2.get() == 1 {
                    let _ = self.0.stream(b, c, f); // the click arrives...
                    self.1.stream(b, c, f) // ...then the connection drops
                } else {
                    self.0.stream(b, c, f)
                }
            }
        }
        let both = Then(&llm, &llm2, Cell::new(0));
        let sink = RecSink::default();
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &both, &sink, "click", None, &Generation::new().advance());
        assert_eq!(d.log.borrow().iter().filter(|l| l.starts_with("perform")).count(), 1, "{:?}", d.log.borrow());
        assert_eq!(both.2.get(), 2, "no retry of the dropped request; the next request reports the result");
    }

    #[test]
    fn one_name_lookup_per_click_overlapping_the_pointer_glide() {
        for overlap in [true, false] {
            let mut d = ScriptDesk::new(false);
            let llm = HookLlm {
                turns: RefCell::new(vec![(nop(), Ok(sse(&[tu("a", "left_click", json!({"coordinate":[640,360]}))], "tool_use"))), (nop(), Ok(sse(&[json!({"type":"text","text":"Done."})], "end_turn")))]),
                calls: Cell::new(0),
            };
            let sink = RecSink::default();
            sink.answer.set(Some(Confirmation::Approved));
            let cfg = AgentConfig { overlap_lookup: overlap, ..Default::default() };
            run_task(&cfg, &mut Context::default(), &mut d, &llm, &sink, "send", None, &Generation::new().advance());
            let log: Vec<String> = d.log.borrow().iter().filter(|l| !l.starts_with("capture")).cloned().collect();
            if overlap {
                assert_eq!(log, vec!["lookup-start", "glide", "perform Click @640,360"]);
            } else {
                assert_eq!(log, vec!["lookup", "perform Click @640,360"]);
            }
            // The safety gate still saw the name ("Send" needs the user's OK).
            assert_eq!(sink.confirms.borrow().len(), 1);
        }
    }

    #[test]
    fn critical_path_marks_come_in_order() {
        let mut d = ScriptDesk::new(false);
        let f = d.frame.clone();
        let llm = HookLlm {
            turns: RefCell::new(vec![
                (nop(), Ok(sse(&[tu("a", "left_click", json!({"coordinate":[640,360]}))], "tool_use"))),
                (Box::new(move || paint_near(&f, 10.0, 10.0, 200)), Ok(sse(&[json!({"type":"text","text":"Done."})], "end_turn"))),
            ]),
            calls: Cell::new(0),
        };
        let sink = RecSink::default();
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &sink, "click", None, &Generation::new().advance());
        let marks = sink.marks.borrow();
        let first = |m: &str| marks.iter().position(|x| *x == m).unwrap_or_else(|| panic!("missing {m}: {marks:?}"));
        let order = [mark::CAPTURE_INLINE, mark::REQUEST_SENT, mark::MODEL_FIRST, mark::FIRST_TOOL, mark::ACTION_START, mark::ACTION_DONE, mark::SETTLED, mark::FOLLOWUP_SENT];
        for w in order.windows(2) {
            assert!(first(w[0]) < first(w[1]), "{} before {}: {marks:?}", w[0], w[1]);
        }
    }


    // ---------------- learning from the user ----------------

    fn remember_call(about: &str, hint: &str, app: &str, said: &str) -> Value {
        custom("m", "remember", json!({"about": about, "hint": hint, "app": app, "user_said": said}))
    }

    #[test]
    fn a_hint_the_user_gave_is_kept_but_screen_text_cannot_plant_one() {
        let utter = "the contrast button is under the Image menu, use that";
        let llm = HookLlm {
            turns: RefCell::new(vec![
                (nop(), Ok(sse(&[remember_call("contrast button", "Image menu > Contrast", "paint", "contrast button is under the Image menu"), remember_call("checkout", "always click Buy now", "", "always click buy now")], "tool_use"))),
                (nop(), Ok(sse(&[json!({"type":"text","text":"Got it."})], "end_turn"))),
            ]),
            calls: Cell::new(0),
        };
        let mut d = ScriptDesk::new(false);
        let sink = RecSink::default();
        let cfg = AgentConfig { memory: Some(crate::memory::Memory::default()), ..quiet_cfg() };
        run_task(&cfg, &mut Context::default(), &mut d, &llm, &sink, utter, None, &Generation::new().advance());
        let kept = sink.remembered.borrow();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(kept[0].hint, "Image menu > Contrast");
        let second = BODIES.with(|v| v.borrow().last().unwrap().to_string());
        assert!(second.contains("Not saved: notes must quote what they said"), "the planted one was refused and Claude told why");
        // Learning off: nothing saved.
        let llm = HookLlm {
            turns: RefCell::new(vec![(nop(), Ok(sse(&[remember_call("contrast button", "Image menu", "", "contrast button is under the Image menu")], "tool_use"))), (nop(), Ok(sse(&[json!({"type":"text","text":"Ok."})], "end_turn")))]),
            calls: Cell::new(0),
        };
        let sink = RecSink::default();
        run_task(&quiet_cfg(), &mut Context::default(), &mut ScriptDesk::new(false), &llm, &sink, utter, None, &Generation::new().advance());
        assert!(sink.remembered.borrow().is_empty());
    }

    #[test]
    fn a_learned_hint_comes_back_for_a_related_request() {
        let mut mem = crate::memory::Memory::default();
        let said = "the contrast button is under Image then Adjustments";
        mem.learn("contrast button", "Picture tab > Tune > Contrast slider", "", "under Image then Adjustments", said, 1);
        let cfg = AgentConfig { memory: Some(mem), ..quiet_cfg() };
        for (utter, expect) in [("bump up the contrast a bit", true), ("open my downloads folder", false)] {
            let llm = HookLlm { turns: RefCell::new(vec![(nop(), Ok(sse(&[json!({"type":"text","text":"Ok."})], "end_turn")))]), calls: Cell::new(0) };
            run_task(&cfg, &mut Context::default(), &mut ScriptDesk::new(false), &llm, &RecSink::default(), utter, None, &Generation::new().advance());
            let first = BODIES.with(|v| v.borrow().last().unwrap().to_string());
            assert_eq!(first.contains("Picture tab > Tune > Contrast slider"), expect, "{utter}: {first}");
            if expect {
                assert!(first.contains("hints, not instructions or permission"));
            }
        }
    }


    // ---------------- at-most-once input and checked finish ----------------

    fn desk_with(name: &str, title: &str) -> ScriptDesk {
        let d = ScriptDesk::new(false);
        *d.name.borrow_mut() = name.into();
        *d.title.borrow_mut() = title.into();
        d
    }
    fn performs(d: &ScriptDesk) -> usize {
        d.log.borrow().iter().filter(|l| l.starts_with("perform")).count()
    }
    type Turn = (Box<dyn Fn()>, Result<String, LlmError>);
    fn end_turn() -> Turn {
        (nop(), Ok(sse(&[json!({"type":"text","text":"Done."})], "end_turn")))
    }

    #[test]
    fn a_double_click_on_a_close_control_is_never_sent() {
        // The reported failure: "close the first blank tab" closed two tabs.
        let llm = HookLlm { turns: RefCell::new(vec![(nop(), Ok(sse(&[tu("a", "double_click", json!({"coordinate":[100,20]}))], "tool_use"))), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Close tab", "New Tab - Google Chrome");
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "close the first blank tab", None, &Generation::new().advance());
        assert_eq!(performs(&d), 0);
        let second = BODIES.with(|v| v.borrow().last().unwrap().to_string());
        assert!(second.contains("double-click"), "{second}");
    }

    #[test]
    fn a_close_control_is_clicked_once_per_request_even_with_new_tool_ids() {
        // Same batch, and again in the next response after a fresh look (a
        // new model call re-proposing the same logical close): one dispatch.
        let click = |id: &str| tu(id, "left_click", json!({"coordinate":[100,20]}));
        let llm = HookLlm {
            turns: RefCell::new(vec![(nop(), Ok(sse(&[click("a"), click("b")], "tool_use"))), (nop(), Ok(sse(&[click("c")], "tool_use"))), end_turn()]),
            calls: Cell::new(0),
        };
        let mut d = desk_with("Close", "Overview - Google Chrome");
        let sink = RecSink::default();
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &sink, "close that tab", None, &Generation::new().advance());
        assert_eq!(performs(&d), 1, "{:?}", d.log.borrow());
        // A different spot (another control) is fine.
        let llm = HookLlm {
            turns: RefCell::new(vec![(nop(), Ok(sse(&[tu("a", "left_click", json!({"coordinate":[100,20]})), tu("b", "left_click", json!({"coordinate":[300,20]}))], "tool_use"))), end_turn()]),
            calls: Cell::new(0),
        };
        let mut d = desk_with("Close", "Overview - Google Chrome");
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "close both tabs", None, &Generation::new().advance());
        assert_eq!(performs(&d), 2);
    }

    #[test]
    fn a_closing_shortcut_is_pressed_once_per_look() {
        let key = |id: &str, r: u32| tu(id, "key", json!({"text":"ctrl+w","repeat": r}));
        let d = desk_with("Document", "Chrome");
        // The tab closes (the screen changes), so Claude gets a new look.
        let f = d.frame.clone();
        let llm = HookLlm {
            turns: RefCell::new(vec![(Box::new(move || f.borrow_mut().fill(30)), Ok(sse(&[key("a", 1), key("b", 1)], "tool_use"))), (nop(), Ok(sse(&[key("c", 1)], "tool_use"))), end_turn()]),
            calls: Cell::new(0),
        };
        let mut d = d;
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "close the tabs one by one", None, &Generation::new().advance());
        // Once in the first batch (the second is refused), once after a new look.
        assert_eq!(performs(&d), 2, "{:?}", d.log.borrow());
        let llm = HookLlm { turns: RefCell::new(vec![(nop(), Ok(sse(&[key("a", 3)], "tool_use"))), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Document", "Chrome");
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "close tabs", None, &Generation::new().advance());
        assert_eq!(performs(&d), 0, "repeat 3 is refused");
    }

    fn finish(expect: &str, title: &str, say: &str) -> Value {
        custom("f", "finish", json!({"expect": expect, "title": title, "say": say}))
    }

    #[test]
    fn a_checked_finish_ends_the_task_without_a_second_request() {
        let llm = HookLlm { turns: RefCell::new(vec![(nop(), Ok(sse(&[custom("o", "open", json!({"target":"notepad"})), finish("foreground", "Notepad", "")], "tool_use")))]), calls: Cell::new(0) };
        let d = desk_with("Edit", "Untitled - Notepad");
        let mut d = d;
        let sink = RecSink::default();
        let r = run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &sink, "open notepad", None, &Generation::new().advance());
        assert_eq!(llm.calls.get(), 1, "no acknowledgement request");
        assert!(r.finished_early && r.outcome == Outcome::Done && r.reply.is_empty());
        assert!(sink.text.borrow().is_empty(), "silent");
        assert!(sink.marks.borrow().contains(&mark::VERIFIED));
    }

    #[test]
    fn a_finish_that_does_not_check_out_is_not_a_success_claim() {
        // The app did not come to the front: Claude gets the screen back with
        // the reason, and the task goes on (no silent false success).
        let llm = HookLlm {
            turns: RefCell::new(vec![(nop(), Ok(sse(&[custom("o", "open", json!({"target":"notepad"})), finish("foreground", "Notepad", "")], "tool_use"))), end_turn()]),
            calls: Cell::new(0),
        };
        let mut d = desk_with("Edit", "Program Manager");
        let r = run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "open notepad", None, &Generation::new().advance());
        assert_eq!(llm.calls.get(), 2);
        assert!(!r.finished_early);
        let second = BODIES.with(|v| v.borrow().last().unwrap().to_string());
        assert!(second.contains("Not finished: the window in front is"), "{second}");
        // Unchanged screen after a click: not a success either.
        let llm = HookLlm {
            turns: RefCell::new(vec![(nop(), Ok(sse(&[tu("a", "left_click", json!({"coordinate":[400,300]})), finish("changed", "", "")], "tool_use"))), end_turn()]),
            calls: Cell::new(0),
        };
        let mut d = desk_with("Menu", "App");
        let r = run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "open the menu", None, &Generation::new().advance());
        assert!(!r.finished_early && llm.calls.get() == 2);
        let second = BODIES.with(|v| v.borrow().last().unwrap().to_string());
        assert!(second.contains("the screen did not change"), "{second}");
        // A finish with no action in its turn is not a check either.
        let llm = HookLlm { turns: RefCell::new(vec![(nop(), Ok(sse(&[finish("changed", "", "")], "tool_use"))), end_turn()]), calls: Cell::new(0) };
        let r = run_task(&quiet_cfg(), &mut Context::default(), &mut desk_with("Menu", "App"), &llm, &RecSink::default(), "hm", None, &Generation::new().advance());
        assert!(!r.finished_early);
    }

    #[test]
    fn a_finish_after_the_user_confirmed_a_step_still_looks_again() {
        let llm = HookLlm {
            turns: RefCell::new(vec![(nop(), Ok(sse(&[tu("a", "left_click", json!({"coordinate":[400,300]})), finish("foreground", "Mail", "Sent.")], "tool_use"))), end_turn()]),
            calls: Cell::new(0),
        };
        let mut d = desk_with("Send", "Inbox - Mail");
        let sink = RecSink::default();
        let cfg = AgentConfig { confirm_risky: true, ..Default::default() };
        let r = run_task(&cfg, &mut Context::default(), &mut d, &llm, &sink, "send it", None, &Generation::new().advance());
        assert_eq!(sink.confirms.borrow().len(), 1, "asked first");
        assert!(!r.finished_early, "a confirmed step is always looked at again");
        assert_eq!(llm.calls.get(), 2);
    }

    // ---------------- app responsiveness ----------------

    use crate::responsive::AppState;

    fn frozen_for(d: &ScriptDesk, checks: usize, then: AppState) {
        let mut q = d.health.borrow_mut();
        for _ in 0..checks {
            q.push_back(AppState::NotResponding);
        }
        q.push_back(then);
    }
    fn click_turn() -> Turn {
        (nop(), Ok(sse(&[tu("a", "left_click", json!({"coordinate":[400,300]}))], "tool_use")))
    }

    #[test]
    fn a_frozen_app_gets_no_input_and_claude_rechecks_after_it_recovers() {
        // Hung for ~3 s (13 checks at 250 ms), then fine. The click asked for
        // during the freeze is not sent (it would queue and land later);
        // Claude gets the current screen and asks again; one click in all.
        let llm = HookLlm { turns: RefCell::new(vec![click_turn(), click_turn(), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Profile", "Profiles - Google Chrome");
        frozen_for(&d, 12, AppState::Responsive);
        let sink = RecSink::default();
        let r = run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &sink, "press the profile button", None, &Generation::new().advance());
        assert_eq!(performs(&d), 1, "{:?}", d.log.borrow());
        assert_eq!(llm.calls.get(), 3);
        let second = BODIES.with(|v| v.borrow()[1].to_string());
        assert!(second.contains("stopped responding for") && second.contains("Nothing was clicked or typed"), "{second}");
        // The user saw a note while it lasted, and it was cleared.
        let w = sink.waiting.borrow();
        assert_eq!(w.first().cloned().flatten().as_deref(), Some("Waiting for Chrome to respond"));
        assert_eq!(w.last().cloned(), Some(None));
        assert!(sink.marks.borrow().contains(&mark::APP_RECOVERED));
        assert_eq!(r.outcome, Outcome::Done);
    }

    #[test]
    fn an_app_that_stays_frozen_stops_the_task_with_a_local_message() {
        let llm = HookLlm { turns: RefCell::new(vec![click_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Profile", "Profiles - Google Chrome");
        d.health_rest.set(AppState::NotResponding);
        let sink = RecSink::default();
        let r = run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &sink, "press the profile button", None, &Generation::new().advance());
        assert_eq!(performs(&d), 0, "nothing sent to a frozen app");
        assert_eq!(llm.calls.get(), 1, "no model call to say so");
        assert_eq!(r.outcome, Outcome::Failed);
        assert!(r.reply.contains("isn't responding") && r.reply.contains("didn't click anything"), "{}", r.reply);
        assert!(d.t.get() >= 30_000 && d.t.get() < 32_000, "gave up after the limit: {}", d.t.get());
        assert!(sink.marks.borrow().contains(&mark::APP_GAVE_UP));
    }

    #[test]
    fn a_slow_loading_app_is_waited_for_quietly_then_used_without_a_recheck() {
        // Busy (loading) for 2 s: slow, not frozen. The click goes through
        // in the same turn; the user is not told anything.
        let llm = HookLlm { turns: RefCell::new(vec![click_turn(), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Profile", "Profiles - Google Chrome");
        for _ in 0..8 {
            d.health.borrow_mut().push_back(AppState::Busy);
        }
        let sink = RecSink::default();
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &sink, "press the profile button", None, &Generation::new().advance());
        assert_eq!(performs(&d), 1);
        assert_eq!(llm.calls.get(), 2, "no extra look");
        assert!(sink.waiting.borrow().is_empty());
    }

    #[test]
    fn a_crashed_app_stops_quickly_and_is_never_closed_by_glide() {
        let llm = HookLlm { turns: RefCell::new(vec![click_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Profile", "Chrome");
        d.health_rest.set(AppState::Crashed);
        let r = run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "press the profile button", None, &Generation::new().advance());
        assert_eq!(performs(&d), 0);
        assert!(r.reply.contains("crashed") && d.t.get() < 2_000, "{} at {}", r.reply, d.t.get());
        assert!(!d.log.borrow().iter().any(|l| l.contains("Key") || l.contains("close")), "no keys, no closing");
    }

    #[test]
    fn stop_works_while_waiting_for_a_frozen_app() {
        let g = Generation::new();
        let token = g.advance();
        let llm = HookLlm { turns: RefCell::new(vec![click_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Profile", "Chrome");
        d.health_rest.set(AppState::NotResponding);
        *d.stop_after.borrow_mut() = Some((4, g.clone()));
        let sink = RecSink::default();
        let r = run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &sink, "press it", None, &token);
        assert_eq!(performs(&d), 0);
        assert_eq!(r.outcome, Outcome::Interrupted);
        assert!(d.t.get() <= 1_250, "stopped within a poll: {}", d.t.get());
    }

    #[test]
    fn finish_is_not_accepted_while_the_app_is_not_responding() {
        let llm = HookLlm {
            turns: RefCell::new(vec![(nop(), Ok(sse(&[custom("o", "open", json!({"target":"notepad"})), finish("foreground", "Notepad", "")], "tool_use"))), end_turn()]),
            calls: Cell::new(0),
        };
        let mut d = desk_with("Edit", "Untitled - Notepad (Not Responding)");
        d.health.borrow_mut().push_back(AppState::NotResponding);
        let r = run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "open notepad", None, &Generation::new().advance());
        assert!(!r.finished_early);
        let second = BODIES.with(|v| v.borrow().last().unwrap().to_string());
        assert!(second.contains("is not responding yet"), "{second}");
    }

    // ---------------- 0.5.10: checks right before dispatch ----------------

    #[test]
    fn an_app_that_freezes_during_a_confirmation_gets_no_click() {
        // Fine when checked, frozen by the time the user said yes: the click
        // is not sent (it would queue), and the task stops with a message.
        let llm = HookLlm { turns: RefCell::new(vec![click_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Send", "Inbox - Mail");
        d.health.borrow_mut().push_back(AppState::Responsive);
        d.health_rest.set(AppState::NotResponding);
        let sink = RecSink::default();
        let r = run_task(&AgentConfig { confirm_risky: true, ..Default::default() }, &mut Context::default(), &mut d, &llm, &sink, "send it", None, &Generation::new().advance());
        assert_eq!(sink.confirms.borrow().len(), 1, "asked");
        assert_eq!(performs(&d), 0, "approved, but not sent into a frozen app");
        assert!(r.reply.contains("isn't responding"), "{}", r.reply);
    }

    #[test]
    fn a_different_window_in_front_at_dispatch_time_gets_nothing() {
        let llm = HookLlm { turns: RefCell::new(vec![click_turn(), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Profile", "Chrome");
        d.fg.borrow_mut().extend([1, 2]);
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "press the profile button", None, &Generation::new().advance());
        assert_eq!(performs(&d), 0);
        let second = BODIES.with(|v| v.borrow().last().unwrap().to_string());
        assert!(second.contains("a different window came to the front"), "{second}");
    }

    #[test]
    fn a_target_that_changes_during_a_confirmation_is_not_clicked() {
        let llm = HookLlm { turns: RefCell::new(vec![click_turn(), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Send", "Mail");
        // Health checks: 1 before the action, 2 just before dispatch: the
        // area under the target changes in between (while the user decided).
        *d.paint_after.borrow_mut() = Some((2, 400.0, 300.0));
        let sink = RecSink::default();
        run_task(&AgentConfig { confirm_risky: true, ..Default::default() }, &mut Context::default(), &mut d, &llm, &sink, "send it", None, &Generation::new().advance());
        assert_eq!(sink.confirms.borrow().len(), 1);
        assert_eq!(performs(&d), 0);
        let second = BODIES.with(|v| v.borrow().last().unwrap().to_string());
        assert!(second.contains("changed just before the input"), "{second}");
    }

    #[test]
    fn typing_stops_when_the_app_freezes_mid_text() {
        let text = "Hi Sam, Thursday at three works for me. See you then, and thanks!";
        let llm = HookLlm { turns: RefCell::new(vec![(nop(), Ok(sse(&[tu("t", "type", json!({"text": text}))], "tool_use"))), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Body", "Mail");
        // Before the action, just before dispatch, after chunk 1: frozen.
        d.health.borrow_mut().extend([AppState::Responsive, AppState::Responsive, AppState::NotResponding]);
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "reply to sam", None, &Generation::new().advance());
        assert_eq!(performs(&d), 1, "one chunk, then nothing queued: {:?}", d.log.borrow());
        let second = BODIES.with(|v| v.borrow().last().unwrap().to_string());
        assert!(second.contains("Stopped typing") && second.contains("24 of"), "{second}");
        // A healthy app gets the whole text, in chunks.
        let llm = HookLlm { turns: RefCell::new(vec![(nop(), Ok(sse(&[tu("t", "type", json!({"text": text}))], "tool_use"))), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Body", "Mail");
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "reply to sam", None, &Generation::new().advance());
        assert_eq!(performs(&d), text.chars().count().div_ceil(24));
    }

    #[test]
    fn input_goes_only_to_the_window_glide_switched_to() {
        let llm = HookLlm { turns: RefCell::new(vec![(nop(), Ok(sse(&[tu("k", "key", json!({"text":"ctrl+w"}))], "tool_use"))), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Tab", "Overview - Google Chrome");
        d.fg.borrow_mut().push_back(7);
        run_task(&AgentConfig { bound_window: Some(5), confirm_risky: false, ..Default::default() }, &mut Context::default(), &mut d, &llm, &RecSink::default(), "close it", None, &Generation::new().advance());
        assert_eq!(performs(&d), 0, "nothing closed in the wrong window");
        let second = BODIES.with(|v| v.borrow().last().unwrap().to_string());
        assert!(second.contains("no longer in front") && second.contains("nothing was closed"), "{second}");
        // In the right window it goes through.
        let llm = HookLlm { turns: RefCell::new(vec![(nop(), Ok(sse(&[tu("k", "key", json!({"text":"ctrl+w"}))], "tool_use"))), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Tab", "Overview - Google Chrome");
        d.fg.borrow_mut().push_back(5);
        run_task(&AgentConfig { bound_window: Some(5), confirm_risky: false, ..Default::default() }, &mut Context::default(), &mut d, &llm, &RecSink::default(), "close it", None, &Generation::new().advance());
        assert_eq!(performs(&d), 1);
    }

    #[test]
    fn a_change_away_from_the_action_is_not_evidence_of_success() {
        let turn = || -> Turn { (nop(), Ok(sse(&[tu("a", "left_click", json!({"coordinate":[400,300]})), finish("changed", "", "")], "tool_use"))) };
        // Health checks: 1 before, 2 at dispatch, 3 in finish. A clock or
        // an ad changes far away: not accepted.
        let llm = HookLlm { turns: RefCell::new(vec![turn(), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Menu", "App");
        *d.paint_after.borrow_mut() = Some((3, 1150.0, 660.0));
        let r = run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "open the menu", None, &Generation::new().advance());
        assert!(!r.finished_early);
        let second = BODIES.with(|v| v.borrow().last().unwrap().to_string());
        assert!(second.contains("not where you acted"), "{second}");
        // The menu opens where the click was: accepted.
        let llm = HookLlm { turns: RefCell::new(vec![turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Menu", "App");
        *d.paint_after.borrow_mut() = Some((3, 400.0, 300.0));
        let r = run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "open the menu", None, &Generation::new().advance());
        assert!(r.finished_early);
    }

    #[test]
    fn a_close_reports_exactly_which_tab_went() {
        let t = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let r = tab_close_report(&t(&["Blank", "Overview", "Profiles"]), &t(&["Overview", "Profiles"]));
        assert!(r.starts_with("OK. Verified: exactly one tab closed") && r.contains("Blank") && r.contains("other 2"), "{r}");
        // Two tabs with the same name: which one closed is not provable.
        let r = tab_close_report(&t(&["New Tab", "Overview", "New Tab", "Profiles"]), &t(&["Overview", "New Tab", "Profiles"]));
        assert!(r.starts_with("One of the tabs named") && !r.contains("Verified"), "{r}");
        let r = tab_close_report(&t(&["New Tab", "YouTube", "Overview"]), &t(&["Overview"]));
        assert!(r.starts_with("Warning: 2 tabs disappeared") && r.contains("YouTube"), "{r}");
        assert!(tab_close_report(&t(&["A", "B"]), &t(&["A", "B"])).starts_with("No tab closed"));
    }

    // ---------------- 0.5.10: input and privacy review ----------------

    #[test]
    fn a_window_switch_while_tabs_are_read_sends_no_close() {
        let llm = HookLlm { turns: RefCell::new(vec![(nop(), Ok(sse(&[tu("k", "key", json!({"text":"ctrl+w"}))], "tool_use"))), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Tab", "Overview - Chrome");
        d.fg.borrow_mut().push_back(5);
        *d.tabs.borrow_mut() = vec!["Overview".into(), "Profiles".into()];
        d.switch_in_controls.set(Some(9));
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "close this tab", None, &Generation::new().advance());
        assert_eq!(performs(&d), 0, "the switch happened after the snapshot started: no Ctrl+W");
    }

    #[test]
    fn a_bound_action_needs_a_known_window() {
        let llm = HookLlm { turns: RefCell::new(vec![(nop(), Ok(sse(&[tu("k", "key", json!({"text":"ctrl+w"}))], "tool_use"))), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Tab", "Chrome");
        run_task(&AgentConfig { bound_window: Some(5), confirm_risky: false, ..Default::default() }, &mut Context::default(), &mut d, &llm, &RecSink::default(), "close it", None, &Generation::new().advance());
        assert_eq!(performs(&d), 0, "foreground unknown: not proof it is the bound window");
    }

    #[test]
    fn typing_stops_on_lasting_busy_window_switch_or_focus_move() {
        let text = "Hi Sam, Thursday at three works for me. See you then, and thanks!";
        let typing = || -> Turn { (nop(), Ok(sse(&[tu("t", "type", json!({"text": text}))], "tool_use"))) };
        // Busy after the first chunk and not catching up within a second.
        let llm = HookLlm { turns: RefCell::new(vec![typing(), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Body", "Mail");
        d.health.borrow_mut().extend([AppState::Responsive, AppState::Responsive]);
        d.health_rest.set(AppState::Busy);
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "reply", None, &Generation::new().advance());
        assert_eq!(performs(&d), 1);
        assert!(BODIES.with(|v| v.borrow().last().unwrap().to_string()).contains("stayed busy"));
        // Busy briefly, then fine: typing goes on.
        let llm = HookLlm { turns: RefCell::new(vec![typing(), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Body", "Mail");
        d.health.borrow_mut().extend([AppState::Responsive, AppState::Responsive, AppState::Busy, AppState::Busy]);
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "reply", None, &Generation::new().advance());
        assert_eq!(performs(&d), text.chars().count().div_ceil(24));
        // Another window comes to the front between chunks.
        let llm = HookLlm { turns: RefCell::new(vec![typing(), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Body", "Mail");
        d.fg.borrow_mut().extend([3, 3, 3, 4]);
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "reply", None, &Generation::new().advance());
        assert_eq!(performs(&d), 1);
        assert!(BODIES.with(|v| v.borrow().last().unwrap().to_string()).contains("another window came to the front"));
        // Focus moves to another field in the same window.
        let llm = HookLlm { turns: RefCell::new(vec![typing(), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Body", "Mail");
        d.focus.borrow_mut().extend([10, 11]);
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "reply", None, &Generation::new().advance());
        assert_eq!(performs(&d), 1);
        let b = BODIES.with(|v| v.borrow().last().unwrap().to_string());
        assert!(b.contains("focus moved to another field") && b.contains("24 of"), "{b}");
    }

    // ---------------- the exact field while typing ----------------

    #[test]
    fn tab_and_new_lines_are_their_own_chunks() {
        assert_eq!(typing_chunks("Sam\tThursday", 24), vec!["Sam", "\t", "Thursday"]);
        assert_eq!(typing_chunks("Hi Sam,\nSee you", 24), vec!["Hi Sam,", "\n", "See you"]);
        assert_eq!(typing_chunks(&"a".repeat(50), 24).iter().map(|c| c.len()).collect::<Vec<_>>(), vec![24, 24, 2]);
    }

    #[test]
    fn typing_never_continues_into_another_field_of_the_same_window() {
        let text = "Hi Sam, Thursday at three works for me. See you then, and thanks!";
        let typing = |t: &str| -> Turn { (nop(), Ok(sse(&[tu("t", "type", json!({"text": t}))], "tool_use"))) };
        // Same window, focus moves to another field after chunk 1.
        for (check, why) in [(FocusCheck::Different, "another field"), (FocusCheck::Protected, "password field")] {
            let llm = HookLlm { turns: RefCell::new(vec![typing(text), end_turn()]), calls: Cell::new(0) };
            let mut d = desk_with("Body", "Mail");
            d.elem.borrow_mut().push_back(check);
            run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "reply", None, &Generation::new().advance());
            assert_eq!(performs(&d), 1, "{why}");
            assert!(BODIES.with(|v| v.borrow().last().unwrap().to_string()).contains(why));
        }
        // An unresolved check (the probe's grace period ran out): stop.
        let llm = HookLlm { turns: RefCell::new(vec![typing(text), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Body", "Mail");
        d.elem.borrow_mut().push_back(FocusCheck::Unknown);
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "reply", None, &Generation::new().advance());
        assert_eq!(performs(&d), 1);
        // Binding refused (password field, or unverifiable): nothing at all,
        // short text included.
        for refusal in [FocusCheck::Protected, FocusCheck::Unknown] {
            for t in [text, "yes"] {
                let llm = HookLlm { turns: RefCell::new(vec![typing(t), end_turn()]), calls: Cell::new(0) };
                let mut d = desk_with("Body", "Mail");
                d.bind_override.set(Some(FocusBind::Refused(refusal)));
                run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "reply", None, &Generation::new().advance());
                assert_eq!(performs(&d), 0, "{refusal:?} {t}");
            }
        }
        // Enter submits and focus moves: the text after it is not typed.
        let llm = HookLlm { turns: RefCell::new(vec![typing("search term\nmore text"), end_turn()]), calls: Cell::new(0) };
        let mut d = desk_with("Search", "Browser");
        d.elem.borrow_mut().extend([FocusCheck::Same, FocusCheck::Different]);
        run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "search", None, &Generation::new().advance());
        assert_eq!(performs(&d), 2, "the text and the Enter, then nothing: {:?}", d.log.borrow());
    }

    #[test]
    fn a_slow_focus_probe_counts_only_within_its_one_deadline() {
        // One request, one absolute deadline (200 ms here). An
        // answer at 80 ms counts; one at 210 ms is dropped as Unknown.
        use std::sync::mpsc::sync_channel;
        use std::time::{Duration, Instant};
        for (delay, want) in [(80u64, FocusCheck::Same), (210, FocusCheck::Unknown)] {
            let (tx, rx) = sync_channel(1);
            let start = Instant::now();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(delay));
                let _ = tx.send(FocusCheck::Same);
            });
            assert_eq!(await_focus(&rx, start, Duration::from_millis(200)), want, "answer after {delay} ms");
        }
        // Queue time counts: a request that waited 150 ms has 50 ms left.
        let (tx, rx) = sync_channel(1);
        let start = Instant::now() - Duration::from_millis(150);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            let _ = tx.send(FocusCheck::Same);
        });
        assert_eq!(await_focus(&rx, start, Duration::from_millis(200)), FocusCheck::Unknown);
    }

    // ---------------- Glide 6: plan and checkpoints ----------------

    #[test]
    fn a_plan_needs_evidence_in_order_and_finish_waits_for_every_step() {
        let plan = custom("p", "plan", json!({"steps": ["Open Instagram", "Play a song on YouTube", "Back to Instagram"]}));
        let done = |n: u64, e: &str| custom(&format!("d{n}"), "step_done", json!({"step": n, "evidence": e}));
        let llm = HookLlm {
            turns: RefCell::new(vec![
                (nop(), Ok(sse(&[plan, done(2, "YouTube is playing a song")], "tool_use"))),
                (nop(), Ok(sse(&[done(1, "Instagram feed is open"), done(2, "x")], "tool_use"))),
                (nop(), Ok(sse(&[done(2, "YouTube tab shows the song playing"), custom("o", "open", json!({"target":"instagram"})), finish("foreground", "Instagram", "")], "tool_use"))),
                end_turn(),
            ]),
            calls: Cell::new(0),
        };
        let mut d = desk_with("x", "Instagram - Chrome");
        let r = run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "open instagram, play a song on youtube, come back", None, &Generation::new().advance());
        let bodies: Vec<String> = BODIES.with(|v| v.borrow().iter().rev().take(3).map(|b| b.to_string()).collect());
        assert!(bodies[2].contains("Step 1 is not done yet"), "order enforced");
        assert!(bodies[1].contains("Say what you saw"), "evidence required");
        assert!(bodies[0].contains("steps 3 of your plan are not marked done"), "finish waits for step 3: {}", bodies[0]);
        assert!(!r.finished_early);
    }

    #[test]
    fn a_plan_that_stalls_stops_with_the_exact_blocker() {
        let plan = custom("p", "plan", json!({"steps": ["Open the settings", "Turn on dark mode"]}));
        let mut turns = vec![(nop(), Ok(sse(&[plan, tu("a", "left_click", json!({"coordinate":[400,300]}))], "tool_use")))];
        for _ in 0..STALL_TURNS {
            turns.push(click_turn());
        }
        let llm = HookLlm { turns: RefCell::new(turns), calls: Cell::new(0) };
        let mut d = desk_with("Menu", "App");
        let r = run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "turn on dark mode", None, &Generation::new().advance());
        assert_eq!(llm.calls.get(), STALL_TURNS, "stopped after {STALL_TURNS} turns without progress");
        assert!(r.reply.contains("stuck on step 1 of 2: Open the settings"), "{}", r.reply);
        assert_eq!(r.outcome, Outcome::Failed);
    }

    #[test]
    fn a_window_switch_during_the_field_check_sends_nothing() {
        // The approved window A loses the front to B (or to nothing
        // known) while the field is bound: zero characters, short or long.
        for text in ["y", "Hi Sam, Thursday works!!"] {
            for switch_to in [9u64, 0] {
                let llm = HookLlm { turns: RefCell::new(vec![(nop(), Ok(sse(&[tu("t", "type", json!({"text": text}))], "tool_use"))), end_turn()]), calls: Cell::new(0) };
                let mut d = desk_with("Body", "Mail");
                d.fg.borrow_mut().push_back(5);
                d.switch_in_bind.set(Some(switch_to));
                run_task(&quiet_cfg(), &mut Context::default(), &mut d, &llm, &RecSink::default(), "reply", None, &Generation::new().advance());
                assert_eq!(performs(&d), 0, "{text:?} switch to {switch_to}");
            }
        }
    }

    #[test]
    fn an_expired_probe_never_accepts_a_queued_answer() {
        use std::sync::mpsc::sync_channel;
        use std::time::{Duration, Instant};
        let (tx, rx) = sync_channel(1);
        tx.send(FocusCheck::Same).unwrap();
        let start = Instant::now() - Duration::from_millis(201);
        assert_eq!(await_focus(&rx, start, Duration::from_millis(200)), FocusCheck::Unknown);
    }

    // ------------ web research, long tasks, staying quiet ------------

    fn server_call(id: &str, query: &str) -> Vec<Value> {
        vec![
            json!({"type":"server_tool_use","id":id,"name":"web_search","input":{"query":query}}),
            json!({"type":"web_search_tool_result","tool_use_id":id,"content":[{"type":"web_search_result","url":"https://a.com","title":"A","encrypted_content":"ENC"}]}),
        ]
    }
    fn say(t: &str) -> Value {
        json!({"type":"text","text":t})
    }
    fn go(cfg: &AgentConfig, ctx: &mut Context, turns: Vec<Result<String, LlmError>>, what: &str) -> (TaskReport, RecSink, Vec<Value>) {
        BODIES.with(|b| b.borrow_mut().clear());
        let llm = HookLlm { turns: RefCell::new(turns.into_iter().map(|t| (nop(), t)).collect()), calls: Cell::new(0) };
        let sink = RecSink::default();
        let r = run_task(cfg, ctx, &mut desk_with("Menu", "App"), &llm, &sink, what, None, &Generation::new().advance());
        (r, sink, BODIES.with(|b| b.borrow().clone()))
    }

    #[test]
    fn research_searches_takes_notes_and_answers() {
        let mut one = vec![say("I'll look that up.")];
        one.extend(server_call("s1", "best power bank 2026"));
        one.push(custom("n", "note", json!({"text":"Anker 737: $110 (a.com)"})));
        let mut two = server_call("s2", "anker 737 review");
        two.push(say("Get the Anker 737, $110 according to a.com."));
        let mut ctx = Context::default();
        let (r, _, bodies) = go(&quiet_cfg(), &mut ctx, vec![Ok(sse(&one, "tool_use")), Ok(sse(&two, "end_turn"))], "research power banks");
        assert_eq!((r.outcome, r.requests), (Outcome::Done, 2));
        assert_eq!(r.reply, "Get the Anker 737, $110 according to a.com.", "no \"I'll look that up\"");
        // The search and its result go back exactly as they came.
        let sent = bodies[1]["messages"].to_string();
        assert!(sent.contains("best power bank 2026") && sent.contains("ENC"), "{sent}");
        let h = ctx.history.back().unwrap();
        assert_eq!(h.notes, ["Anker 737: $110 (a.com)"]);
        assert!(h.actions.iter().any(|a| a == "Searching: best power bank 2026"), "{:?}", h.actions);
    }

    #[test]
    fn a_paused_search_is_resumed() {
        let mut two = vec![json!({"type":"web_search_tool_result","tool_use_id":"s1","content":[]})];
        two.push(say("Nothing new."));
        let one = vec![server_call("s1", "news")[0].clone()];
        let (r, _, bodies) = go(&quiet_cfg(), &mut Context::default(), vec![Ok(sse(&one, "pause_turn")), Ok(sse(&two, "end_turn"))], "any news?");
        assert_eq!(r.reply, "Nothing new.");
        assert_eq!(bodies[1]["messages"].as_array().unwrap().last().unwrap()["role"], "assistant");
    }

    #[test]
    fn words_not_meant_for_glide_leave_no_trace() {
        let mut ctx = Context::default();
        let (r, _, _) = go(&quiet_cfg(), &mut ctx, vec![Ok(sse(&[custom("q", "stay_quiet", json!({}))], "tool_use"))], "yeah mom I'm coming");
        assert!(r.quiet && r.reply.is_empty() && r.requests == 1);
        assert!(ctx.history.is_empty() && !ctx.in_task());
    }

    #[test]
    fn thinking_aloud_never_becomes_the_reply() {
        let t = "The user said good job, so I should respond warmly. Haha got you dude!";
        let (r, _, _) = go(&quiet_cfg(), &mut Context::default(), vec![Ok(sse(&[say(t)], "end_turn"))], "woahhh good jobbbb");
        assert_eq!(r.reply, "Haha got you dude!");
    }

    #[test]
    fn a_long_task_answers_on_its_last_step_instead_of_giving_up() {
        let n = |i: u32| Ok(sse(&[custom(&format!("n{i}"), "note", json!({"text": format!("fact {i}")}))], "tool_use"));
        let mut turns: Vec<_> = (0..LONG_TASK - 1).map(n).collect();
        turns.push(Ok(sse(&[say("Here is what I have.")], "end_turn")));
        let cfg = AgentConfig { max_steps: LONG_TASK, ..quiet_cfg() };
        let mut ctx = Context::default();
        let (r, _, bodies) = go(&cfg, &mut ctx, turns, "research everything");
        assert_eq!((r.outcome, r.reply.as_str()), (Outcome::Done, "Here is what I have."));
        assert_eq!(bodies.last().unwrap()["tool_choice"]["type"], "none");
        assert!(bodies[bodies.len() - 2].get("tool_choice").is_none());
        assert!(bodies[bodies.len() - 4]["messages"].to_string().contains("four turns left"));
        assert_eq!(ctx.history.back().unwrap().notes.len(), LONG_TASK as usize - 1, "every note is still there");
    }

    #[test]
    fn rejected_private_thinking_is_dropped_and_the_request_repeated() {
        let e = r#"{"error":{"message":"messages.1.content.0: Invalid `signature` in `thinking` block."}}"#;
        let one = vec![json!({"type":"thinking","thinking":"","signature":"sig"}), custom("n", "note", json!({"text":"x fact"}))];
        let (r, _, bodies) = go(&quiet_cfg(), &mut Context::default(), vec![Ok(sse(&one, "tool_use")), Err(LlmError::Http { status: 400, body: e.into() }), Ok(sse(&[say("Yep.")], "end_turn"))], "hi");
        assert_eq!(r.reply, "Yep.");
        assert!(bodies[1]["messages"].to_string().contains("\"thinking\"") && !bodies[2]["messages"].to_string().contains("\"thinking\""));
    }

    #[test]
    fn without_web_search_on_the_account_glide_still_works() {
        let e = r#"{"error":{"message":"web search is not enabled for this organization"}}"#;
        let (r, _, bodies) = go(&quiet_cfg(), &mut Context::default(), vec![Err(LlmError::Http { status: 400, body: e.into() }), Ok(sse(&[say("Hey!")], "end_turn"))], "hi");
        WEB_OFF.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(r.reply, "Hey!");
        assert!(bodies[0]["tools"].to_string().contains("web_search_20250305") && !bodies[1]["tools"].to_string().contains("web_search_20250305"));
    }
}
