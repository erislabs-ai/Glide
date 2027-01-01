//! Claude Messages API protocol: request construction and an incremental
//! Server-Sent-Events parser that turns the byte stream into high-level events
//! as early as possible (text for TTS, completed tool calls for execution).
//!
//! Transport (HTTPS) lives in `glide-net`; this module is pure and tested.

use serde_json::{json, Value};

pub const API_URL: &str = "https://api.anthropic.com/v1/messages";
pub const API_VERSION: &str = "2026-10-21";
pub const DEFAULT_MODEL: &str = "claude-haiku-5-5";
pub const COMPUTER_TOOLSET: &str = "computer_toolset_20260801";

#[derive(Clone, Debug)]
pub struct RequestOpts {
    pub model: String,
    pub max_tokens: u32,
    /// `low` | `medium` | `high` (thinking can only be disabled at `high` or below).
    pub effort: String,
    pub disable_thinking: bool,
    /// Put a cache breakpoint on the newest user turn (in addition to the
    /// static tools+system breakpoint).
    pub cache_messages: bool,
    /// Offer web search and page reading (run by the API, not this PC).
    pub web: bool,
}

impl Default for RequestOpts {
    fn default() -> Self {
        RequestOpts {
            model: DEFAULT_MODEL.into(),
            max_tokens: 8192,
            effort: "low".into(),
            disable_thinking: false,
            cache_messages: true,
            web: true,
        }
    }
}

/// Web search and page reading, run by the API while it answers. The basic
/// versions: no code container to carry between requests.
fn web_tools() -> [Value; 2] {
    [
        json!({ "type": "web_search_20250305", "name": "web_search", "max_uses": 20 }),
        json!({
            "type": "web_fetch_20250910", "name": "web_fetch", "max_uses": 20, "max_content_tokens": 8000,
            // Text from this PC (window titles, file names) can never become
            // an address to visit.
            "url_sources": { "client_tool_results": { "type": "none" } }
        }),
    ]
}

/// Tool list. Order and content are frozen so the cached prefix stays
/// byte-identical across requests.
pub fn tools() -> Value {
    json!([
        { "type": COMPUTER_TOOLSET },
        {
            "name": "open",
            "description": "Open an application, file, folder or web address directly, without clicking through menus. Examples: \"notepad\", \"chrome\", \"calc\", \"https://maps.google.com\", \"C:\\\\Users\". Faster and more reliable than using the Start menu.",
            "strict": true,
            "input_schema": {
                "type": "object",
                "properties": { "target": { "type": "string", "description": "App name, path, or URL." } },
                "required": ["target"],
                "additionalProperties": false
            }
        },
        {
            "name": "switch_window",
            "description": "Bring an already-open window to the front by part of its title.",
            "strict": true,
            "input_schema": {
                "type": "object",
                "properties": { "title": { "type": "string" } },
                "required": ["title"],
                "additionalProperties": false
            }
        },
        {
            "name": "list_windows",
            "description": "List the titles of open windows.",
            "strict": true,
            "input_schema": { "type": "object", "properties": {}, "required": [], "additionalProperties": false }
        },
        {
            "name": "remember",
            "description": "Save a short hint you were just given about where something is or how something is done (especially after you had trouble finding it), so you know next time. Never store passwords, codes, numbers, email addresses or anything personal.",
            "strict": true,
            "input_schema": {
                "type": "object",
                "properties": {
                    "about": { "type": "string", "description": "What it is about, in a few words, e.g. 'contrast button'." },
                    "hint": { "type": "string", "description": "Where it is or how to do it, e.g. 'Image menu > Adjustments > Contrast'." },
                    "app": { "type": "string", "description": "The app it applies to in lowercase, e.g. 'paint', or empty if it applies anywhere." },
                    "user_said": { "type": "string", "description": "Their exact words in this request that give the hint." }
                },
                "required": ["about", "hint", "app", "user_said"],
                "additionalProperties": false
            }
        },
        {
            "name": "finish",
            "description": "End the request right after your actions, in the same turn, without looking at the screen again. Use it when the actions in this turn complete a simple request and the result is easy to check: Glide checks it locally and, if it holds, stops there (fast and silent). If the check fails you get the screen back and continue. Not for multi-step tasks, anything you were asked to confirm, or when you need to see the result.",
            "strict": true,
            "input_schema": {
                "type": "object",
                "properties": {
                    "expect": { "type": "string", "enum": ["foreground", "changed"], "description": "foreground: a window whose title contains `title` is now in front (after open or switch_window). changed: the screen visibly changes (a menu opens, a page or tab changes, playback toggles)." },
                    "title": { "type": "string", "description": "For foreground: one distinctive word expected in the window title, e.g. 'Notepad' or 'YouTube'. Otherwise empty." },
                    "say": { "type": "string", "description": "What to tell them. Empty for routine actions (opening, switching, clicking, playing): they see it happen." }
                },
                "required": ["expect", "title", "say"],
                "additionalProperties": false
            }
        },
        {
            "name": "plan",
            "description": "For a request with three or more parts (open this, then that, then come back...), call this first with short steps in order. Then call step_done when you can see each step finished on screen. Glide keeps the checklist, will not accept finish while steps are open, and stops if no step gets done for several turns.",
            "strict": true,
            "input_schema": { "type": "object", "properties": { "steps": { "type": "array", "items": { "type": "string" }, "description": "Short steps, in order, at most 12." } }, "required": ["steps"], "additionalProperties": false }
        },
        {
            "name": "step_done",
            "description": "Mark one step of your plan done, with the evidence you saw on the current screen (for example 'YouTube tab is selected and the song is playing').",
            "strict": true,
            "input_schema": { "type": "object", "properties": { "step": { "type": "integer", "description": "1-based step number." }, "evidence": { "type": "string" } }, "required": ["step", "evidence"], "additionalProperties": false }
        },
        {
            "name": "confirm_action",
            "description": "Ask for explicit permission before a consequential step: purchases, payments, bookings, sending messages or email, posting publicly, deleting files, changing security or account settings. Call it right before the final click, then wait for the result.",
            "strict": true,
            "input_schema": {
                "type": "object",
                "properties": { "summary": { "type": "string", "description": "One short sentence they will hear, e.g. 'Send the email to Sam?'" } },
                "required": ["summary"],
                "additionalProperties": false
            }
        },
        {
            "name": "note",
            "description": "Write down a finding you will need later in this request or in follow-up questions: the fact or number, and where it came from. Old pages and screenshots drop out of view on long tasks; notes stay. Private: not shown on screen.",
            "strict": true,
            "input_schema": { "type": "object", "properties": { "text": { "type": "string" } }, "required": ["text"], "additionalProperties": false }
        },
        {
            "name": "stay_quiet",
            "description": "End your turn without showing anything. Use it, with no text, when the words were not meant for you (people talking to each other, a call, a video, thinking aloud) or when nothing needs an answer.",
            "strict": true,
            "input_schema": { "type": "object", "properties": {}, "required": [], "additionalProperties": false }
        },
        {
            "name": "canvas_draw",
            "description": "Draw on the screen (a transparent, click-through overlay). Creates an element, or updates the element with the given id (send only the fields that change). Coordinates and sizes are screenshot pixels. Kinds: text, label (pill; with an object anchor it sits above the object and points at it), arrow and line (x,y to to_x,to_y), rect, circle and highlight (x,y,w,h), path (points), card (title + text), counter (title + value; use add to increment), table (rows, first row is the header), scoreboard (scores), grid (a board of equal square cells: rows of cell values, \"\" for an empty cell, e.g. a tic-tac-toe board; no rows means a blank 3x3). A recently removed element comes back where it was with canvas_draw and just its id. Text-like elements are centred on x by default; y is their top.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Existing element id to update, or a new id to create."},
                    "kind": {"type": "string", "enum": ["text", "label", "arrow", "line", "rect", "circle", "highlight", "path", "card", "counter", "table", "scoreboard", "grid"]},
                    "x": {"type": "number"}, "y": {"type": "number"},
                    "w": {"type": "number"}, "h": {"type": "number"},
                    "to_x": {"type": "number"}, "to_y": {"type": "number"},
                    "points": {"type": "array", "items": {"type": "array", "items": {"type": "number"}}},
                    "text": {"type": "string"},
                    "title": {"type": "string"},
                    "rows": {"type": "array", "items": {"type": "array", "items": {"type": "string"}}},
                    "scores": {"type": "array", "items": {"type": "object", "properties": {"name": {"type": "string"}, "score": {"type": "number"}}, "required": ["name", "score"]}},
                    "value": {"type": "number"},
                    "add": {"type": "number", "description": "Counter increment."},
                    "style": {
                        "type": "object",
                        "properties": {
                            "font_size": {"type": "number"},
                            "weight": {"type": "string", "enum": ["regular", "medium", "semibold", "bold"]},
                            "color": {"type": "string", "description": "Name or #rrggbb."},
                            "background": {"type": "string", "description": "none, dark, light or #rrggbb."},
                            "opacity": {"type": "number"},
                            "align": {"type": "string", "enum": ["left", "center", "right"]},
                            "stroke_width": {"type": "number"}
                        }
                    },
                    "anchor": {
                        "type": "object",
                        "description": "What the element follows. screen (default), window (window_title), or object ([x0,y0,x1,y1] of something visible, e.g. a person in a camera feed; tracked while observing).",
                        "properties": {
                            "type": {"type": "string", "enum": ["screen", "window", "object"]},
                            "window_title": {"type": "string"},
                            "object": {"type": "array", "items": {"type": "number"}},
                            "track": {"type": "boolean"}
                        }
                    },
                    "duration_s": {"type": "number", "description": "Remove automatically after this many seconds."}
                }
            }
        },
        {
            "name": "canvas_remove",
            "description": "Remove one canvas element by id, or all elements with all=true.",
            "input_schema": {
                "type": "object",
                "properties": {"id": {"type": "string"}, "all": {"type": "boolean"}}
            }
        },
        {
            "name": "observe",
            "description": "Start or stop observation mode for an ongoing visual activity (keeping score, following people with labels, waiting for something to appear). While active you receive periodic observation updates with fresh screenshots, only when the screen changes. Starting asks for permission. Stop as soon as the activity is over.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["start", "stop"]},
                    "purpose": {"type": "string", "description": "Short description shown to them, e.g. 'keeping score'."},
                    "interval_s": {"type": "number", "description": "How often to look, 1 to 30 seconds."},
                    "max_minutes": {"type": "number"}
                },
                "required": ["action"]
            }
        }
    ])
}

pub fn build_request(opts: &RequestOpts, system: &str, messages: &[Value]) -> Value {
    let mut msgs: Vec<Value> = messages.to_vec();
    if opts.cache_messages {
        // Breakpoint on the last block of the newest user message.
        if let Some(last) = msgs.iter_mut().rev().find(|m| m["role"] == "user") {
            if let Some(arr) = last["content"].as_array_mut() {
                if let Some(b) = arr.last_mut() {
                    b["cache_control"] = json!({"type": "ephemeral"});
                }
            }
        }
    }
    let mut tools = tools();
    if let (true, Some(t)) = (opts.web, tools.as_array_mut()) {
        t.extend(web_tools());
    }
    let mut body = json!({
        "model": opts.model,
        "max_tokens": opts.max_tokens,
        "stream": true,
        "system": [{ "type": "text", "text": system, "cache_control": {"type": "ephemeral"} }],
        "tools": tools,
        "messages": msgs,
        "output_config": { "effort": opts.effort },
    });
    // Thinking stays private (its text is never returned). With it off, the
    // model does its thinking in the reply, where everyone can read it.
    body["thinking"] = if opts.disable_thinking && matches!(opts.effort.as_str(), "low" | "medium" | "high") { thinking_off(&opts.model) } else { json!({"type": "adaptive"}) };
    body
}

/// How to turn thinking off for a model. Haiku 5.5 (Glide's model) takes
/// `disabled`; Sonnet 5.5 rejects that with a 400 and turns thinking off
/// with `between_tools` (accepted at effort high or below). Only used for
/// comparisons; Glide's default model is unchanged.
pub fn thinking_off(model: &str) -> Value {
    if model.starts_with("claude-sonnet-5-5") {
        json!({"type": "between_tools"})
    } else {
        json!({"type": "disabled"})
    }
}

// ---------------------------------------------------------------- SSE -----

/// Incremental SSE line framer. Feed arbitrary byte chunks, get (event, data).
#[derive(Default)]
pub struct SseParser {
    buf: Vec<u8>,
    event: String,
    data: String,
}

impl SseParser {
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<(String, String)>) {
        self.buf.extend_from_slice(bytes);
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line);
            if line.is_empty() {
                if !self.data.is_empty() || !self.event.is_empty() {
                    out.push((std::mem::take(&mut self.event), std::mem::take(&mut self.data)));
                }
            } else if let Some(v) = line.strip_prefix("event:") {
                self.event = v.trim().to_string();
            } else if let Some(v) = line.strip_prefix("data:") {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(v.strip_prefix(' ').unwrap_or(v));
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub web_searches: u64,
}

/// A cache pre-warm (prompt caching docs, "Pre-warming the cache"):
/// `max_tokens: 0`, not streamed, the same tools, system prompt, thinking
/// and effort as real requests, so it writes the tools+system entry that
/// the next real request reads. No output tokens are billed.
pub fn warm_request(opts: &RequestOpts, system: &str) -> Value {
    let o = RequestOpts { cache_messages: false, ..opts.clone() };
    let mut body = build_request(&o, system, &[json!({"role": "user", "content": [{"type": "text", "text": "warmup"}]})]);
    body["max_tokens"] = json!(0);
    body["stream"] = json!(false);
    body
}

impl Usage {
    /// From a non-streamed response's `usage` object.
    pub fn from_json(v: &Value) -> Usage {
        let mut u = Usage::default();
        u.merge(v);
        u
    }
    fn merge(&mut self, v: &Value) {
        let g = |k: &str| v.get(k).and_then(Value::as_u64);
        if let Some(x) = g("input_tokens") {
            self.input_tokens = x;
        }
        if let Some(x) = g("output_tokens") {
            self.output_tokens = x;
        }
        if let Some(x) = g("cache_creation_input_tokens") {
            self.cache_creation_input_tokens = x;
        }
        if let Some(x) = g("cache_read_input_tokens") {
            self.cache_read_input_tokens = x;
        }
        if let Some(x) = v["server_tool_use"]["web_search_requests"].as_u64() {
            self.web_searches = x;
        }
    }
    /// Everything the model read for this request.
    pub fn prompt_tokens(&self) -> u64 {
        self.input_tokens + self.cache_creation_input_tokens + self.cache_read_input_tokens
    }
    pub fn add(&mut self, o: &Usage) {
        self.input_tokens += o.input_tokens;
        self.output_tokens += o.output_tokens;
        self.cache_creation_input_tokens += o.cache_creation_input_tokens;
        self.cache_read_input_tokens += o.cache_read_input_tokens;
        self.web_searches += o.web_searches;
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum StreamEvent {
    /// First byte of the model's answer arrived (TTFT marker).
    Started,
    TextDelta(String),
    /// A tool call is complete and can be executed right away, while the
    /// model may still be generating the next block.
    ToolUse { id: String, name: String, toolset: Option<String>, input: Value },
    /// A tool call whose JSON could not be parsed (truncated by max_tokens).
    ToolUseInvalid { id: String, name: String, toolset: Option<String>, error: String },
    /// The API is running one of its own tools (web search, page reading).
    ServerTool { name: String, input: Value },
    Done { stop_reason: String, usage: Usage },
    Error(String),
}

#[derive(Default, Debug)]
struct Block {
    raw: Value,
    text: String,
    json: String,
}

/// Turns SSE events into [`StreamEvent`]s and accumulates the assistant
/// message exactly as it must be sent back in the next request.
#[derive(Default)]
pub struct Assembler {
    blocks: Vec<Block>,
    usage: Usage,
    stop_reason: Option<String>,
    started: bool,
}

impl Assembler {
    pub fn on_sse(&mut self, event: &str, data: &str, out: &mut Vec<StreamEvent>) {
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            if event == "error" {
                out.push(StreamEvent::Error(data.to_string()));
            }
            return;
        };
        let ty = v["type"].as_str().unwrap_or(event);
        match ty {
            "message_start" => {
                self.usage.merge(&v["message"]["usage"]);
            }
            "content_block_start" => {
                if !self.started {
                    self.started = true;
                    out.push(StreamEvent::Started);
                }
                let idx = v["index"].as_u64().unwrap_or(self.blocks.len() as u64) as usize;
                while self.blocks.len() <= idx {
                    self.blocks.push(Block::default());
                }
                let cb = v["content_block"].clone();
                if let Some(t) = cb["text"].as_str() {
                    if !t.is_empty() {
                        out.push(StreamEvent::TextDelta(t.to_string()));
                    }
                    self.blocks[idx].text.push_str(t);
                }
                self.blocks[idx].raw = cb;
            }
            "content_block_delta" => {
                let idx = v["index"].as_u64().unwrap_or(0) as usize;
                let Some(b) = self.blocks.get_mut(idx) else { return };
                let d = &v["delta"];
                match d["type"].as_str() {
                    Some("text_delta") => {
                        let t = d["text"].as_str().unwrap_or_default();
                        b.text.push_str(t);
                        out.push(StreamEvent::TextDelta(t.to_string()));
                    }
                    Some("input_json_delta") => b.json.push_str(d["partial_json"].as_str().unwrap_or_default()),
                    Some("thinking_delta") => {
                        let t = d["thinking"].as_str().unwrap_or_default();
                        let cur = b.raw["thinking"].as_str().unwrap_or_default().to_string();
                        b.raw["thinking"] = Value::String(cur + t);
                    }
                    Some("citations_delta") => {
                        if !b.raw["citations"].is_array() {
                            b.raw["citations"] = json!([]);
                        }
                        b.raw["citations"].as_array_mut().unwrap().push(d["citation"].clone());
                    }
                    Some("signature_delta") => {
                        b.raw["signature"] = d["signature"].clone();
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let idx = v["index"].as_u64().unwrap_or(0) as usize;
                let Some(b) = self.blocks.get_mut(idx) else { return };
                if b.raw["type"] == "tool_use" {
                    let id = b.raw["id"].as_str().unwrap_or_default().to_string();
                    let name = b.raw["name"].as_str().unwrap_or_default().to_string();
                    let toolset = b.raw["toolset_name"].as_str().map(str::to_string);
                    let src = if b.json.trim().is_empty() { "{}" } else { b.json.as_str() };
                    match serde_json::from_str::<Value>(src) {
                        Ok(input) => {
                            b.raw["input"] = input.clone();
                            out.push(StreamEvent::ToolUse { id, name, toolset, input });
                        }
                        Err(e) => {
                            b.raw["input"] = json!({});
                            out.push(StreamEvent::ToolUseInvalid { id, name, toolset, error: e.to_string() });
                        }
                    }
                } else if b.raw["type"] == "server_tool_use" {
                    if let Ok(input) = serde_json::from_str::<Value>(&b.json) {
                        b.raw["input"] = input;
                    } else if !b.raw["input"].is_object() {
                        b.raw["input"] = json!({});
                    }
                    out.push(StreamEvent::ServerTool { name: b.raw["name"].as_str().unwrap_or_default().to_string(), input: b.raw["input"].clone() });
                } else if b.raw["type"] == "text" {
                    b.raw["text"] = Value::String(b.text.clone());
                }
            }
            "message_delta" => {
                if let Some(s) = v["delta"]["stop_reason"].as_str() {
                    self.stop_reason = Some(s.to_string());
                }
                self.usage.merge(&v["usage"]);
            }
            "message_stop" => {
                out.push(StreamEvent::Done {
                    stop_reason: self.stop_reason.clone().unwrap_or_else(|| "end_turn".into()),
                    usage: self.usage,
                });
            }
            "error" => out.push(StreamEvent::Error(
                v["error"]["message"].as_str().map(str::to_string).unwrap_or_else(|| data.to_string()),
            )),
            _ => {}
        }
    }

    /// The assistant message to append to history. Empty text blocks are
    /// dropped (the API rejects them).
    pub fn assistant_message(&self) -> Value {
        let content: Vec<Value> = self
            .blocks
            .iter()
            .filter(|b| !(b.raw["type"] == "text" && b.text.is_empty()) && !b.raw.is_null())
            .map(|b| b.raw.clone())
            .collect();
        json!({"role": "assistant", "content": content})
    }

    pub fn full_text(&self) -> String {
        self.blocks.iter().filter(|b| b.raw["type"] == "text").map(|b| b.text.as_str()).collect::<Vec<_>>().join("")
    }

    /// What it says to the person: the text after its last tool call.
    /// Anything before that was on the way to an action or a search.
    pub fn reply_text(&self) -> String {
        let from = self.blocks.iter().rposition(|b| b.raw["type"].as_str().is_some_and(|t| t.contains("tool"))).map_or(0, |i| i + 1);
        self.blocks[from..].iter().filter(|b| b.raw["type"] == "text").map(|b| b.text.as_str()).collect()
    }

    pub fn usage(&self) -> Usage {
        self.usage
    }
}

/// Build a `tool_result` block. Computer results must echo `toolset_name`.
pub fn tool_result(id: &str, toolset: Option<&str>, content: Value, is_error: bool) -> Value {
    let mut r = json!({"type": "tool_result", "tool_use_id": id, "content": content});
    if let Some(t) = toolset {
        r["toolset_name"] = Value::String(t.to_string());
    }
    if is_error {
        r["is_error"] = Value::Bool(true);
    }
    r
}

pub fn image_block_jpeg(b64: String) -> Value {
    json!({"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": b64}})
}

pub fn text_block(t: &str) -> Value {
    json!({"type": "text", "text": t})
}

pub const HALT_TEXT: &str = "Not executed: an earlier computer action in this turn failed.";

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &str = "event: message_start\r\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":2100,\"cache_read_input_tokens\":1800,\"cache_creation_input_tokens\":0,\"output_tokens\":1}}}\r\n\r\n\
event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Opening it.\"}}\n\n\
event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"left_click\",\"toolset_name\":\"computer\",\"input\":{}}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"coordinate\\\": [64\"}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"0, 60]}\"}}\n\n\
event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n\
event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":31}}\n\n\
event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

    #[test]
    fn parses_stream_in_tiny_chunks() {
        let mut p = SseParser::default();
        let mut a = Assembler::default();
        let mut events = vec![];
        for chunk in STREAM.as_bytes().chunks(7) {
            let mut sse = vec![];
            p.feed(chunk, &mut sse);
            for (e, d) in sse {
                a.on_sse(&e, &d, &mut events);
            }
        }
        assert_eq!(events[0], StreamEvent::Started);
        assert_eq!(events[1], StreamEvent::TextDelta("Opening it.".into()));
        match &events[2] {
            StreamEvent::ToolUse { id, name, toolset, input } => {
                assert_eq!(id, "toolu_1");
                assert_eq!(name, "left_click");
                assert_eq!(toolset.as_deref(), Some("computer"));
                assert_eq!(input["coordinate"][0], 640);
            }
            e => panic!("{e:?}"),
        }
        match &events[3] {
            StreamEvent::Done { stop_reason, usage } => {
                assert_eq!(stop_reason, "tool_use");
                assert_eq!(usage.output_tokens, 31);
                assert_eq!(usage.cache_read_input_tokens, 1800);
            }
            e => panic!("{e:?}"),
        }
        let m = a.assistant_message();
        assert_eq!(m["content"][0]["text"], "Opening it.");
        assert_eq!(m["content"][1]["toolset_name"], "computer");
        assert_eq!(m["content"][1]["input"]["coordinate"][1], 60);
    }

    #[test]
    fn request_shape() {
        let msgs = vec![json!({"role":"user","content":[{"type":"text","text":"hi"}]})];
        let b = build_request(&RequestOpts::default(), "sys", &msgs);
        assert_eq!(b["model"], "claude-haiku-5-5");
        assert_eq!(b["thinking"]["type"], "adaptive");
        assert_eq!(b["tools"][0]["type"], COMPUTER_TOOLSET);
        let web = |o: &RequestOpts| build_request(o, "s", &[])["tools"].as_array().unwrap().iter().filter(|t| t["name"].as_str().is_some_and(|n| n.starts_with("web_"))).count();
        assert_eq!((web(&RequestOpts::default()), web(&RequestOpts { web: false, ..Default::default() })), (2, 0));
        assert!(b["tools"][0].get("name").is_none());
        assert_eq!(b["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(b["messages"][0]["content"][0]["cache_control"]["type"], "ephemeral");
        assert!(b.get("temperature").is_none());
        let r = tool_result("t", Some("computer"), json!("OK"), false);
        assert_eq!(r["toolset_name"], "computer");
        assert!(r.get("is_error").is_none());
    }

    #[test]
    fn warm_request_matches_the_real_prefix_and_writes_nothing_else() {
        let opts = RequestOpts::default();
        let real = build_request(&opts, "SYS", &[json!({"role":"user","content":[{"type":"text","text":"hi"}]})]);
        let w = warm_request(&opts, "SYS");
        assert_eq!(w["max_tokens"], 0);
        assert_eq!(w["stream"], false);
        // Same cached prefix: tools, system, thinking, effort, model.
        for k in ["tools", "system", "thinking", "output_config", "model"] {
            assert_eq!(w[k], real[k], "{k}");
        }
        // No second breakpoint on the throwaway message.
        assert!(w["messages"][0]["content"][0].get("cache_control").is_none());
        let u = Usage::from_json(&json!({"input_tokens":3,"output_tokens":0,"cache_creation_input_tokens":5800,"cache_read_input_tokens":0}));
        assert_eq!((u.input_tokens, u.cache_creation_input_tokens), (3, 5800));
    }

    #[test]
    fn thinking_off_uses_the_form_each_model_accepts() {
        let haiku = build_request(&RequestOpts { disable_thinking: true, ..Default::default() }, "s", &[]);
        assert_eq!(haiku["thinking"]["type"], "disabled");
        let sonnet = build_request(&RequestOpts { model: "claude-sonnet-5-5".into(), disable_thinking: true, ..Default::default() }, "s", &[]);
        assert_eq!(sonnet["thinking"]["type"], "between_tools");
        assert_eq!(sonnet["output_config"]["effort"], "low");
    }
}

