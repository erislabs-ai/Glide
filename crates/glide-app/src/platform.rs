//! The seams between the orchestrator and the operating system. Windows
//! implements these in `win/`; tests use in-memory fakes.

use glide_core::agent::{Desktop, Llm};
use glide_core::canvas::CanvasOp;
use glide_core::config::Config;
use glide_core::geometry::Rect;
use glide_hud::{HudModel, Role};
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keys {
    pub anthropic: String,
    pub deepgram: String,
}

/// The HUD and the agent cursor.
pub trait Ui: Send + Sync {
    /// Mutate the HUD model and schedule a redraw.
    fn update(&self, f: &mut dyn FnMut(&mut HudModel));
    /// Mic/speaker level for the waveform (cheap; called ~50x/s).
    fn level(&self, level: f32);
    /// Show the agent cursor with a label at a desktop point, or hide it.
    fn cursor(&self, label: Option<&str>, at: Option<(i32, i32)>);
    fn set_history(&self, h: Vec<(Role, String)>);
    /// Apply a change to the screen canvas overlay.
    fn canvas(&self, _op: CanvasOp) {}
    /// Show (Some) or hide (None) the observation indicator: HUD chip plus a
    /// frame around the observed monitor.
    fn observing(&self, _purpose: Option<&str>, _monitor: Option<Rect>) {}
}

pub trait Mic: Send + Sync {
    /// Which device the next `start` opens, by name ("" = automatic).
    fn choose(&self, name: &str);
    fn start(&self) -> Result<(), String>;
    fn stop(&self);
    fn is_open(&self) -> bool;
}

/// PCM output (24 kHz mono for Deepgram Aura). `mark` asks for a callback
/// (an `Ev::SpeakerMark`) once everything queued before it has played.
pub trait Speaker: Send + Sync {
    fn play(&self, pcm: &[i16]);
    fn mark(&self, id: u64);
    /// Stop immediately and drop everything queued.
    fn stop(&self);
    /// RMS (0..32768) of what is audible right now.
    fn level(&self) -> f32;
    fn playing(&self) -> bool;
}

/// Offline system voice (Windows SAPI) as a free fallback.
pub trait LocalVoice: Send + Sync {
    fn speak(&self, text: &str);
    fn stop(&self);
    fn speaking(&self) -> bool;
}

pub trait Services: Send + Sync {
    /// A desktop for an agent thread.
    fn desktop(&self, cfg: &Config) -> Box<dyn Desktop + Send>;
    fn llm(&self, cfg: &Config, keys: &Keys) -> Box<dyn Llm + Send>;
    /// Warm the HTTPS connection to the model API.
    fn prewarm(&self, _cfg: &Config, _keys: &Keys) {}
    /// Send a cache pre-warm request; its usage, or None if not sent.
    fn warm_cache(&self, _cfg: &Config, _keys: &Keys, _body: &serde_json::Value) -> Option<glide_core::claude::Usage> {
        None
    }
    /// Today's date and the local time, in words.
    fn now_text(&self) -> String {
        String::new()
    }
    fn metrics_path(&self) -> Option<PathBuf> {
        None
    }
    /// Where the on-device speech model is installed.
    fn speech_dir(&self) -> Option<PathBuf> {
        None
    }
    /// Where learned hints are kept (None: in memory only).
    fn memory_path(&self) -> Option<PathBuf> {
        None
    }
}
