//! Parsing Claude's tool calls into typed actions.
//!
//! Computer actions come from the `computer_toolset_20260801` toolset: the
//! member name is the action (`left_click`, `type`, ...), the block carries
//! `toolset_name: "computer"`. Glide adds a few small custom tools that are far
//! faster than navigating the UI visually (open an app/URL, switch window).

use crate::keys::{self, Combo};
use crate::perception::SettleConfig;
use serde_json::Value;

pub const TOOLSET_NAME: &str = "computer";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollDir {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Screenshot,
    Zoom { region: [f64; 4] },
    Click { button: Button, count: u8, at: Option<(f64, f64)>, mods: Vec<u16> },
    Drag { from: (f64, f64), to: (f64, f64), mods: Vec<u16> },
    MouseMove { to: (f64, f64) },
    MouseDown,
    MouseUp,
    CursorPosition,
    Scroll { dir: ScrollDir, amount: u32, at: Option<(f64, f64)>, mods: Vec<u16> },
    Type { text: String },
    Key { combo: Combo, raw: String, repeat: u32 },
    HoldKey { combo: Combo, raw: String, secs: f64 },
    Wait { secs: f64 },
}

/// Glide's own tools.
#[derive(Clone, Debug, PartialEq)]
pub enum Custom {
    /// Launch an app, file, folder or URL (ShellExecute / Start-menu search).
    Open { target: String },
    /// Bring a top-level window to the front by (partial) title.
    SwitchWindow { title: String },
    /// List visible top-level windows.
    ListWindows,
    /// Ask the user for explicit permission before a consequential step.
    Confirm { summary: String },
    /// Save a hint the user gave (where something is, how to do it).
    Remember { about: String, hint: String, app: String, user_said: String },
    /// Create or update an element on the screen canvas (raw tool input).
    CanvasDraw(Value),
    /// Remove one element, or everything.
    CanvasRemove { id: Option<String>, all: bool },
    /// Start or stop observation mode for an ongoing visual task.
    Observe(ObserveRequest),
    /// End the request now, without another look, once Glide has checked
    /// the expected result locally.
    Finish { expect: FinishCheck, title: String, say: String },
    /// A checklist for a multi-part request (Glide 6: checkpoints).
    Plan { steps: Vec<String> },
    /// Step `step` (1-based) is done; `evidence` is what was seen on screen.
    StepDone { step: usize, evidence: String },
    /// Keep a finding for the rest of the task and for follow-ups.
    Note { text: String },
    /// Not meant for Glide, or nothing to say: end without a word.
    StayQuiet,
}

/// What Glide checks before it accepts a `finish`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinishCheck {
    /// A window whose title contains `title` is in front.
    Foreground,
    /// The screen visibly changed since Claude last saw it.
    Changed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObserveRequest {
    pub start: bool,
    pub purpose: String,
    pub interval_s: Option<f64>,
    pub max_minutes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tool {
    Computer(Action),
    Custom(Custom),
}

fn point(v: &Value, key: &str) -> Result<Option<(f64, f64)>, String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) if a.len() == 2 => {
            let x = a[0].as_f64().ok_or("coordinate x is not a number")?;
            let y = a[1].as_f64().ok_or("coordinate y is not a number")?;
            Ok(Some((x, y)))
        }
        Some(other) => Err(format!("'{key}' must be [x, y], got {other}")),
    }
}

fn req_point(v: &Value, key: &str) -> Result<(f64, f64), String> {
    point(v, key)?.ok_or_else(|| format!("missing '{key}'"))
}

fn mods(v: &Value) -> Result<Vec<u16>, String> {
    match v.get("text").and_then(Value::as_str) {
        None | Some("") => Ok(vec![]),
        Some(t) => {
            let c = keys::parse_combo(t)?;
            let mut m = c.mods;
            if let Some(keys::KeyCode::Vk(vk)) = c.key {
                m.push(vk);
            }
            Ok(m)
        }
    }
}

fn s<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v.get(key).and_then(Value::as_str).ok_or_else(|| format!("missing string '{key}'"))
}

pub fn parse_computer(name: &str, input: &Value) -> Result<Action, String> {
    let click = |button, count| -> Result<Action, String> {
        Ok(Action::Click { button, count, at: point(input, "coordinate")?, mods: mods(input)? })
    };
    match name {
        "screenshot" => Ok(Action::Screenshot),
        "zoom" => {
            let r = input.get("region").and_then(Value::as_array).ok_or("missing 'region'")?;
            if r.len() != 4 {
                return Err("'region' must be [x0, y0, x1, y1]".into());
            }
            let mut a = [0.0; 4];
            for (i, v) in r.iter().enumerate() {
                a[i] = v.as_f64().ok_or("region values must be numbers")?;
            }
            Ok(Action::Zoom { region: a })
        }
        "left_click" => click(Button::Left, 1),
        "right_click" => click(Button::Right, 1),
        "middle_click" => click(Button::Middle, 1),
        "double_click" => click(Button::Left, 2),
        "triple_click" => click(Button::Left, 3),
        "left_click_drag" => Ok(Action::Drag {
            from: req_point(input, "start_coordinate")?,
            to: req_point(input, "coordinate")?,
            mods: mods(input)?,
        }),
        "mouse_move" => Ok(Action::MouseMove { to: req_point(input, "coordinate")? }),
        "left_mouse_down" => Ok(Action::MouseDown),
        "left_mouse_up" => Ok(Action::MouseUp),
        "cursor_position" => Ok(Action::CursorPosition),
        "scroll" => {
            let dir = match s(input, "scroll_direction")? {
                "up" => ScrollDir::Up,
                "down" => ScrollDir::Down,
                "left" => ScrollDir::Left,
                "right" => ScrollDir::Right,
                d => return Err(format!("bad scroll_direction '{d}'")),
            };
            let amount = input.get("scroll_amount").and_then(Value::as_u64).unwrap_or(3).clamp(1, 50) as u32;
            Ok(Action::Scroll { dir, amount, at: point(input, "coordinate")?, mods: mods(input)? })
        }
        "type" => Ok(Action::Type { text: s(input, "text")?.to_string() }),
        "key" => {
            let raw = s(input, "text")?.to_string();
            let repeat = input.get("repeat").and_then(Value::as_u64).unwrap_or(1).clamp(1, 100) as u32;
            Ok(Action::Key { combo: keys::parse_combo(&raw)?, raw, repeat })
        }
        "hold_key" => {
            let raw = s(input, "text")?.to_string();
            let secs = input.get("duration").and_then(Value::as_f64).unwrap_or(0.5).clamp(0.0, 10.0);
            Ok(Action::HoldKey { combo: keys::parse_combo(&raw)?, raw, secs })
        }
        "wait" => {
            let secs = input.get("duration").and_then(Value::as_f64).unwrap_or(1.0).clamp(0.0, 10.0);
            Ok(Action::Wait { secs })
        }
        other => Err(format!("unsupported computer action '{other}'")),
    }
}

pub fn parse_custom(name: &str, input: &Value) -> Result<Custom, String> {
    match name {
        "open" => Ok(Custom::Open { target: s(input, "target")?.to_string() }),
        "switch_window" => Ok(Custom::SwitchWindow { title: s(input, "title")?.to_string() }),
        "list_windows" => Ok(Custom::ListWindows),
        "confirm_action" => Ok(Custom::Confirm { summary: s(input, "summary")?.to_string() }),
        "remember" => Ok(Custom::Remember {
            about: s(input, "about")?.to_string(),
            hint: s(input, "hint")?.to_string(),
            app: input.get("app").and_then(Value::as_str).unwrap_or("").to_string(),
            user_said: s(input, "user_said")?.to_string(),
        }),
        "finish" => Ok(Custom::Finish {
            expect: match input.get("expect").and_then(Value::as_str).unwrap_or("changed") {
                "foreground" => FinishCheck::Foreground,
                _ => FinishCheck::Changed,
            },
            title: input.get("title").and_then(Value::as_str).unwrap_or("").trim().to_string(),
            say: input.get("say").and_then(Value::as_str).unwrap_or("").trim().to_string(),
        }),
        "plan" => Ok(Custom::Plan {
            steps: input.get("steps").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(|s| truncate(s.trim(), 80)).filter(|s| !s.is_empty()).take(12).collect()).unwrap_or_default(),
        }),
        "step_done" => Ok(Custom::StepDone {
            step: input.get("step").and_then(Value::as_u64).unwrap_or(0) as usize,
            evidence: input.get("evidence").and_then(Value::as_str).unwrap_or("").trim().to_string(),
        }),
        "note" => Ok(Custom::Note { text: s(input, "text")?.trim().to_string() }),
        "stay_quiet" => Ok(Custom::StayQuiet),
        "canvas_draw" => Ok(Custom::CanvasDraw(input.clone())),
        "canvas_remove" => Ok(Custom::CanvasRemove {
            id: input.get("id").and_then(Value::as_str).map(str::to_string),
            all: input.get("all").and_then(Value::as_bool).unwrap_or(false),
        }),
        "observe" => {
            let action = s(input, "action")?;
            let start = match action {
                "start" | "update" => true,
                "stop" => false,
                other => return Err(format!("observe action must be start or stop, not '{other}'")),
            };
            Ok(Custom::Observe(ObserveRequest {
                start,
                purpose: input.get("purpose").and_then(Value::as_str).unwrap_or("").trim().to_string(),
                interval_s: input.get("interval_s").and_then(Value::as_f64),
                max_minutes: input.get("max_minutes").and_then(Value::as_u64),
            }))
        }
        other => Err(format!("unknown tool '{other}'")),
    }
}

/// Dispatch on (toolset_name, name) as the toolset docs require.
pub fn parse_tool(toolset: Option<&str>, name: &str, input: &Value) -> Result<Tool, String> {
    match toolset {
        Some(TOOLSET_NAME) => parse_computer(name, input).map(Tool::Computer),
        Some(other) => Err(format!("unknown toolset '{other}'")),
        None => parse_custom(name, input).map(Tool::Custom),
    }
}

impl Action {
    /// Does this action change the UI (so we should wait for it to settle)?
    pub fn mutates_ui(&self) -> bool {
        !matches!(self, Action::Screenshot | Action::Zoom { .. } | Action::CursorPosition | Action::Wait { .. })
    }
    pub fn settle_profile(&self) -> SettleConfig {
        match self {
            Action::Click { count, .. } if *count >= 2 => SettleConfig::SLOW,
            Action::Key { combo, .. } if combo.key == Some(keys::KeyCode::Vk(keys::VK_RETURN)) || !combo.mods.is_empty() => {
                SettleConfig::SLOW
            }
            _ => SettleConfig::FAST,
        }
    }
    /// Short present-tense label for the HUD's action indicator.
    pub fn label(&self, target: Option<&str>) -> String {
        let on = |verb: &str| match target {
            Some(t) if !t.is_empty() => format!("{verb} {}", truncate(t, 28)),
            _ => verb.to_string(),
        };
        match self {
            Action::Screenshot => "Looking at the screen".into(),
            Action::Zoom { .. } => "Taking a closer look".into(),
            Action::Click { button: Button::Right, .. } => on("Right-clicking"),
            Action::Click { count: 2, .. } => on("Opening"),
            Action::Click { count: 3, .. } => on("Selecting"),
            Action::Click { .. } => on("Clicking"),
            Action::Drag { .. } => "Dragging".into(),
            Action::MouseMove { .. } => on("Pointing at"),
            Action::MouseDown | Action::MouseUp => "Dragging".into(),
            Action::CursorPosition => "Finding the cursor".into(),
            Action::Scroll { dir, .. } => format!(
                "Scrolling {}",
                match dir {
                    ScrollDir::Up => "up",
                    ScrollDir::Down => "down",
                    ScrollDir::Left => "left",
                    ScrollDir::Right => "right",
                }
            ),
            Action::Type { text } => format!("Typing \u{201C}{}\u{201D}", truncate(text, 24)),
            Action::Key { raw, .. } | Action::HoldKey { raw, .. } => format!("Pressing {}", keys::pretty(raw)),
            Action::Wait { .. } => "Waiting for the app".into(),
        }
    }
    /// The model-space point the action targets, if any (agent cursor + safety).
    pub fn target_point(&self) -> Option<(f64, f64)> {
        match self {
            Action::Click { at, .. } | Action::Scroll { at, .. } => *at,
            Action::Drag { to, .. } | Action::MouseMove { to } => Some(*to),
            _ => None,
        }
    }
}

impl Custom {
    pub fn label(&self) -> String {
        match self {
            Custom::Open { target } => format!("Opening {}", truncate(target, 28)),
            Custom::SwitchWindow { title } => format!("Switching to {}", truncate(title, 26)),
            Custom::ListWindows => "Checking open windows".into(),
            Custom::Confirm { .. } => "Waiting for your OK".into(),
            Custom::Remember { .. } => "Remembering that".into(),
            Custom::Finish { .. } => "Checking".into(),
            Custom::Plan { .. } => "Planning".into(),
            Custom::StepDone { .. } => "Checking progress".into(),
            Custom::Note { .. } => "Taking notes".into(),
            Custom::StayQuiet => String::new(),
            Custom::CanvasDraw(_) => "Drawing on screen".into(),
            Custom::CanvasRemove { .. } => "Clearing the canvas".into(),
            Custom::Observe(r) if r.start => "Starting to watch".into(),
            Custom::Observe(_) => "Stopping".into(),
        }
    }
}

pub fn truncate(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out = out.trim_end().to_string();
    out.push('\u{2026}');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_toolset_members() {
        let a = parse_tool(Some("computer"), "left_click", &json!({"coordinate":[640,60]})).unwrap();
        assert_eq!(a, Tool::Computer(Action::Click { button: Button::Left, count: 1, at: Some((640.0, 60.0)), mods: vec![] }));
        let a = parse_tool(Some("computer"), "left_click", &json!({"coordinate":[5,5],"text":"ctrl+shift"})).unwrap();
        assert!(matches!(a, Tool::Computer(Action::Click { ref mods, .. }) if mods == &vec![0x11, 0x10]));
        let a = parse_computer("key", &json!({"text":"Tab","repeat":4})).unwrap();
        assert!(matches!(a, Action::Key { repeat: 4, .. }));
        let a = parse_computer("scroll", &json!({"coordinate":[500,400],"scroll_direction":"down","scroll_amount":3})).unwrap();
        assert_eq!(a, Action::Scroll { dir: ScrollDir::Down, amount: 3, at: Some((500.0, 400.0)), mods: vec![] });
        let a = parse_computer("left_click_drag", &json!({"start_coordinate":[200,300],"coordinate":[600,300]})).unwrap();
        assert_eq!(a, Action::Drag { from: (200.0, 300.0), to: (600.0, 300.0), mods: vec![] });
        assert!(parse_computer("zoom", &json!({"region":[1,2,3]})).is_err());
        assert!(parse_computer("teleport", &json!({})).is_err());
        assert!(parse_tool(Some("browser"), "screenshot", &json!({})).is_err());
    }

    #[test]
    fn custom_tools_and_labels() {
        let t = parse_tool(None, "open", &json!({"target":"notepad"})).unwrap();
        assert_eq!(t, Tool::Custom(Custom::Open { target: "notepad".into() }));
        let a = parse_computer("type", &json!({"text":"hello world, this is a long sentence"})).unwrap();
        assert_eq!(a.label(None), "Typing \u{201C}hello world, this is a\u{2026}\u{201D}");
        let c = parse_computer("left_click", &json!({"coordinate":[1,1]})).unwrap();
        assert_eq!(c.label(Some("Send")), "Clicking Send");
        assert!(parse_computer("key", &json!({"text":"Return"})).unwrap().settle_profile() == SettleConfig::SLOW);
    }
}
