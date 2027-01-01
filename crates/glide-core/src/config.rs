//! User configuration (JSON in %APPDATA%\Glide\config.json). API keys are NOT
//! stored here: they live in Windows Credential Manager (or environment
//! variables for development).

use crate::cost::Pricing;
use crate::delta::DeltaMode;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VoiceMode {
    /// Hotkey or click starts listening; stays open for follow-ups for
    /// `follow_up_secs` after Glide answers, then the mic closes.
    Conversation,
    /// Hold the hotkey to talk.
    PushToTalk,
    /// Mic always open, gated by local VAD (no cloud traffic until speech).
    /// With a wake word set, only requests that start with it ("Glide, ...")
    /// are acted on, plus follow-ups right after Glide answers.
    AlwaysOn,
}

/// Speech recognition engine.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SttEngine {
    /// Deepgram Flux on one persistent connection, with its own turn detection.
    Flux,
    /// Deepgram Nova-3, a connection per utterance (the previous engine).
    Nova,
    /// On this PC, English only: nothing is sent anywhere. The cloud engines
    /// also fall back to it when they can't be reached.
    Local,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TtsProvider {
    Deepgram,
    /// Windows built-in voices (offline, free, lower quality).
    Windows,
    Off,
}

/// How Glide answers: written on screen under the mark (like a pen), spoken,
/// or both.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReplyStyle {
    OnScreen,
    Voice,
    Both,
}

impl ReplyStyle {
    pub fn speaks(self) -> bool {
        self != ReplyStyle::OnScreen
    }
    pub fn writes(self) -> bool {
        self != ReplyStyle::Voice
    }
}

/// How much Glide asks before sensitive actions (sending, buying, deleting,
/// installing, changing settings, watching the screen).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Ask every time.
    AlwaysAsk,
    /// Ask once per kind of action; remember the answer until Glide restarts.
    AskOnce,
    /// Never ask.
    FullAccess,
}

/// Current settings layout; older files are migrated in [`Config::from_json`].
pub const CONFIG_VERSION: u32 = 9;

fn zero() -> u32 {
    0
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    /// Settings layout version (missing in files from before 0.5.0).
    #[serde(default = "zero")]
    pub config_version: u32,
    pub model: String,
    pub effort: String,
    pub max_tokens: u32,
    pub api_base: String,
    pub max_steps: u32,

    pub voice_mode: VoiceMode,
    /// Recording device to use, by its Windows name ("" = automatic: Windows'
    /// default, unless that is not a microphone and a real one is connected).
    pub microphone: String,
    pub follow_up_secs: u32,
    pub stt_engine: SttEngine,
    /// Nova only.
    pub stt_model: String,
    /// Flux end-of-turn confidence (0.5-1.0); higher waits longer.
    pub flux_eot_threshold: f32,
    /// Flux eager end-of-turn confidence (0.3-0.9; 0 = off): starts Claude
    /// early, with actions held until the turn really ends.
    pub flux_eager_eot_threshold: f32,
    /// Flux: silence after which a turn ends regardless (ms).
    pub flux_eot_timeout_ms: u32,
    pub language: String,
    pub endpoint_ms: u32,
    /// Words Deepgram should listen for (names, products, your email domain).
    pub stt_keyterms: Vec<String>,
    pub tts: TtsProvider,
    pub tts_voice: String,
    /// Wake word for the always-on mic ("" = act on all speech). Also
    /// stripped from the start of requests in every mode.
    pub wake_word: String,
    /// Show the user's own words under the mark while they speak.
    pub show_transcript: bool,
    pub permission_mode: PermissionMode,
    /// On screen by default: replies are written under the mark, not spoken.
    pub reply_style: ReplyStyle,

    pub screenshot_max_w: u32,
    pub screenshot_max_h: u32,
    pub jpeg_quality: u8,
    pub jpeg_max_bytes: usize,
    /// Screenshots kept in a request before older ones are trimmed (all at
    /// once, down to `screens_after_trim`, so the prompt cache survives).
    pub max_screens_in_context: usize,
    pub screens_after_trim: usize,
    /// Trim old screenshots one by one on every step (the previous
    /// behaviour; breaks the prompt cache). For comparison only.
    pub rolling_screen_trim: bool,
    /// Shorter summaries of earlier requests (12 kept, older ones abridged).
    pub compact_history: bool,
    /// Refresh the prompt cache when the user starts talking after 4.5+
    /// minutes without a request (on since 0.5.7: measured live, a cold first
    /// token p50 962 ms vs 429 ms pre-warmed).
    pub cache_prewarm: bool,
    /// Adaptive settling after actions (0.5.5); each can be turned off.
    /// Ignore screen areas that were already moving before an action.
    pub settle_motion_mask: bool,
    /// Wait once after a run of keystrokes instead of after each.
    pub settle_chain: bool,
    /// Use Windows readiness signals (busy cursor, focus, foreground).
    pub settle_os_signals: bool,
    /// Sample the screen every 25 ms early in a wait (else 40 ms).
    pub settle_fast_sampling: bool,
    /// 0.5.7 critical-path overlap: refresh the pre-capture at the end of
    /// speech when the screen changed, look up the click target while the
    /// pointer glides, and look for password fields during the grab. Off =
    /// the 0.5.6 ordering (for same-workload before/after measurements).
    pub pipeline_overlap: bool,
    /// Before the first action of each response, compare the area around the
    /// target with the screenshot Claude used; if it changed, do not act and
    /// send the current screen instead.
    pub stale_screen_guard: bool,
    /// Stop the task when the user moves the mouse themselves mid-task.
    pub stop_on_user_mouse: bool,
    /// Remember hints the user gives ("the contrast button is under Image")
    /// and use them next time (stored locally in memory.json).
    pub learn_from_user: bool,
    /// 0.5.8: Claude may end a simple request with `finish`; Glide checks the
    /// result locally and skips the acknowledgement request. Off: every
    /// request gets a second look (the 0.5.7 behaviour).
    pub verified_finish: bool,
    /// 0.5.8: after an action, narration of it ("Opened Notepad.") is not
    /// shown or spoken.
    pub quiet_routine_replies: bool,
    /// 0.5.9: before each action, check the app in front can take input
    /// (hung, busy, crashed); wait out freezes without sending anything,
    /// look again after one, stop and tell the user if it stays stuck.
    pub app_health_guard: bool,
    /// Prefer DXGI Desktop Duplication; falls back to GDI automatically.
    pub use_desktop_duplication: bool,
    /// Experimental: send only changed screen regions after actions.
    pub screenshot_delta: DeltaMode,
    /// Run simple commands ("open YouTube", "play X on YouTube", "google X")
    /// locally the moment the request is understood, without waiting for
    /// Claude; anything left over still goes to Claude.
    pub instant_commands: bool,
    /// Experimental: start safe, reversible commands while the user is still speaking.
    pub incremental_intents: bool,
    pub incremental_hold_ms: u32,
    pub incremental_stable_ms: u32,
    pub incremental_pause_ms: u32,

    pub hotkey_talk: String,
    pub hotkey_stop: String,
    pub hotkey_mute: String,

    pub show_agent_cursor: bool,
    pub cursor_glide_ms: u32,
    pub confirm_risky_actions: bool,
    pub redact_password_fields: bool,
    pub log_metrics: bool,
    /// Observation mode stops by itself after this many minutes.
    pub observe_max_minutes: u32,

    /// Top-centre of the HUD in desktop pixels (None = top-centre of the primary screen).
    pub hud_anchor_x: Option<i32>,
    pub hud_anchor_y: Option<i32>,

    pub pricing: Pricing,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            config_version: CONFIG_VERSION,
            model: crate::claude::DEFAULT_MODEL.into(),
            effort: "low".into(),
            max_tokens: 8192,
            api_base: "https://api.anthropic.com".into(),
            max_steps: 120,
            voice_mode: VoiceMode::Conversation,
            microphone: String::new(),
            follow_up_secs: 8,
            stt_engine: SttEngine::Flux,
            stt_model: "nova-3".into(),
            flux_eot_threshold: 0.7,
            flux_eager_eot_threshold: 0.5,
            flux_eot_timeout_ms: 2000,
            language: "en".into(),
            endpoint_ms: 800,
            stt_keyterms: vec!["Glide".into(), "Gmail".into(), "Outlook".into(), "Chrome".into()],
            tts: TtsProvider::Deepgram,
            tts_voice: "aura-2-thalia-en".into(),
            reply_style: ReplyStyle::OnScreen,
            show_transcript: false,
            permission_mode: PermissionMode::AlwaysAsk,
            wake_word: "glide".into(),
            screenshot_max_w: 1024,
            screenshot_max_h: 576,
            jpeg_quality: 65,
            jpeg_max_bytes: 150_000,
            max_screens_in_context: 5,
            screens_after_trim: 2,
            rolling_screen_trim: false,
            compact_history: true,
            cache_prewarm: true,
            settle_motion_mask: true,
            settle_chain: true,
            settle_os_signals: true,
            settle_fast_sampling: true,
            pipeline_overlap: true,
            stale_screen_guard: true,
            stop_on_user_mouse: true,
            learn_from_user: true,
            verified_finish: true,
            quiet_routine_replies: true,
            app_health_guard: true,
            use_desktop_duplication: true,
            screenshot_delta: DeltaMode::Off,
            instant_commands: true,
            incremental_intents: true,
            incremental_hold_ms: 300,
            incremental_stable_ms: 350,
            incremental_pause_ms: 450,
            hotkey_talk: "alt+c".into(),
            hotkey_stop: "ctrl+alt+escape".into(),
            hotkey_mute: "ctrl+alt+m".into(),
            show_agent_cursor: true,
            cursor_glide_ms: 140,
            confirm_risky_actions: true,
            redact_password_fields: true,
            log_metrics: true,
            observe_max_minutes: 15,
            hud_anchor_x: None,
            hud_anchor_y: None,
            pricing: Pricing::default(),
        }
    }
}

impl Config {
    pub fn from_json(s: &str) -> Self {
        let mut c: Config = serde_json::from_str(s).unwrap_or_default();
        if c.config_version < 5 {
            // 0.5.0 defaults replace the old ones (values the user changed
            // away from the old defaults are kept).
            if c.hotkey_talk == "ctrl+alt+space" {
                c.hotkey_talk = "alt+c".into();
            }
            c.incremental_intents = true;
            c.show_transcript = false;
            if !c.confirm_risky_actions {
                c.permission_mode = PermissionMode::FullAccess;
            }
            c.config_version = 5;
        }
        if c.config_version < 6 {
            // 0.5.3: smaller screenshots answer faster (fewer image tokens).
            if (c.screenshot_max_w, c.screenshot_max_h) == (1280, 720) {
                c.screenshot_max_w = 1024;
                c.screenshot_max_h = 576;
            }
            c.config_version = 6;
        }
        if c.config_version < 7 {
            // 0.5.4: Flux, cache-friendly screenshot trimming, current prices.
            c.stt_engine = SttEngine::Flux;
            if c.max_screens_in_context == 3 {
                c.max_screens_in_context = 5;
            }
            if c.pricing.stt_per_min == 0.0077 {
                c.pricing.stt_per_min = 0.0048;
            }
            c.config_version = 7;
        }
        if c.config_version < 8 {
            // 0.5.7: cache pre-warm adopted after live measurement (it was an
            // off-by-default experiment, so no one chose "off").
            c.cache_prewarm = true;
            c.config_version = 8;
        }
        if c.config_version < 9 {
            // 0.7.0: room for long jobs, long texts and private thinking.
            if c.max_tokens == 1024 {
                c.max_tokens = 8192;
            }
            if c.max_steps == 40 {
                c.max_steps = 120;
            }
            c.config_version = CONFIG_VERSION;
        }
        c
    }

    /// Whether to ask at all (local safety checks are skipped in full access).
    pub fn asks(&self) -> bool {
        self.permission_mode != PermissionMode::FullAccess && self.confirm_risky_actions
    }
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap()
    }
    pub fn messages_url(&self) -> String {
        format!("{}/v1/messages", self.api_base.trim_end_matches('/'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_json_keeps_defaults() {
        let c = Config::from_json(r#"{"effort":"medium","voice_mode":"always_on"}"#);
        assert_eq!(c.effort, "medium");
        assert_eq!(c.voice_mode, VoiceMode::AlwaysOn);
        assert_eq!(c.model, "claude-haiku-5-5");
        assert_eq!(Config::from_json("garbage"), Config::default());
        assert_eq!(c.messages_url(), "https://api.anthropic.com/v1/messages");
        assert_eq!(c.reply_style, ReplyStyle::OnScreen);
        // A 0.4 file: old defaults move to the 0.5 ones, custom values stay.
        let old = Config::from_json(r#"{"hotkey_talk":"ctrl+alt+space","incremental_intents":false,"show_transcript":true}"#);
        assert_eq!((old.hotkey_talk.as_str(), old.incremental_intents, old.show_transcript, old.config_version), ("alt+c", true, false, CONFIG_VERSION));
        assert_eq!(Config::from_json(r#"{"hotkey_talk":"ctrl+shift+g"}"#).hotkey_talk, "ctrl+shift+g");
        let new = Config::from_json(&Config { show_transcript: true, incremental_intents: false, ..Default::default() }.to_json());
        assert!(new.show_transcript && !new.incremental_intents, "0.5 files keep the user's choices");
        assert_eq!(Config::from_json(r#"{"reply_style":"both"}"#).reply_style, ReplyStyle::Both);
        // 0.5.7: pre-warm on for 0.5.6 files; a 0.5.7 "off" is kept.
        assert!(Config::from_json(r#"{"config_version":7,"cache_prewarm":false}"#).cache_prewarm);
        assert!(!Config::from_json(r#"{"config_version":8,"cache_prewarm":false}"#).cache_prewarm);
    }
}
