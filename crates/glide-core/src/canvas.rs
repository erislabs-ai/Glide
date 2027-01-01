//! The screen canvas: visual elements Glide places on the user's desktop
//! (text, labels, arrows, shapes, highlights, freehand paths, cards,
//! counters, tables, scoreboards).
//!
//! Claude speaks in screenshot coordinates and sizes; this module converts to
//! desktop pixels with the [`CoordMap`] of the screenshot it was looking at,
//! keeps the authoritative element list, applies partial updates ("make that
//! text bigger and bold") and summarises the canvas back to Claude.

use crate::geometry::{CoordMap, Rect};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Label,
    Arrow,
    Line,
    Rect,
    Circle,
    Highlight,
    Path,
    Card,
    Counter,
    Table,
    Scoreboard,
    /// A board of equal square cells (tic-tac-toe, a calendar grid).
    Grid,
}

impl Kind {
    pub fn parse(s: &str) -> Result<Kind, String> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "text" => Kind::Text,
            "label" => Kind::Label,
            "arrow" => Kind::Arrow,
            "line" => Kind::Line,
            "rect" | "rectangle" | "box" => Kind::Rect,
            "circle" | "ellipse" | "oval" => Kind::Circle,
            "highlight" => Kind::Highlight,
            "path" | "freehand" | "draw" => Kind::Path,
            "card" | "note" => Kind::Card,
            "counter" => Kind::Counter,
            "table" => Kind::Table,
            "grid" | "board" => Kind::Grid,
            "scoreboard" | "score" => Kind::Scoreboard,
            other => return Err(format!("unknown element kind '{other}'")),
        })
    }
    pub fn name(&self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Label => "label",
            Kind::Arrow => "arrow",
            Kind::Line => "line",
            Kind::Rect => "rect",
            Kind::Circle => "circle",
            Kind::Highlight => "highlight",
            Kind::Path => "path",
            Kind::Card => "card",
            Kind::Counter => "counter",
            Kind::Table => "table",
            Kind::Grid => "grid",
            Kind::Scoreboard => "scoreboard",
        }
    }
    fn prefix(&self) -> &'static str {
        match self {
            Kind::Text => "t",
            Kind::Label => "l",
            Kind::Arrow => "a",
            Kind::Line => "ln",
            Kind::Rect => "r",
            Kind::Circle => "c",
            Kind::Highlight => "h",
            Kind::Path => "p",
            Kind::Card => "card",
            Kind::Counter => "n",
            Kind::Table => "tbl",
            Kind::Grid => "grid",
            Kind::Scoreboard => "s",
        }
    }
    pub fn is_textual(&self) -> bool {
        matches!(self, Kind::Text | Kind::Label | Kind::Card | Kind::Counter | Kind::Table | Kind::Scoreboard | Kind::Grid)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    Regular,
    Medium,
    SemiBold,
    Bold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Background {
    None,
    Dark,
    Light,
    Color([u8; 4]),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    /// Desktop pixels.
    pub font_size: f32,
    pub weight: Weight,
    pub color: [u8; 4],
    pub background: Background,
    pub opacity: f32,
    pub align: Align,
    /// Desktop pixels.
    pub stroke: f32,
    /// Pick the ink colour from the screen behind the element (dark ink on
    /// light backgrounds, white on dark). Cleared when a colour is given.
    pub auto_ink: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Anchor {
    Screen,
    /// Follows a window (resolved by title on the platform side).
    Window {
        title: String,
    },
    /// Follows an object seen on screen (e.g. a person in a camera feed).
    /// `offset` is the element position relative to the object's top-left.
    Object {
        rect: Rect,
        offset: (f32, f32),
        tracked: bool,
    },
    /// Hangs under the HUD mark (Glide's on-screen reply). `x`/`y` are
    /// offsets and `font_size` is in logical (96 DPI) pixels; the platform
    /// resolves them against the HUD position and DPI.
    Hud,
}

/// Id of Glide's on-screen reply, which Claude can restyle like any element.
pub const REPLY_ID: &str = "reply";

#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    pub id: String,
    pub kind: Kind,
    /// Desktop pixels. Text-like elements: the alignment point at the top
    /// (left/centre/right). Shapes: top-left (rect, circle, highlight) or
    /// start point (arrow, line).
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub x2: f32,
    pub y2: f32,
    pub points: Vec<(f32, f32)>,
    pub text: String,
    pub title: String,
    pub rows: Vec<Vec<String>>,
    pub scores: Vec<(String, f64)>,
    pub value: f64,
    pub style: Style,
    pub anchor: Anchor,
    pub expires_at_ms: Option<u64>,
    pub version: u64,
    /// Stays until removed (the reply is otherwise erased after a while).
    pub hold: bool,
}

pub const MAX_ELEMENTS: usize = 48;

#[derive(Clone, Debug, PartialEq)]
pub enum CanvasOp {
    Upsert(Box<Element>),
    Remove(String),
    Clear,
}

/// Parse "#rrggbb", "#rrggbbaa", "#rgb" or a colour name.
pub fn parse_color(s: &str) -> Option<[u8; 4]> {
    let s = s.trim().to_ascii_lowercase();
    if let Some(h) = s.strip_prefix('#') {
        let v = |i: usize, n: usize| u8::from_str_radix(&h[i..i + n], 16).ok().map(|x| if n == 1 { x * 17 } else { x });
        return match h.len() {
            3 => Some([v(0, 1)?, v(1, 1)?, v(2, 1)?, 255]),
            6 => Some([v(0, 2)?, v(2, 2)?, v(4, 2)?, 255]),
            8 => Some([v(0, 2)?, v(2, 2)?, v(4, 2)?, v(6, 2)?]),
            _ => None,
        };
    }
    Some(match s.as_str() {
        "white" => [255, 255, 255, 255],
        "black" => [17, 17, 19, 255],
        "gray" | "grey" => [140, 140, 148, 255],
        "red" => [235, 64, 52, 255],
        "orange" => [255, 149, 0, 255],
        "yellow" => [255, 214, 10, 255],
        "green" => [52, 199, 89, 255],
        "teal" => [48, 176, 199, 255],
        "cyan" => [50, 173, 230, 255],
        "blue" => [10, 132, 255, 255],
        "navy" => [20, 40, 110, 255],
        "brown" => [162, 132, 94, 255],
        "purple" => [175, 82, 222, 255],
        "pink" => [255, 55, 95, 255],
        _ => return None,
    })
}

fn default_style(kind: Kind, scale: f32) -> Style {
    let (font, bg, color, stroke) = match kind {
        Kind::Text => (32.0, Background::None, [255, 255, 255, 255], 0.0),
        Kind::Label => (18.0, Background::None, [250, 250, 250, 255], 0.0),
        Kind::Card | Kind::Table | Kind::Grid => (16.0, Background::Dark, [250, 250, 250, 255], 0.0),
        Kind::Counter | Kind::Scoreboard => (20.0, Background::Dark, [250, 250, 250, 255], 0.0),
        Kind::Highlight => (16.0, Background::None, [255, 214, 10, 255], 0.0),
        Kind::Arrow | Kind::Line | Kind::Rect | Kind::Circle | Kind::Path => (16.0, Background::None, [255, 214, 10, 255], 4.0),
    };
    Style {
        font_size: font * scale,
        weight: if matches!(kind, Kind::Text) { Weight::SemiBold } else { Weight::Medium },
        color,
        background: bg,
        opacity: if kind == Kind::Highlight { 0.35 } else { 1.0 },
        align: if matches!(kind, Kind::Text | Kind::Label) { Align::Center } else { Align::Left },
        stroke: stroke * scale,
        auto_ink: matches!(kind, Kind::Text | Kind::Label),
    }
}

/// Style of the on-screen reply: a dark pill with white text.
pub fn reply_style() -> Style {
    Style { font_size: 15.0, weight: Weight::Medium, color: [250, 250, 250, 255], background: Background::Dark, opacity: 1.0, align: Align::Center, stroke: 0.0, auto_ink: false }
}

fn f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}
fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

/// The authoritative canvas state (lives in the orchestrator, shared with
/// agent threads).
#[derive(Default, Debug)]
pub struct Canvas {
    pub elements: Vec<Element>,
    next: u32,
    /// Recently removed elements, newest last (RAM only), so \"put it back\"
    /// restores the same element at the same place.
    pub removed: Vec<Element>,
}

/// Removed elements kept for restoring.
const REMOVED_KEPT: usize = 8;

/// How long a reply stays readable after it is written: about three words
/// a second plus 1.5 s to notice it, never under 5 s or over 20 s.
pub fn reply_dwell_secs(text: &str) -> f64 {
    let words = text.split_whitespace().count() as f64;
    (1.5 + words / 3.0).clamp(5.0, 20.0)
}

/// Split a long reply into pages that fit the reply pill (whole sentences
/// where possible), so a long answer never grows past the screen.
pub fn paginate_reply(text: &str, max_chars: usize) -> Vec<String> {
    let text = text.trim();
    if text.chars().count() <= max_chars {
        return vec![text.to_string()];
    }
    let mut pages = vec![];
    let mut cur = String::new();
    // Sentences, then words for anything still too long.
    let mut pieces: Vec<String> = vec![];
    let mut s = String::new();
    for ch in text.chars() {
        s.push(ch);
        if matches!(ch, '.' | '!' | '?' | '\n') {
            pieces.push(std::mem::take(&mut s));
        }
    }
    if !s.trim().is_empty() {
        pieces.push(s);
    }
    for p in pieces {
        let p = p.trim().to_string();
        if p.is_empty() {
            continue;
        }
        if cur.chars().count() + p.chars().count() < max_chars {
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(&p);
            continue;
        }
        if !cur.is_empty() {
            pages.push(std::mem::take(&mut cur));
        }
        if p.chars().count() <= max_chars {
            cur = p;
        } else {
            for w in p.split_whitespace() {
                if cur.chars().count() + w.chars().count() >= max_chars && !cur.is_empty() {
                    pages.push(std::mem::take(&mut cur));
                }
                if !cur.is_empty() {
                    cur.push(' ');
                }
                cur.push_str(w);
            }
        }
    }
    if !cur.is_empty() {
        pages.push(cur);
    }
    pages
}

impl Canvas {
    pub fn get(&self, id: &str) -> Option<&Element> {
        self.elements.iter().find(|e| e.id == id)
    }

    /// Create or update an element from a `canvas_draw` tool input.
    /// Coordinates and sizes in the input are screenshot pixels.
    pub fn apply_draw(&mut self, input: &Value, map: &CoordMap, now_ms: u64) -> Result<(Element, bool), String> {
        let sx = map.sx() as f32;
        let sy = map.sy() as f32;
        let pt = |x: f64, y: f64| -> (f32, f32) {
            // Annotations may sit slightly off-screen; don't reject, map linearly.
            (map.source.x as f32 + x as f32 * sx, map.source.y as f32 + y as f32 * sy)
        };
        let id_in = s(input, "id").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        // "Put it back": a removed element comes back as it was, where it was
        // (and stays: a restored element has no expiry unless one is given).
        if let Some(id) = &id_in {
            if !self.elements.iter().any(|e| &e.id == id) {
                if let Some(i) = self.removed.iter().position(|e| &e.id == id) {
                    if self.elements.len() >= MAX_ELEMENTS {
                        return Err(format!("the canvas already has {MAX_ELEMENTS} elements; remove some first"));
                    }
                    let mut e = self.removed.remove(i);
                    e.expires_at_ms = None;
                    e.version += 1;
                    self.elements.push(e);
                }
            }
        }
        let existing = id_in.as_ref().and_then(|id| self.elements.iter().position(|e| &e.id == id));
        let created = existing.is_none();
        let mut e = match existing {
            Some(i) => self.elements[i].clone(),
            None => {
                if self.elements.len() >= MAX_ELEMENTS {
                    return Err(format!("the canvas already has {MAX_ELEMENTS} elements; remove some first"));
                }
                let kind = Kind::parse(s(input, "kind").ok_or("new elements need a 'kind'")?)?;
                self.next += 1;
                let id = id_in.clone().unwrap_or_else(|| format!("{}{}", kind.prefix(), self.next));
                Element {
                    id,
                    kind,
                    x: 0.0,
                    y: 0.0,
                    w: 0.0,
                    h: 0.0,
                    x2: f32::NAN,
                    y2: f32::NAN,
                    points: vec![],
                    text: String::new(),
                    title: String::new(),
                    rows: vec![],
                    scores: vec![],
                    value: 0.0,
                    style: default_style(kind, sx),
                    anchor: Anchor::Screen,
                    expires_at_ms: None,
                    version: 0, hold: false,
                }
            }
        };
        if let Some(k) = s(input, "kind") {
            let k = Kind::parse(k)?;
            if !created && k != e.kind {
                e.kind = k;
            }
        }
        let had_pos = input.get("x").is_some() || input.get("y").is_some();
        if had_pos && e.anchor == Anchor::Hud {
            // Moving the reply onto the screen: it becomes a normal element.
            e.anchor = Anchor::Screen;
            e.style.font_size *= sy;
            e.style.align = Align::Center;
        }
        if let (Some(x), Some(y)) = (f(input, "x"), f(input, "y")) {
            (e.x, e.y) = pt(x, y);
        } else if let Some(x) = f(input, "x") {
            e.x = pt(x, 0.0).0;
        } else if let Some(y) = f(input, "y") {
            e.y = pt(0.0, y).1;
        }
        if let Some(w) = f(input, "w") {
            e.w = (w as f32 * sx).max(1.0);
        }
        if let Some(h) = f(input, "h") {
            e.h = (h as f32 * sy).max(1.0);
        }
        if let (Some(x), Some(y)) = (f(input, "to_x"), f(input, "to_y")) {
            (e.x2, e.y2) = pt(x, y);
        }
        if let Some(arr) = input.get("points").and_then(Value::as_array) {
            e.points = arr
                .iter()
                .take(400)
                .filter_map(|p| {
                    let a = p.as_array()?;
                    Some(pt(a.first()?.as_f64()?, a.get(1)?.as_f64()?))
                })
                .collect();
        }
        if let Some(t) = s(input, "text") {
            e.text = t.chars().take(600).collect();
        }
        if let Some(t) = s(input, "title") {
            e.title = t.chars().take(120).collect();
        }
        if let Some(rows) = input.get("rows").and_then(Value::as_array) {
            e.rows =
                rows.iter()
                    .take(14)
                    .map(|r| match r {
                        Value::Array(c) => c.iter().take(8).map(|v| if v.is_null() { String::new() } else { v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()) }).collect(),
                        // A row sent as one string: "X | O | X" or "Mari, Orange".
                        Value::String(t) => t.split(if t.contains('|') { '|' } else { ',' }).take(8).map(|c| c.trim().to_string()).collect(),
                        _ => vec![],
                    })
                    .collect();
        }
        if let Some(sc) = input.get("scores").and_then(Value::as_array) {
            e.scores = sc.iter().take(12).filter_map(|p| Some((s(p, "name")?.to_string(), f(p, "score").unwrap_or(0.0)))).collect();
        }
        if let Some(v) = f(input, "value") {
            e.value = v;
        }
        if let Some(d) = f(input, "add") {
            e.value += d;
        }
        if let Some(st) = input.get("style") {
            if let Some(v) = f(st, "font_size") {
                let k = if e.anchor == Anchor::Hud { 1.0 } else { sy };
                e.style.font_size = (v as f32 * k).clamp(6.0, 400.0);
            }
            if let Some(v) = s(st, "weight") {
                e.style.weight = match v.to_ascii_lowercase().as_str() {
                    "regular" | "normal" | "light" => Weight::Regular,
                    "medium" => Weight::Medium,
                    "semibold" => Weight::SemiBold,
                    "bold" | "heavy" | "black" => Weight::Bold,
                    other => return Err(format!("unknown weight '{other}'")),
                };
            }
            if let Some(v) = s(st, "color") {
                e.style.color = parse_color(v).ok_or_else(|| format!("unknown color '{v}'"))?;
                e.style.auto_ink = false;
            }
            if let Some(v) = s(st, "background") {
                e.style.background = match v.to_ascii_lowercase().as_str() {
                    "none" | "transparent" => Background::None,
                    "dark" => Background::Dark,
                    "light" => Background::Light,
                    other => Background::Color(parse_color(other).ok_or_else(|| format!("unknown background '{other}'"))?),
                };
            }
            if let Some(v) = f(st, "opacity") {
                e.style.opacity = (v as f32).clamp(0.05, 1.0);
            }
            if let Some(v) = s(st, "align") {
                e.style.align = match v.to_ascii_lowercase().as_str() {
                    "left" => Align::Left,
                    "right" => Align::Right,
                    _ => Align::Center,
                };
            }
            if let Some(v) = f(st, "stroke_width") {
                e.style.stroke = (v as f32 * sx).clamp(1.0, 60.0);
            }
        }
        if let Some(a) = input.get("anchor") {
            match s(a, "type").unwrap_or("screen") {
                "screen" => {
                    if e.anchor == Anchor::Hud && !had_pos {
                        return Err("give x and y to move the reply onto the screen".into());
                    }
                    e.anchor = Anchor::Screen
                }
                "window" => e.anchor = Anchor::Window { title: s(a, "window_title").ok_or("window anchors need 'window_title'")?.to_string() },
                "object" => {
                    let r = a.get("object").and_then(Value::as_array).ok_or("object anchors need 'object': [x0, y0, x1, y1]")?;
                    if r.len() != 4 {
                        return Err("'object' must be [x0, y0, x1, y1]".into());
                    }
                    let n: Vec<f64> = r.iter().filter_map(Value::as_f64).collect();
                    if n.len() != 4 {
                        return Err("'object' values must be numbers".into());
                    }
                    let (x0, y0) = pt(n[0].min(n[2]), n[1].min(n[3]));
                    let (x1, y1) = pt(n[0].max(n[2]), n[1].max(n[3]));
                    let rect = Rect::new(x0 as i32, y0 as i32, (x1 - x0).max(4.0) as i32, (y1 - y0).max(4.0) as i32);
                    if !had_pos {
                        // Default placement: centred just above the object.
                        e.x = rect.x as f32 + rect.w as f32 / 2.0;
                        e.y = rect.y as f32 - e.style.font_size * 2.2;
                        e.style.align = Align::Center;
                    }
                    let tracked = a.get("track").and_then(Value::as_bool).unwrap_or(true);
                    e.anchor = Anchor::Object { rect, offset: (e.x - rect.x as f32, e.y - rect.y as f32), tracked };
                }
                other => return Err(format!("unknown anchor type '{other}'")),
            }
        } else if had_pos {
            if let Anchor::Object { rect, tracked, .. } = e.anchor.clone() {
                e.anchor = Anchor::Object { rect, offset: (e.x - rect.x as f32, e.y - rect.y as f32), tracked };
            }
        }
        if let Some(d) = f(input, "duration_s") {
            e.expires_at_ms = (d > 0.0).then(|| now_ms + (d * 1000.0) as u64);
        }
        if e.kind == Kind::Grid && e.rows.is_empty() {
            // A blank 3x3 board unless told otherwise.
            e.rows = vec![vec![String::new(); 3]; 3];
        }
        self.validate(&e)?;
        e.version += 1;
        match existing {
            Some(i) => self.elements[i] = e.clone(),
            None => self.elements.push(e.clone()),
        }
        Ok((e, created))
    }

    fn validate(&self, e: &Element) -> Result<(), String> {
        match e.kind {
            Kind::Text | Kind::Label if e.text.trim().is_empty() => Err(format!("{} needs 'text'", e.kind.name())),
            Kind::Arrow | Kind::Line if !e.x2.is_finite() || (e.x - e.x2).abs() + (e.y - e.y2).abs() < 2.0 => Err(format!("{} needs x, y and to_x, to_y", e.kind.name())),
            Kind::Rect | Kind::Circle | Kind::Highlight if e.w < 2.0 || e.h < 2.0 => Err(format!("{} needs w and h", e.kind.name())),
            Kind::Path if e.points.len() < 2 => Err("path needs at least two points".into()),
            Kind::Table if e.rows.is_empty() => Err("a table needs rows: an array of rows, each an array of cell strings, the first row being the header".into()),
            Kind::Scoreboard if e.scores.is_empty() => Err("scoreboard needs 'scores'".into()),
            _ => Ok(()),
        }
    }

    /// Show `text` as Glide's on-screen reply (a fresh reply, default style).
    /// Returns the element to display.
    pub fn set_reply(&mut self, text: &str, fresh: bool) -> Element {
        let text: String = text.trim().chars().take(600).collect();
        if let Some(e) = self.elements.iter_mut().find(|e| e.id == REPLY_ID) {
            if fresh || e.anchor != Anchor::Hud || !e.kind.is_textual() {
                e.kind = Kind::Text;
                e.anchor = Anchor::Hud;
                e.style = reply_style();
                e.x = 0.0;
                e.y = 0.0;
                e.w = 0.0;
                e.expires_at_ms = None;
            }
            e.text = text;
            e.version += 1;
            return e.clone();
        }
        let e = Element {
            id: REPLY_ID.into(),
            kind: Kind::Text,
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
            x2: f32::NAN,
            y2: f32::NAN,
            points: vec![],
            text,
            title: String::new(),
            rows: vec![],
            scores: vec![],
            value: 0.0,
            style: reply_style(),
            anchor: Anchor::Hud,
            expires_at_ms: None,
            version: 1, hold: false,
        };
        self.elements.push(e.clone());
        e
    }

    fn keep_removed(&mut self, e: Element) {
        if e.id == REPLY_ID {
            return;
        }
        self.removed.retain(|r| r.id != e.id);
        self.removed.push(e);
        if self.removed.len() > REMOVED_KEPT {
            self.removed.remove(0);
        }
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let Some(i) = self.elements.iter().position(|e| e.id == id) else { return false };
        let e = self.elements.remove(i);
        self.keep_removed(e);
        true
    }

    pub fn clear(&mut self) -> usize {
        let n = self.elements.len();
        for e in std::mem::take(&mut self.elements) {
            self.keep_removed(e);
        }
        n
    }

    /// Pin (or unpin) the reply so it is not erased. Returns it if present.
    pub fn hold_reply(&mut self, hold: bool) -> Option<Element> {
        let e = self.elements.iter_mut().find(|e| e.id == REPLY_ID)?;
        e.hold = hold;
        e.version += 1;
        Some(e.clone())
    }

    /// Remove expired elements; returns their ids.
    pub fn expire(&mut self, now_ms: u64) -> Vec<String> {
        let gone: Vec<String> = self.elements.iter().filter(|e| e.expires_at_ms.map(|t| now_ms >= t).unwrap_or(false)).map(|e| e.id.clone()).collect();
        for id in &gone {
            self.remove(id);
        }
        gone
    }

    /// Move a tracked object's rectangle; the element follows. Returns the
    /// updated element.
    pub fn move_object(&mut self, id: &str, rect: Rect) -> Option<Element> {
        let e = self.elements.iter_mut().find(|e| e.id == id)?;
        if let Anchor::Object { offset, tracked, .. } = e.anchor.clone() {
            e.x = rect.x as f32 + offset.0;
            e.y = rect.y as f32 + offset.1;
            e.anchor = Anchor::Object { rect, offset, tracked };
            e.version += 1;
            return Some(e.clone());
        }
        None
    }

    pub fn tracked(&self) -> Vec<(String, Rect)> {
        self.elements
            .iter()
            .filter_map(|e| match &e.anchor {
                Anchor::Object { rect, tracked: true, .. } => Some((e.id.clone(), *rect)),
                _ => None,
            })
            .collect()
    }

    /// One line per element, in screenshot coordinates, for Claude.
    pub fn summary(&self, map: &CoordMap) -> String {
        let removed = if self.removed.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = self.removed.iter().rev().take(5).map(|e| format!("{} ({}{})", e.id, e.kind.name(), if e.text.is_empty() { String::new() } else { format!(" \u{201C}{}\u{201D}", crate::actions::truncate(&e.text, 24)) })).collect();
            format!("\nRecently removed (canvas_draw with just the id puts one back where it was): {}.", list.join(", "))
        };
        if self.elements.is_empty() {
            return format!("The screen canvas is empty.{removed}");
        }
        let mp = |x: f32, y: f32| map.to_model(x as i32, y as i32);
        let mut out = String::from("Elements on the screen canvas (screenshot coordinates):\n");
        for e in &self.elements {
            let (x, y) = mp(e.x, e.y);
            let what = match e.kind {
                Kind::Text | Kind::Label => {
                    format!("\u{201C}{}\u{201D}", crate::actions::truncate(&e.text, 40))
                }
                Kind::Card => format!("\u{201C}{}\u{201D}", crate::actions::truncate(if e.title.is_empty() { &e.text } else { &e.title }, 40)),
                Kind::Counter => format!("{} = {}", e.title, fmt_num(e.value)),
                Kind::Scoreboard => e.scores.iter().map(|(n, v)| format!("{n} {}", fmt_num(*v))).collect::<Vec<_>>().join(", "),
                Kind::Table => format!("{} rows", e.rows.len()),
                Kind::Grid => format!("{}x{} board", e.rows.len(), e.rows.iter().map(|r| r.len()).max().unwrap_or(0)),
                Kind::Arrow | Kind::Line => {
                    let (x2, y2) = mp(e.x2, e.y2);
                    format!("to ({x2},{y2})")
                }
                Kind::Rect | Kind::Circle | Kind::Highlight => format!("{}x{}", (e.w / map.sx() as f32) as i32, (e.h / map.sy() as f32) as i32),
                Kind::Path => format!("{} points", e.points.len()),
            };
            let anchor = match &e.anchor {
                Anchor::Screen => String::new(),
                Anchor::Window { title } => format!(", follows window \u{201C}{}\u{201D}", crate::actions::truncate(title, 30)),
                Anchor::Object { tracked: true, .. } => ", tracks an on-screen object".into(),
                Anchor::Object { .. } => ", anchored to an object".into(),
                Anchor::Hud => String::new(),
            };
            if e.anchor == Anchor::Hud {
                out.push_str(&format!("- {} {} {what}: your last reply, shown under your mark, font {}\n", e.id, e.kind.name(), e.style.font_size.round()));
                continue;
            }
            let size = if e.kind.is_textual() { format!(", font {}", (e.style.font_size / map.sy() as f32).round()) } else { String::new() };
            out.push_str(&format!("- {} {} {what} at ({x},{y}){size}{anchor}\n", e.id, e.kind.name()));
        }
        out.push_str(removed.trim_start());
        out
    }
}

pub fn fmt_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.1}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map() -> CoordMap {
        CoordMap::new(Rect::new(0, 0, 1920, 1080), 1280, 720)
    }

    #[test]
    fn create_update_and_summarise_text() {
        let mut c = Canvas::default();
        let (e, created) = c.apply_draw(&json!({"kind":"text","text":"Yes, I can!","x":640,"y":300}), &map(), 0).unwrap();
        assert!(created);
        assert_eq!(e.id, "t1");
        assert_eq!((e.x, e.y), (960.0, 450.0)); // 1.5x scale
        assert_eq!(e.style.font_size, 48.0);
        // "Make that text bigger and bold"
        let (e2, created) = c.apply_draw(&json!({"id":"t1","style":{"font_size":64,"weight":"bold"}}), &map(), 0).unwrap();
        assert!(!created);
        assert_eq!(e2.text, "Yes, I can!");
        assert_eq!(e2.style.weight, Weight::Bold);
        assert_eq!(e2.style.font_size, 96.0);
        assert_eq!(e2.version, 2);
        let s = c.summary(&map());
        assert!(s.contains("t1 text \u{201C}Yes, I can!\u{201D} at (640,300), font 64"), "{s}");
    }

    #[test]
    fn shapes_need_geometry_and_scoreboards_update() {
        let mut c = Canvas::default();
        assert!(c.apply_draw(&json!({"kind":"arrow","x":10,"y":10}), &map(), 0).is_err());
        assert!(c.apply_draw(&json!({"kind":"rect","x":10,"y":10}), &map(), 0).is_err());
        assert!(c.apply_draw(&json!({"kind":"wiggle"}), &map(), 0).is_err());
        let (a, _) = c.apply_draw(&json!({"kind":"arrow","x":100,"y":100,"to_x":300,"to_y":200,"style":{"color":"red","stroke_width":6}}), &map(), 0).unwrap();
        assert_eq!(a.style.color, [235, 64, 52, 255]);
        assert_eq!(a.style.stroke, 9.0);
        let (sb, _) =
            c.apply_draw(&json!({"kind":"scoreboard","id":"score","title":"Rock paper scissors","scores":[{"name":"You","score":0},{"name":"Glide","score":0}],"x":1100,"y":40}), &map(), 0).unwrap();
        assert_eq!(sb.id, "score");
        c.apply_draw(&json!({"id":"score","scores":[{"name":"You","score":1},{"name":"Glide","score":0}]}), &map(), 0).unwrap();
        assert!(c.summary(&map()).contains("You 1, Glide 0"));
        let (n, _) = c.apply_draw(&json!({"kind":"counter","title":"Push-ups","value":3,"x":10,"y":10}), &map(), 0).unwrap();
        c.apply_draw(&json!({"id": n.id, "add": 2}), &map(), 0).unwrap();
        assert_eq!(c.get(&n.id).unwrap().value, 5.0);
        assert!(c.remove("score"));
        assert!(!c.remove("score"));
        assert_eq!(c.clear(), 2);
    }

    #[test]
    fn object_anchor_places_label_above_and_follows() {
        let mut c = Canvas::default();
        let (l, _) = c.apply_draw(&json!({"kind":"label","text":"Ryan","anchor":{"type":"object","object":[400,200,500,400]}}), &map(), 0).unwrap();
        // Object 600..750 x 300..600 on the desktop; label centred above it.
        assert_eq!(l.x, 675.0);
        assert!(l.y < 300.0);
        assert_eq!(c.tracked().len(), 1);
        let moved = c.move_object(&l.id, Rect::new(700, 320, 150, 300)).unwrap();
        assert_eq!(moved.x, 775.0);
        assert_eq!(moved.y, l.y + 20.0);
    }

    #[test]
    fn colors_and_expiry() {
        assert_eq!(parse_color("#fff"), Some([255, 255, 255, 255]));
        assert_eq!(parse_color("#11223380"), Some([17, 34, 51, 128]));
        assert_eq!(parse_color("nope"), None);
        let mut c = Canvas::default();
        c.apply_draw(&json!({"kind":"text","text":"hi","x":1,"y":1,"duration_s":2}), &map(), 1000).unwrap();
        assert!(c.expire(2000).is_empty());
        assert_eq!(c.expire(3000), vec!["t1".to_string()]);
    }

    #[test]
    fn reply_is_an_editable_element_under_the_mark() {
        let mut c = Canvas::default();
        let r = c.set_reply("Yes, I can hear you", true);
        assert_eq!((r.id.as_str(), r.anchor.clone()), (REPLY_ID, Anchor::Hud));
        assert!(c.summary(&map()).contains("your last reply"));
        // "Make it red": Claude edits the reply; font stays logical px.
        let (e, created) = c.apply_draw(&json!({"id":"reply","style":{"color":"red","font_size":20}}), &map(), 0).unwrap();
        assert!(!created);
        assert_eq!(e.style.color, [235, 64, 52, 255]);
        assert_eq!(e.style.font_size, 20.0);
        assert_eq!(e.anchor, Anchor::Hud);
        // A fresh reply resets the style; a continued one keeps it.
        assert_eq!(c.set_reply("Opening", false).style.color, [235, 64, 52, 255]);
        assert_eq!(c.set_reply("Done.", true).style, reply_style());
        // Moving it with coordinates makes it a normal screen element.
        let (m, _) = c.apply_draw(&json!({"id":"reply","x":100,"y":100}), &map(), 0).unwrap();
        assert_eq!(m.anchor, Anchor::Screen);
        assert_eq!(m.style.font_size, 22.5);
        // Labels default to bare ink that adapts to the background.
        let (l, _) = c.apply_draw(&json!({"kind":"label","text":"Luke","x":10,"y":10}), &map(), 0).unwrap();
        assert!(l.style.auto_ink && l.style.background == Background::None);
        let (l, _) = c.apply_draw(&json!({"id": l.id, "style":{"color":"blue"}}), &map(), 0).unwrap();
        assert!(!l.style.auto_ink);
    }

    #[test]
    fn a_removed_label_comes_back_where_it_was_and_others_survive() {
        // Research fixture F4: East pinned, North removed, "put North back
        // and keep it": North returns at the same place, East untouched.
        let mut c = Canvas::default();
        let m = CoordMap::new(Rect::new(0, 0, 1280, 720), 1280, 720);
        c.apply_draw(&json!({"id":"east","kind":"label","text":"East","x":1100,"y":40}), &m, 0).unwrap();
        c.apply_draw(&json!({"id":"north","kind":"label","text":"North","x":120,"y":40,"duration_s":30}), &m, 0).unwrap();
        let before = c.get("north").unwrap().clone();
        assert!(c.remove("north"));
        assert!(c.get("east").is_some(), "only North went");
        assert!(c.summary(&m).contains("Recently removed") && c.summary(&m).contains("north"));
        let (e, _) = c.apply_draw(&json!({"id":"north"}), &m, 1000).unwrap();
        assert_eq!((e.x, e.y, e.text.as_str()), (before.x, before.y, "North"));
        assert_eq!(e.expires_at_ms, None, "kept: no expiry unless asked");
        assert!(c.get("east").is_some());
        assert!(!c.summary(&m).contains("Recently removed"));
    }

    #[test]
    fn grids_tables_and_lenient_rows() {
        let mut c = Canvas::default();
        let m = CoordMap::new(Rect::new(0, 0, 1280, 720), 1280, 720);
        // "Draw a blank tic-tac-toe board": no rows needed.
        let (g, _) = c.apply_draw(&json!({"kind":"grid","x":640,"y":200}), &m, 0).unwrap();
        assert_eq!(g.rows, vec![vec![String::new(); 3]; 3]);
        // Rows sent as strings, nulls as empty cells.
        let (t, _) = c.apply_draw(&json!({"kind":"table","rows":["Name | Team", "Mari | Orange", "Muhammad | Green"]}), &m, 0).unwrap();
        assert_eq!(t.rows[2], vec!["Muhammad".to_string(), "Green".to_string()]);
        let (b, _) = c.apply_draw(&json!({"kind":"grid","rows":[["X",null,"O"],[null,"X",null],["O",null,null]]}), &m, 0).unwrap();
        assert_eq!(b.rows[0], vec!["X".to_string(), String::new(), "O".to_string()]);
        // A table with nothing in it is a clear error for Claude, not a crash.
        let err = c.apply_draw(&json!({"kind":"table"}), &m, 0).unwrap_err();
        assert!(err.contains("array of rows"), "{err}");
    }

    #[test]
    fn replies_get_reading_time_and_long_ones_are_paged() {
        assert_eq!(reply_dwell_secs("Done."), 5.0);
        assert!((reply_dwell_secs(&"word ".repeat(30)) - 11.5).abs() < 1e-9);
        assert_eq!(reply_dwell_secs(&"word ".repeat(300)), 20.0);
        let long = "The pilot starts on 8 April 2027. It runs on weekdays from 07:00 to 19:00. On Wednesdays it opens at 09:00 instead. The fare is one credit after noon and free in the morning, per the dated correction, which overrides both earlier notices.";
        let pages = paginate_reply(long, 120);
        assert!(pages.len() >= 2 && pages.iter().all(|p| p.chars().count() <= 120), "{pages:?}");
        assert_eq!(pages.join(" "), long, "nothing lost or reordered");
        assert_eq!(paginate_reply("Short.", 120), vec!["Short.".to_string()]);
    }
}
