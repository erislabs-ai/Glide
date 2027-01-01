//! Experimental incremental intent execution.
//!
//! While the user is still speaking, Deepgram streams partial transcripts.
//! This module decides, without any model call, which *stable, complete,
//! reversible* commands can start early ("open YouTube", "switch to Chrome"),
//! holds each briefly so a correction can cancel it before anything happens,
//! and handles corrections ("open Spotify... actually, YouTube") by cancelling
//! held actions or undoing Glide's own speculative ones. At the end of the
//! utterance it reports what was done and what is left for Claude.
//!
//! Safety by construction: only a fixed whitelist of reversible intents
//! (open a known app or website, switch to a window) can ever run early.
//! Anything else, and anything negated, questioned or unknown, waits for the
//! normal pipeline.

use std::collections::HashMap;

#[derive(Clone, Copy, Debug)]
pub struct IncConfig {
    /// An interim word counts as stable after staying unchanged this long.
    pub stable_ms: u64,
    /// The last clause counts as complete after no new words for this long.
    pub pause_ms: u64,
    /// Hold before executing, so "actually..." can cancel for free.
    pub hold_ms: u64,
}

impl Default for IncConfig {
    fn default() -> Self {
        IncConfig { stable_ms: 350, pause_ms: 450, hold_ms: 300 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// `launch` is what to hand to ShellExecute.
    App { name: String, launch: String },
    Site { name: String, url: String },
    Window { title: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Intent {
    pub target: Target,
    /// A search this opens ("the weeknd" for YouTube results).
    pub query: Option<String>,
    /// What is still left for Claude after the local step ("play the first
    /// matching video").
    pub follow: Option<String>,
}

impl Intent {
    pub fn name(&self) -> &str {
        match &self.target {
            Target::App { name, .. } | Target::Site { name, .. } => name,
            Target::Window { title } => title,
        }
    }
    pub fn key(&self) -> String {
        self.name().to_lowercase()
    }
    pub fn is_switch(&self) -> bool {
        matches!(self.target, Target::Window { .. })
    }
    /// What to pass to the platform's `open`.
    pub fn launch(&self) -> &str {
        match &self.target {
            Target::App { launch, .. } => launch,
            Target::Site { url, .. } => url,
            Target::Window { title } => title,
        }
    }
    pub fn label(&self) -> String {
        if let Some(q) = &self.query {
            return format!("Searching {} for {q}", self.name());
        }
        if self.is_switch() {
            format!("Switching to {}", self.name())
        } else {
            format!("Opening {}", self.name())
        }
    }
    pub fn past(&self) -> String {
        if let Some(q) = &self.query {
            return format!("opened {} search results for \u{201C}{q}\u{201D}", self.name());
        }
        if self.is_switch() {
            format!("switched to {}", self.name())
        } else {
            format!("opened {}", self.name())
        }
    }
}

// ------------------------------------------------------------ parsing ---

const APPS: &[(&str, &str, &str)] = &[
    ("spotify", "Spotify", "spotify:"),
    ("notepad", "Notepad", "notepad"),
    ("chrome", "Chrome", "chrome"),
    ("google chrome", "Chrome", "chrome"),
    ("edge", "Edge", "msedge"),
    ("microsoft edge", "Edge", "msedge"),
    ("firefox", "Firefox", "firefox"),
    ("calculator", "Calculator", "calc"),
    ("calc", "Calculator", "calc"),
    ("paint", "Paint", "mspaint"),
    ("word", "Word", "winword"),
    ("microsoft word", "Word", "winword"),
    ("excel", "Excel", "excel"),
    ("powerpoint", "PowerPoint", "powerpnt"),
    ("outlook", "Outlook", "outlook"),
    ("settings", "Settings", "ms-settings:"),
    ("windows settings", "Settings", "ms-settings:"),
    ("file explorer", "File Explorer", "explorer"),
    ("explorer", "File Explorer", "explorer"),
    ("my files", "File Explorer", "explorer"),
    ("task manager", "Task Manager", "taskmgr"),
    ("vs code", "VS Code", "code"),
    ("visual studio code", "VS Code", "code"),
    ("discord", "Discord", "discord:"),
    ("slack", "Slack", "slack:"),
    ("microsoft teams", "Teams", "msteams:"),
    ("teams", "Teams", "msteams:"),
    ("zoom", "Zoom", "zoommtg:"),
    ("whatsapp", "WhatsApp", "whatsapp:"),
    ("telegram", "Telegram", "tg:"),
    ("steam", "Steam", "steam:"),
    ("vlc", "VLC", "vlc"),
    ("photos", "Photos", "ms-photos:"),
    ("camera", "Camera", "microsoft.windows.camera:"),
    ("microsoft store", "Microsoft Store", "ms-windows-store:"),
    ("store", "Microsoft Store", "ms-windows-store:"),
    ("terminal", "Terminal", "wt"),
    ("command prompt", "Command Prompt", "cmd"),
    ("powershell", "PowerShell", "powershell"),
    ("snipping tool", "Snipping Tool", "snippingtool"),
    ("clock", "Clock", "ms-clock:"),
    ("calendar app", "Calendar", "outlookcal:"),
];

const SITES: &[(&str, &str, &str)] = &[
    ("youtube", "YouTube", "https://www.youtube.com"),
    ("yt", "YouTube", "https://www.youtube.com"),
    ("you tube", "YouTube", "https://www.youtube.com"),
    ("gmail", "Gmail", "https://mail.google.com"),
    ("google", "Google", "https://www.google.com"),
    ("google docs", "Google Docs", "https://docs.google.com"),
    ("google drive", "Google Drive", "https://drive.google.com"),
    ("google calendar", "Google Calendar", "https://calendar.google.com"),
    ("google maps", "Google Maps", "https://maps.google.com"),
    ("maps", "Google Maps", "https://maps.google.com"),
    ("netflix", "Netflix", "https://www.netflix.com"),
    ("twitter", "X", "https://x.com"),
    ("x", "X", "https://x.com"),
    ("facebook", "Facebook", "https://www.facebook.com"),
    ("instagram", "Instagram", "https://www.instagram.com"),
    ("reddit", "Reddit", "https://www.reddit.com"),
    ("github", "GitHub", "https://github.com"),
    ("wikipedia", "Wikipedia", "https://www.wikipedia.org"),
    ("amazon", "Amazon", "https://www.amazon.com"),
    ("linkedin", "LinkedIn", "https://www.linkedin.com"),
    ("twitch", "Twitch", "https://www.twitch.tv"),
    ("claude", "Claude", "https://claude.ai"),
];

const FILLERS: &[&str] = &[
    "um", "uh", "erm", "hmm", "okay", "ok", "so", "hey", "glide", "please", "can you", "could you", "would you", "will you", "can u", "i want to", "i'd like to", "id like to", "let's", "lets", "go ahead and", "just", "and", "then", "also", "now", "quickly", "alright", "right",
];

const TRAILING: &[&str] = &["please", "for me", "now", "thanks", "thank you", "app", "application", "website", "site", "page", "web site", "real quick", "quickly"];

fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let keep_dot = c == '.' && i > 0 && i + 1 < chars.len() && chars[i - 1].is_alphanumeric() && chars[i + 1].is_alphanumeric();
        if c.is_alphanumeric() || c == '\'' || keep_dot || c == '-' {
            out.extend(c.to_lowercase());
        } else {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_prefixes(mut s: &str, list: &[&str]) -> String {
    loop {
        let before = s;
        for p in list {
            if s == *p {
                return String::new();
            }
            if let Some(rest) = s.strip_prefix(p).and_then(|r| r.strip_prefix(' ')) {
                s = rest;
            }
        }
        if s == before {
            return s.to_string();
        }
    }
}

fn strip_suffixes(mut s: String, list: &[&str]) -> String {
    loop {
        let before = s.clone();
        for p in list {
            if s == *p {
                return String::new();
            }
            if let Some(rest) = s.strip_suffix(p).and_then(|r| r.strip_suffix(' ')) {
                s = rest.to_string();
            }
        }
        if s == before {
            return s;
        }
    }
}

fn looks_like_domain(t: &str) -> bool {
    if t.contains(' ') || !t.contains('.') {
        return false;
    }
    let tld = t.rsplit('.').next().unwrap_or("");
    (2..=6).contains(&tld.len()) && tld.chars().all(|c| c.is_ascii_alphabetic()) && t.split('.').all(|p| !p.is_empty())
}

fn resolve_open(target: &str) -> Option<Target> {
    let t = strip_prefixes(target, &["the", "my", "up", "a", "new"]);
    let t = strip_suffixes(t, TRAILING);
    if t.is_empty() {
        return None;
    }
    if let Some((_, n, u)) = SITES.iter().find(|(k, _, _)| *k == t) {
        return Some(Target::Site { name: n.to_string(), url: u.to_string() });
    }
    if let Some((_, n, l)) = APPS.iter().find(|(k, _, _)| *k == t) {
        return Some(Target::App { name: n.to_string(), launch: l.to_string() });
    }
    if looks_like_domain(&t) {
        let name = t.trim_start_matches("www.").to_string();
        return Some(Target::Site { url: format!("https://{t}"), name });
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verb {
    Open,
    Switch,
}

const VERBS: &[(&str, Verb)] = &[
    ("open up", Verb::Open),
    ("open", Verb::Open),
    ("launch", Verb::Open),
    ("start", Verb::Open),
    ("run", Verb::Open),
    ("bring up", Verb::Open),
    ("pull up", Verb::Open),
    ("go to", Verb::Open),
    ("navigate to", Verb::Open),
    ("take me to", Verb::Open),
    ("show me", Verb::Open),
    ("switch to", Verb::Switch),
    ("switch over to", Verb::Switch),
    ("go back to", Verb::Switch),
    ("jump to", Verb::Switch),
];

fn split_verb(s: &str) -> Option<(Verb, String)> {
    VERBS.iter().find_map(|(v, kind)| if s == *v { Some((*kind, String::new())) } else { s.strip_prefix(v).and_then(|r| r.strip_prefix(' ')).map(|r| (*kind, r.to_string())) })
}

fn verb_word(v: Verb) -> &'static str {
    match v {
        Verb::Open => "open",
        Verb::Switch => "switch to",
    }
}

/// Parse one clause into a speculative-safe intent, or None.
pub fn parse_intent(clause: &str) -> Option<Intent> {
    parse_with_verb(clause).map(|(_, i)| i)
}

fn parse_with_verb(clause: &str) -> Option<(Verb, Intent)> {
    let n = normalize(clause);
    let n = strip_prefixes(&n, FILLERS);
    if n.starts_with("don't") || n.starts_with("dont") || n.starts_with("do not") || n.starts_with("never") || n.starts_with("not ") {
        return None;
    }
    let (verb, rest) = split_verb(&n)?;
    if rest.is_empty() {
        return None;
    }
    let target = match verb {
        Verb::Open => resolve_open(&rest)?,
        Verb::Switch => {
            let t = strip_suffixes(strip_prefixes(&rest, &["the", "my"]), &["please", "now", "window", "app", "tab"]);
            if t.chars().count() < 2 || t.split_whitespace().count() > 5 {
                return None;
            }
            // Prefer the proper name for known apps/sites.
            let title = APPS.iter().chain(SITES.iter()).find(|(k, _, _)| *k == t).map(|(_, n, _)| n.to_string()).unwrap_or(t);
            Target::Window { title }
        }
    };
    Some((verb, Intent { target, query: None, follow: None }))
}

/// Percent-encode a search query for a URL.
fn encode_query(q: &str) -> String {
    let mut out = String::new();
    for b in q.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Platform {
    YouTube,
    Spotify,
    Google,
}

const PLATFORM_WORDS: &[(&str, Platform)] = &[("youtube", Platform::YouTube), ("you tube", Platform::YouTube), ("yt", Platform::YouTube), ("spotify", Platform::Spotify), ("google", Platform::Google)];
const PLAY_VERBS: &[&str] = &["play", "put on", "watch", "listen to", "start playing"];
const SEARCH_VERBS: &[&str] = &["search for", "search", "look up", "look for", "find"];

fn media_intent(platform: Platform, query: &str, play: bool) -> Option<Intent> {
    let q = strip_suffixes(strip_prefixes(query, &["for", "the song", "the video", "some", "a video of", "videos of", "video of"]), TRAILING);
    let words = q.split_whitespace().count();
    if q.chars().count() < 2 || words > 10 {
        return None;
    }
    let enc = encode_query(&q);
    let (name, url, follow) = match platform {
        Platform::YouTube => ("YouTube", format!("https://www.youtube.com/results?search_query={enc}"), play.then(|| format!("play the first video in the YouTube results that matches \u{201C}{q}\u{201D}"))),
        Platform::Spotify => ("Spotify", format!("spotify:search:{}", enc.replace('+', "%20")), play.then(|| format!("play the top Spotify result for \u{201C}{q}\u{201D}"))),
        Platform::Google => {
            if play {
                return None;
            }
            ("Google", format!("https://www.google.com/search?q={enc}"), None)
        }
    };
    let target = if platform == Platform::Spotify { Target::App { name: name.into(), launch: url } } else { Target::Site { name: name.into(), url } };
    Some(Intent { target, query: Some(q), follow })
}

/// "play the weeknd on youtube", "search youtube for cats", "google
/// weather in paris", "youtube lofi", "listen to drake on spotify".
fn parse_media(n: &str) -> Option<Intent> {
    // "<verb> <query> on <platform>"
    for (verbs, play) in [(PLAY_VERBS, true), (SEARCH_VERBS, false)] {
        for v in verbs.iter() {
            let Some(rest) = n.strip_prefix(v).and_then(|r| r.strip_prefix(' ')) else { continue };
            // "<verb> <platform> for <query>"
            for (w, p) in PLATFORM_WORDS {
                if let Some(q) = rest.strip_prefix(w).and_then(|r| r.strip_prefix(' ')) {
                    let q = q.strip_prefix("for ").unwrap_or(q);
                    return media_intent(*p, q, play);
                }
            }
            for (w, p) in PLATFORM_WORDS {
                for prep in ["on", "in", "from", "using"] {
                    if let Some(q) = rest.strip_suffix(w).and_then(|r| r.strip_suffix(' ')).and_then(|r| r.strip_suffix(prep)).and_then(|r| r.strip_suffix(' ')) {
                        return media_intent(*p, q, play);
                    }
                }
            }
        }
    }
    // "youtube <query>", "google <query>"
    for (w, p) in PLATFORM_WORDS {
        if let Some(q) = n.strip_prefix(w).and_then(|r| r.strip_prefix(' ')) {
            let q = strip_suffixes(q.to_string(), TRAILING);
            // "youtube yt", "google chrome": names, not searches.
            if q.is_empty() || resolve_open(&q).is_some() || resolve_open(&format!("{w} {q}")).is_some() {
                return None;
            }
            let (q, play) = match PLAY_VERBS.iter().find_map(|v| q.strip_prefix(v).and_then(|r| r.strip_prefix(' '))) {
                Some(r) => (r.to_string(), true),
                None => (q.strip_prefix("search for ").or_else(|| q.strip_prefix("for ")).unwrap_or(&q).to_string(), false),
            };
            return media_intent(*p, &q, play);
        }
    }
    None
}

/// A request that is only a name ("YouTube", "can you youtube yt",
/// "spotify please"): open it. Only on final transcripts.
fn parse_bare(n: &str) -> Option<Intent> {
    let t = strip_suffixes(n.to_string(), TRAILING);
    if t.is_empty() {
        return None;
    }
    if let Some(target) = resolve_open(&t) {
        return Some(Intent { target, query: None, follow: None });
    }
    // Every word names the same thing ("youtube yt").
    let targets: Vec<Target> = t.split_whitespace().filter_map(resolve_open).collect();
    if targets.len() == t.split_whitespace().count() && targets.windows(2).all(|w| w[0] == w[1]) {
        return targets.into_iter().next().map(|target| Intent { target, query: None, follow: None });
    }
    None
}

/// Richer parsing used on the final transcript: media/search commands and
/// bare names on top of [`parse_with_verb`].
fn parse_rich(clause: &str) -> Option<(Verb, Intent)> {
    let n = strip_prefixes(&normalize(clause), FILLERS);
    if n.starts_with("don't") || n.starts_with("dont") || n.starts_with("do not") || n.starts_with("never") || n.starts_with("not ") {
        return None;
    }
    if let Some(i) = parse_media(&n) {
        return Some((Verb::Open, i));
    }
    // "open youtube and search for cats" style requests reach here per clause.
    if let Some(rest) = split_verb(&n).filter(|(v, _)| *v == Verb::Open).map(|(_, r)| r) {
        if let Some(i) = parse_media(&rest) {
            return Some((Verb::Open, i));
        }
    }
    parse_with_verb(clause).or_else(|| parse_bare(&n).map(|i| (Verb::Open, i)))
}

/// Public for the final-transcript fast path and tests.
pub fn parse_intent_final(clause: &str) -> Option<Intent> {
    parse_rich(clause).map(|(_, i)| i)
}

/// "open youtube and play the weeknd" -> "play the weeknd on youtube": a
/// follow-up that names no platform goes to the one just opened.
pub fn merge_compound(text: &str) -> String {
    let clauses = split_clauses(text);
    let mut out: Vec<String> = vec![];
    let mut i = 0;
    while i < clauses.len() {
        let c = clauses[i].0.clone();
        if i + 1 < clauses.len() {
            let platform = parse_rich(&c).and_then(|(_, it)| match (&it.target, &it.query) {
                (Target::Site { name, .. }, None) if name == "YouTube" => Some("youtube"),
                (Target::Site { name, .. }, None) if name == "Google" => Some("google"),
                (Target::App { name, .. }, None) if name == "Spotify" => Some("spotify"),
                _ => None,
            });
            let next = strip_prefixes(&normalize(&clauses[i + 1].0), FILLERS);
            let is_follow = PLAY_VERBS.iter().chain(SEARCH_VERBS.iter()).any(|v| next.starts_with(&format!("{v} ")));
            let names_platform = PLATFORM_WORDS.iter().any(|(w, _)| next.split_whitespace().any(|x| x == *w));
            if let (Some(p), true, false) = (platform, is_follow, names_platform) {
                out.push(format!("{next} on {p}"));
                i += 2;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out.join(", ")
}

fn has_verb(clause: &str) -> bool {
    let n = strip_prefixes(&normalize(clause), FILLERS);
    split_verb(&n).is_some()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Correction {
    /// "actually" / "wait" alone: the next clause replaces the last action.
    Marker,
    /// "actually YouTube", "I mean open YouTube", "make that Notepad".
    Replace(String),
    /// "scratch that", "never mind", "cancel that" (+ optional new command).
    Cancel(String),
    /// "not Spotify" (cancel the action whose target matches).
    Negate(String),
}

const MARKERS: &[&str] = &["no wait", "actually", "i mean", "i meant", "make that", "or rather", "rather", "instead", "change that to", "sorry", "wait", "nope", "no"];
const CANCELS: &[&str] = &["scratch that", "never mind", "nevermind", "cancel that", "forget that", "forget it", "undo that"];

pub fn correction(clause: &str) -> Option<Correction> {
    let n = normalize(clause);
    let n = strip_prefixes(&n, &["um", "uh", "oh", "okay", "ok", "hmm", "and"]);
    for c in CANCELS {
        if n == *c {
            return Some(Correction::Cancel(String::new()));
        }
        if let Some(rest) = n.strip_prefix(c).and_then(|r| r.strip_prefix(' ')) {
            return Some(Correction::Cancel(rest.to_string()));
        }
    }
    if let Some(rest) = n.strip_prefix("not ") {
        return Some(Correction::Negate(rest.to_string()));
    }
    for m in MARKERS {
        if n == *m {
            return Some(Correction::Marker);
        }
        if let Some(rest) = n.strip_prefix(m).and_then(|r| r.strip_prefix(' ')) {
            let rest = strip_prefixes(rest, &["wait", "actually", "sorry", "no", "i mean", "let's", "lets", "make it"]);
            if rest.is_empty() {
                return Some(Correction::Marker);
            }
            if let Some(neg) = rest.strip_prefix("not ") {
                return Some(Correction::Negate(neg.to_string()));
            }
            // "no, thanks" or "sorry about that" are not corrections.
            if *m == "no" || *m == "sorry" || *m == "nope" {
                let candidate = parse_intent(&rest).is_some() || resolve_open(&rest).is_some();
                if !candidate {
                    return None;
                }
            }
            return Some(Correction::Replace(rest));
        }
    }
    None
}

const INNER_MARKERS: &[&str] = &[" actually ", " i mean ", " no wait ", " make that ", " or rather ", " scratch that ", " never mind ", " instead ", " not "];
const JOINERS: &[&str] = &[" and then ", " and also ", " after that ", " then ", " and "];

/// Split a transcript into clauses. Returns (clause, followed_by_boundary).
pub fn split_clauses(text: &str) -> Vec<(String, bool)> {
    // Hard boundaries: sentence punctuation (not dots inside domains), commas.
    let chars: Vec<char> = text.chars().collect();
    let mut pieces: Vec<(String, bool)> = vec![];
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let is_dot_boundary = c == '.' && !(i > 0 && i + 1 < chars.len() && chars[i - 1].is_alphanumeric() && chars[i + 1].is_alphanumeric());
        if matches!(c, ',' | ';' | '!' | '?' | '\u{2026}') || is_dot_boundary {
            pieces.push((std::mem::take(&mut cur), true));
        } else {
            cur.push(c);
        }
    }
    pieces.push((cur, false));
    // Soft boundaries inside each piece: joiners and correction markers.
    let mut out = vec![];
    for (piece, hard) in pieces {
        let mut parts: Vec<String> = vec![format!(" {} ", piece.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" "))];
        for m in INNER_MARKERS {
            parts = parts
                .into_iter()
                .flat_map(|p| {
                    let mut v = vec![];
                    let mut rest = p.as_str();
                    while let Some(i) = rest.find(m) {
                        v.push(format!("{} ", &rest[..i]));
                        rest = &rest[i + 1..]; // keep the marker word in the next part
                        v.push(String::new());
                        let last = v.pop().unwrap();
                        let _ = last;
                    }
                    v.push(rest.to_string());
                    v
                })
                .collect();
        }
        for j in JOINERS {
            parts = parts.into_iter().flat_map(|p| p.split(j).map(|x| format!(" {} ", x.trim())).collect::<Vec<_>>()).collect();
        }
        let parts: Vec<String> = parts.into_iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
        let n = parts.len();
        for (k, p) in parts.into_iter().enumerate() {
            out.push((p, k + 1 < n || hard));
        }
    }
    out
}

// ---------------------------------------------------------- stability ---

/// Tracks which words of the streaming transcript have settled.
#[derive(Default, Debug)]
pub struct Stabilizer {
    finals: String,
    words: Vec<(String, u64)>,
    last_change: u64,
}

impl Stabilizer {
    pub fn update(&mut self, finals: &str, interim: &str, now: u64) {
        if finals != self.finals {
            self.finals = finals.to_string();
            self.last_change = now;
        }
        let new: Vec<&str> = interim.split_whitespace().collect();
        let mut changed = new.len() != self.words.len();
        let mut words = Vec::with_capacity(new.len());
        for (i, w) in new.iter().enumerate() {
            match self.words.get(i) {
                Some((old, t)) if old == w && !changed => words.push((w.to_string(), *t)),
                _ => {
                    changed = true;
                    words.push((w.to_string(), now));
                }
            }
        }
        if changed {
            self.last_change = now;
        }
        self.words = words;
    }

    /// Finals plus the prefix of interim words unchanged for `stable_ms`.
    pub fn stable(&self, now: u64, stable_ms: u64) -> String {
        let mut s = self.finals.trim().to_string();
        for (w, t) in &self.words {
            if now.saturating_sub(*t) < stable_ms {
                break;
            }
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(w);
        }
        s
    }

    pub fn all(&self) -> String {
        let mut s = self.finals.trim().to_string();
        for (w, _) in &self.words {
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(w);
        }
        s
    }

    /// No new or changed words for `pause_ms`, and the stable text is the
    /// whole transcript.
    pub fn paused(&self, now: u64, pause_ms: u64, stable_ms: u64) -> bool {
        now.saturating_sub(self.last_change) >= pause_ms && self.stable(now, stable_ms) == self.all()
    }
}

// ------------------------------------------------------------ planner ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpState {
    Held { due: u64 },
    Running,
    Done,
    Failed,
    /// Cancelled before it ran (free).
    Cancelled,
    /// Ran, then undone (or undo requested while running).
    Undone,
}

#[derive(Clone, Debug)]
pub struct Op {
    pub id: u32,
    pub intent: Intent,
    pub clause: usize,
    pub state: OpState,
    pub undo_requested: bool,
}

impl Op {
    fn active(&self) -> bool {
        matches!(self.state, OpState::Held { .. } | OpState::Running | OpState::Done)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    Execute { id: u32, intent: Intent },
    /// Undo an action that already ran (or is running: undo when done).
    Undo { id: u32 },
    /// Drop a held action (it never ran).
    Cancel { id: u32 },
}

/// What is left for the normal pipeline after the utterance ended.
#[derive(Clone, Debug, PartialEq)]
pub struct Residual {
    /// Clauses not handled by speculation, joined (empty if none).
    pub remaining: String,
    /// The utterance was fully handled locally: no model call needed.
    pub fully_handled: bool,
    /// For Claude: what already happened.
    pub note: String,
    /// A short spoken confirmation when fully handled.
    pub speech: String,
}

#[derive(Default, Debug)]
pub struct Planner {
    pub cfg: IncConfig,
    /// Final-transcript mode: also parse searches, media and bare names.
    pub rich: bool,
    pub ops: Vec<Op>,
    next: u32,
    by_clause: HashMap<usize, u32>,
    applied: HashMap<usize, Vec<u32>>,
    consumed: Vec<bool>,
    armed_at: Option<usize>,
    pub undos: u32,
}

impl Planner {
    pub fn new(cfg: IncConfig) -> Self {
        Planner { cfg, ..Default::default() }
    }

    fn retract(&mut self, id: u32, out: &mut Vec<Cmd>) {
        if let Some(op) = self.ops.iter_mut().find(|o| o.id == id) {
            match op.state {
                OpState::Held { .. } => {
                    op.state = OpState::Cancelled;
                    out.push(Cmd::Cancel { id });
                }
                OpState::Running | OpState::Done => {
                    op.state = OpState::Undone;
                    op.undo_requested = true;
                    self.undos += 1;
                    out.push(Cmd::Undo { id });
                }
                _ => {}
            }
        }
    }

    fn last_active_before(&self, clause: usize) -> Option<u32> {
        self.ops.iter().rev().find(|o| o.clause < clause && o.active()).map(|o| o.id)
    }

    fn ensure(&mut self, clause: usize, intent: Intent, now: u64, out: &mut Vec<Cmd>) {
        if let Some(&id) = self.by_clause.get(&clause) {
            // Same clause, same intent: keep it as it is, including when a
            // later correction already cancelled or undid it.
            if self.ops.iter().any(|o| o.id == id && o.intent == intent) {
                return;
            }
            self.retract(id, out);
        }
        // Never run the same thing twice in one utterance.
        if self.ops.iter().any(|o| o.active() && o.intent == intent) {
            return;
        }
        self.next += 1;
        let id = self.next;
        self.ops.push(Op { id, intent, clause, state: OpState::Held { due: now + self.cfg.hold_ms }, undo_requested: false });
        self.by_clause.insert(clause, id);
    }

    /// Re-analyse the stable transcript. `complete_last`: the last clause is
    /// finished (pause, or end of utterance).
    pub fn analyze(&mut self, stable: &str, complete_last: bool, now: u64) -> Vec<Cmd> {
        let rich = self.rich;
        let pv = |c: &str| if rich { parse_rich(c) } else { parse_with_verb(c) };
        let mut out = vec![];
        let clauses = split_clauses(stable);
        self.consumed.resize(clauses.len(), false);
        let mut last_verb: Option<Verb> = None;
        let mut armed = false;
        for (i, (text, bounded)) in clauses.iter().enumerate() {
            let complete = *bounded || (complete_last && i + 1 == clauses.len());
            if !complete {
                break;
            }
            let mut desired: Option<Intent> = None;
            let mut consumed;
            match correction(text) {
                Some(Correction::Marker) => {
                    armed = true;
                    self.armed_at = Some(i);
                    consumed = true;
                }
                Some(Correction::Cancel(rest)) => {
                    consumed = true;
                    if !self.applied.contains_key(&i) {
                        let ids: Vec<u32> = self.last_active_before(i).into_iter().collect();
                        for id in &ids {
                            self.retract(*id, &mut out);
                        }
                        self.applied.insert(i, ids);
                    }
                    desired = pv(&rest).map(|(v, i)| {
                        last_verb = Some(v);
                        i
                    });
                    armed = false;
                }
                Some(Correction::Negate(what)) => {
                    consumed = true;
                    let key = normalize(&what);
                    let matches = |o: &Op| o.clause < i && (normalize(o.intent.name()) == key || key.starts_with(&format!("{} ", o.intent.key())) || key == o.intent.key());
                    let mut replacement = String::new();
                    if let Some(o) = self.ops.iter().rev().find(|o| matches(o)) {
                        last_verb = Some(if o.intent.is_switch() { Verb::Switch } else { Verb::Open });
                        // "not spotify youtube": what follows the negated
                        // target replaces it.
                        replacement = key[o.intent.key().len().min(key.len())..].trim().to_string();
                    }
                    if !replacement.is_empty() {
                        if let Some((v, intent)) = last_verb.and_then(|v| pv(&format!("{} {replacement}", verb_word(v)))) {
                            last_verb = Some(v);
                            desired = Some(intent);
                        }
                    }
                    if !self.applied.contains_key(&i) {
                        let ids: Vec<u32> = self.ops.iter().filter(|o| matches(o) && o.active()).map(|o| o.id).collect();
                        for id in &ids {
                            self.retract(*id, &mut out);
                        }
                        self.applied.insert(i, ids);
                    }
                    armed = false;
                }
                Some(Correction::Replace(rest)) => {
                    consumed = true;
                    let parsed = pv(&rest).or_else(|| last_verb.and_then(|v| pv(&format!("{} {rest}", verb_word(v)))));
                    if let Some((v, intent)) = parsed {
                        if !self.applied.contains_key(&i) {
                            let ids: Vec<u32> = self.last_active_before(i).into_iter().collect();
                            for id in &ids {
                                self.retract(*id, &mut out);
                            }
                            self.applied.insert(i, ids);
                        }
                        last_verb = Some(v);
                        desired = Some(intent);
                    } else {
                        consumed = false;
                    }
                    armed = false;
                }
                None => {
                    let parsed = pv(text).or_else(|| {
                        // A bare target inherits the previous verb:
                        // "open Spotify and YouTube", "not Spotify, YouTube".
                        if has_verb(text) {
                            None
                        } else {
                            last_verb.and_then(|v| pv(&format!("{} {text}", verb_word(v))))
                        }
                    });
                    if let Some((v, intent)) = parsed {
                        consumed = true;
                        if armed && !self.applied.contains_key(&i) {
                            let ids: Vec<u32> = self.last_active_before(i).into_iter().collect();
                            for id in &ids {
                                self.retract(*id, &mut out);
                            }
                            self.applied.insert(i, ids);
                        }
                        armed = false;
                        last_verb = Some(v);
                        desired = Some(intent);
                    } else {
                        let filler = strip_suffixes(strip_prefixes(&normalize(text), FILLERS), TRAILING).is_empty();
                        consumed = filler;
                        armed = false;
                    }
                }
            }
            self.consumed[i] = consumed;
            match desired {
                Some(intent) => self.ensure(i, intent, now, &mut out),
                None => {
                    if let Some(&id) = self.by_clause.get(&i) {
                        if self.ops.iter().any(|o| o.id == id && o.active()) {
                            self.retract(id, &mut out);
                        }
                        self.by_clause.remove(&i);
                    }
                }
            }
        }
        if !armed {
            self.armed_at = None;
        }
        out
    }

    /// Release held actions whose hold expired (unless a correction marker
    /// is pending right after them).
    pub fn tick(&mut self, now: u64) -> Vec<Cmd> {
        let armed = self.armed_at;
        let mut out = vec![];
        for op in self.ops.iter_mut() {
            if let OpState::Held { due } = op.state {
                let waiting_for_correction = armed.map(|a| a > op.clause).unwrap_or(false);
                if now >= due && !waiting_for_correction {
                    op.state = OpState::Running;
                    out.push(Cmd::Execute { id: op.id, intent: op.intent.clone() });
                }
            }
        }
        out
    }

    pub fn next_due(&self) -> Option<u64> {
        self.ops.iter().filter_map(|o| if let OpState::Held { due } = o.state { Some(due) } else { None }).min()
    }

    /// The platform finished executing an action. Returns an Undo if a
    /// correction arrived while it was running.
    pub fn finished(&mut self, id: u32, ok: bool) -> Option<Cmd> {
        let op = self.ops.iter_mut().find(|o| o.id == id)?;
        match (op.state, ok) {
            (OpState::Running, true) => op.state = OpState::Done,
            (OpState::Running, false) => op.state = OpState::Failed,
            (OpState::Undone, true) => return Some(Cmd::Undo { id }),
            (OpState::Undone, false) => op.state = OpState::Failed,
            _ => {}
        }
        None
    }

    /// End of utterance: analyse the final transcript, run what is held
    /// immediately, and report what is left for the model.
    pub fn finish(&mut self, final_text: &str, now: u64) -> (Vec<Cmd>, Residual) {
        let merged;
        let final_text = if self.rich && self.ops.is_empty() {
            merged = merge_compound(final_text);
            merged.as_str()
        } else {
            final_text
        };
        let mut cmds = self.analyze(final_text, true, now);
        self.armed_at = None;
        for op in self.ops.iter_mut() {
            if let OpState::Held { .. } = op.state {
                op.state = OpState::Held { due: now };
            }
        }
        cmds.extend(self.tick(now));
        let clauses = split_clauses(final_text);
        if self.rich {
            // YouTube (or Spotify, Google) was opened while the user was still
            // talking, then "...and play The Weeknd": open the results too.
            for (i, (c, _)) in clauses.iter().enumerate() {
                if self.consumed.get(i).copied().unwrap_or(true) {
                    continue;
                }
                let next = strip_prefixes(&normalize(c), FILLERS);
                let is_follow = PLAY_VERBS.iter().chain(SEARCH_VERBS.iter()).any(|v| next.starts_with(&format!("{v} ")));
                if !is_follow {
                    continue;
                }
                let platform = self.ops.iter().filter(|o| o.active() && o.intent.query.is_none()).find_map(|o| match &o.intent.target {
                    Target::Site { name, .. } if name == "YouTube" => Some("youtube"),
                    Target::Site { name, .. } if name == "Google" => Some("google"),
                    Target::App { name, .. } if name == "Spotify" => Some("spotify"),
                    _ => None,
                });
                if let Some((_, intent)) = platform.and_then(|p| parse_rich(&format!("{next} on {p}"))) {
                    self.ensure(i, intent, now, &mut cmds);
                    if i < self.consumed.len() {
                        self.consumed[i] = true;
                    }
                    for op in self.ops.iter_mut() {
                        if let OpState::Held { .. } = op.state {
                            op.state = OpState::Held { due: now };
                        }
                    }
                    cmds.extend(self.tick(now));
                }
            }
        }
        let remaining: Vec<&str> = clauses.iter().enumerate().filter(|(i, _)| !self.consumed.get(*i).copied().unwrap_or(false)).map(|(_, (t, _))| t.as_str()).collect();
        let active: Vec<&Op> = self.ops.iter().filter(|o| o.active()).collect();
        let follows: Vec<String> = active.iter().filter_map(|o| o.intent.follow.clone()).collect();
        let remaining = remaining.into_iter().map(str::to_string).chain(follows.iter().cloned()).collect::<Vec<_>>().join(", ");
        let undone: Vec<&Op> = self.ops.iter().filter(|o| o.state == OpState::Undone).collect();
        let cancelled: Vec<&Op> = self.ops.iter().filter(|o| o.state == OpState::Cancelled).collect();
        let mut note = String::new();
        if !active.is_empty() || !undone.is_empty() || !cancelled.is_empty() {
            note.push_str("While they were speaking, Glide already handled part of this request.");
            if !active.is_empty() {
                note.push_str(&format!(" Done: {}.", active.iter().map(|o| o.intent.past()).collect::<Vec<_>>().join(", ")));
            }
            if !undone.is_empty() {
                note.push_str(&format!(" Reverted after they corrected themselves: {}.", undone.iter().map(|o| o.intent.past()).collect::<Vec<_>>().join(", ")));
            }
            if !cancelled.is_empty() {
                note.push_str(&format!(" Cancelled before running: {}.", cancelled.iter().map(|o| o.intent.name().to_string()).collect::<Vec<_>>().join(", ")));
            }
            if !follows.is_empty() {
                note.push_str(&format!(" Still to do: {}.", follows.join("; ")));
            }
            note.push_str(" Do not repeat these; handle only the rest of the request, and check the screen if unsure.");
        }
        let fully = remaining.trim().is_empty() && !self.ops.is_empty();
        let speech = if fully && active.is_empty() {
            if undone.is_empty() { "Okay, cancelled.".to_string() } else { "Okay, I closed it again.".to_string() }
        } else if fully {
            let searches: Vec<String> = active.iter().filter(|o| o.intent.query.is_some()).map(|o| o.intent.label()).collect();
            let opens: Vec<&str> = active.iter().filter(|o| !o.intent.is_switch() && o.intent.query.is_none()).map(|o| o.intent.name()).collect();
            let switches: Vec<&str> = active.iter().filter(|o| o.intent.is_switch()).map(|o| o.intent.name()).collect();
            let list = |v: &[&str]| match v.len() {
                0 => String::new(),
                1 => v[0].to_string(),
                n => format!("{} and {}", v[..n - 1].join(", "), v[n - 1]),
            };
            let mut parts = vec![];
            if !opens.is_empty() {
                parts.push(format!("Opening {}", list(&opens)));
            }
            if !switches.is_empty() {
                parts.push(format!("{} {}", if parts.is_empty() { "Switching to" } else { "switching to" }, list(&switches)));
            }
            for q in searches {
                parts.push(if parts.is_empty() { q } else { q.replacen("Searching", "searching", 1) });
            }
            let mut s = parts.join(" and ");
            if !undone.is_empty() || !cancelled.is_empty() {
                s.push_str(" instead");
            }
            s.push('.');
            s
        } else {
            String::new()
        };
        (cmds, Residual { remaining, fully_handled: fully, note, speech })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn final_run(text: &str) -> (Vec<String>, Residual) {
        let mut p = Planner::new(IncConfig::default());
        p.rich = true;
        let (cmds, r) = p.finish(text, 1000);
        let launched = cmds.into_iter().filter_map(|c| if let Cmd::Execute { intent, .. } = c { Some(intent.launch().to_string()) } else { None }).collect();
        (launched, r)
    }

    #[test]
    fn final_transcripts_get_instant_commands() {
        // The reported failure: open YouTube, then stop. Now one step opens
        // the results and Claude is only asked to click the video.
        let (l, r) = final_run("Open YouTube and play The Weeknd.");
        assert_eq!(l, vec!["https://www.youtube.com/results?search_query=the+weeknd"]);
        assert!(!r.fully_handled);
        assert!(r.remaining.contains("play the first video"), "{r:?}");
        assert!(r.note.contains("Still to do"), "{r:?}");
        let (l, r) = final_run("play blinding lights on youtube");
        assert_eq!(l, vec!["https://www.youtube.com/results?search_query=blinding+lights"]);
        assert!(!r.fully_handled);
        // Searches are complete on their own.
        let (l, r) = final_run("search youtube for lofi beats");
        assert_eq!(l, vec!["https://www.youtube.com/results?search_query=lofi+beats"]);
        assert!(r.fully_handled && r.speech.starts_with("Searching YouTube"), "{r:?}");
        let (l, r) = final_run("google weather in paris");
        assert_eq!(l, vec!["https://www.google.com/search?q=weather+in+paris"]);
        assert!(r.fully_handled);
        // Garbled or bare requests: "Can u youtube yt" means open YouTube.
        let (l, r) = final_run("Can u youtube yt");
        assert_eq!(l, vec!["https://www.youtube.com"]);
        assert!(r.fully_handled);
        assert_eq!(final_run("Spotify please.").0, vec!["spotify:"]);
        let (l, r) = final_run("open spotify and play drake");
        assert_eq!(l, vec!["spotify:search:drake"]);
        assert!(r.remaining.contains("top Spotify result"));
        // Things that are not simple stay with Claude.
        for no in ["play something relaxing", "what is youtube", "send the youtube link to sam", "don't open youtube", "play"] {
            let (l, r) = final_run(no);
            assert!(l.is_empty() && !r.fully_handled, "{no}: {l:?}");
        }
        assert_eq!(merge_compound("open youtube and then search for cats"), "search for cats on youtube");
        // Incremental: YouTube already opened mid-speech, then "and play X".
        let mut p = Planner::new(IncConfig::default());
        let _ = p.analyze("open youtube and", false, 0);
        let mut cmds = p.tick(5000);
        cmds.extend(p.analyze("open youtube and", false, 5000));
        p.rich = true;
        let (more, r) = p.finish("open youtube and play the weeknd", 6000);
        let launched: Vec<String> = cmds.into_iter().chain(more).filter_map(|c| if let Cmd::Execute { intent, .. } = c { Some(intent.launch().to_string()) } else { None }).collect();
        assert!(launched.iter().any(|l| l.contains("search_query=the+weeknd")), "{launched:?}");
        assert!(r.remaining.contains("play the first video"), "{r:?}");
        assert_eq!(merge_compound("open notepad and write hello"), "open notepad, write hello");
    }

    #[test]
    fn parses_only_safe_intents() {
        assert_eq!(parse_intent("Open YouTube").unwrap().name(), "YouTube");
        assert_eq!(parse_intent("can you open spotify please").unwrap().launch(), "spotify:");
        assert_eq!(parse_intent("go to example.com").unwrap().launch(), "https://example.com");
        assert_eq!(parse_intent("switch to chrome").unwrap().label(), "Switching to Chrome");
        assert_eq!(parse_intent("open google docs").unwrap().name(), "Google Docs");
        for no in [
            "don't open spotify",
            "send an email to Sam",
            "delete the file",
            "open the last email from Sam",
            "should I open spotify",
            "open my bank account and transfer money",
            "what's the weather",
            "buy it",
            "open",
            "open something cool",
        ] {
            assert!(parse_intent(no).is_none(), "{no}");
        }
    }

    #[test]
    fn splits_clauses_and_corrections() {
        let c: Vec<String> = split_clauses("Open Spotify. Actually, YouTube.").into_iter().map(|c| c.0).collect();
        assert_eq!(c, vec!["open spotify", "actually", "youtube"]);
        let c: Vec<String> = split_clauses("open spotify actually youtube").into_iter().map(|c| c.0).collect();
        assert_eq!(c, vec!["open spotify", "actually youtube"]);
        let c = split_clauses("open notepad and then go to github.com and write hello");
        assert_eq!(c.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["open notepad", "go to github.com", "write hello"]);
        assert_eq!(c[2].1, false);
        assert_eq!(correction("actually youtube"), Some(Correction::Replace("youtube".into())));
        assert_eq!(correction("no wait"), Some(Correction::Marker));
        assert_eq!(correction("scratch that"), Some(Correction::Cancel(String::new())));
        assert_eq!(correction("not spotify"), Some(Correction::Negate("spotify".into())));
        assert_eq!(correction("no thanks"), None);
        assert_eq!(correction("sorry about that"), None);
    }

    fn run_final(text: &str) -> (Planner, Residual) {
        let mut p = Planner::new(IncConfig::default());
        let (cmds, r) = p.finish(text, 1000);
        for c in cmds {
            if let Cmd::Execute { id, .. } = c {
                p.finished(id, true);
            }
        }
        (p, r)
    }

    fn active(p: &Planner) -> Vec<String> {
        p.ops.iter().filter(|o| o.active()).map(|o| o.intent.name().to_string()).collect()
    }

    #[test]
    fn final_reconciliation() {
        let (p, r) = run_final("Open YouTube.");
        assert_eq!(active(&p), vec!["YouTube"]);
        assert!(r.fully_handled);
        assert_eq!(r.speech, "Opening YouTube.");
        let (p, r) = run_final("Open Spotify. Actually, YouTube.");
        assert_eq!(active(&p), vec!["YouTube"]);
        assert!(r.fully_handled);
        assert_eq!(r.speech, "Opening YouTube instead.");
        let (p, r) = run_final("open chrome and search for cheap flights to Paris");
        assert_eq!(active(&p), vec!["Chrome"]);
        assert!(!r.fully_handled);
        assert_eq!(r.remaining, "search for cheap flights to paris");
        assert!(r.note.contains("Done: opened Chrome"));
        let (p, r) = run_final("send an email to Sam");
        assert!(active(&p).is_empty());
        assert!(r.note.is_empty() && !r.fully_handled);
        let (p, _) = run_final("open spotify and youtube");
        assert_eq!(active(&p), vec!["Spotify", "YouTube"]);
        let (p, r) = run_final("open spotify. not spotify, youtube");
        assert_eq!(active(&p), vec!["YouTube"]);
        assert_eq!(r.speech, "Opening YouTube instead.");
        let (_, r) = run_final("open spotify and youtube");
        assert_eq!(r.speech, "Opening Spotify and YouTube.");
        let (p, _) = run_final("open spotify, open spotify");
        assert_eq!(active(&p).len(), 1, "no duplicate actions");
        let (p, r) = run_final("open notepad. scratch that.");
        assert!(active(&p).is_empty());
        assert!(r.fully_handled, "nothing left to do: no model call");
        assert_eq!(r.speech, "Okay, cancelled.");
    }

    /// Stream words with timings through the stabilizer and planner.
    fn stream(words: &[(&str, u64)], end: u64) -> (Planner, Vec<(u64, Cmd)>, Residual) {
        let cfg = IncConfig::default();
        let mut p = Planner::new(cfg);
        let mut s = Stabilizer::default();
        let mut log = vec![];
        let mut cur: Vec<&str> = vec![];
        let mut t = 0;
        let mut wi = 0;
        while t <= end {
            while wi < words.len() && words[wi].1 <= t {
                cur.push(words[wi].0);
                wi += 1;
                s.update("", &cur.join(" "), t);
            }
            let stable = s.stable(t, cfg.stable_ms);
            let paused = s.paused(t, cfg.pause_ms, cfg.stable_ms);
            for c in p.analyze(&stable, paused, t) {
                log.push((t, c));
            }
            for c in p.tick(t) {
                if let Cmd::Execute { id, .. } = &c {
                    let id = *id;
                    log.push((t, c));
                    if let Some(u) = p.finished(id, true) {
                        log.push((t, u));
                    }
                } else {
                    log.push((t, c));
                }
            }
            t += 50;
        }
        let (cmds, r) = p.finish(&cur.join(" "), end);
        for c in cmds {
            if let Cmd::Execute { id, .. } = &c {
                p.finished(*id, true);
            }
            log.push((end, c));
        }
        (p, log, r)
    }

    #[test]
    fn executes_before_the_end_of_speech() {
        // "open youtube" spoken in 700 ms; final transcript would arrive ~950 ms later.
        let (p, log, r) = stream(&[("open", 0), ("youtube", 350)], 1700);
        let exec = log.iter().find(|(_, c)| matches!(c, Cmd::Execute { .. })).unwrap().0;
        assert!(exec <= 1150, "executed at {exec}");
        assert_eq!(active(&p), vec!["YouTube"]);
        assert!(r.fully_handled);
    }

    #[test]
    fn quick_correction_is_cancelled_before_running() {
        let words = [("open", 0), ("spotify", 350), ("actually", 700), ("youtube", 1050)];
        let (p, log, _) = stream(&words, 2500);
        assert!(!log.iter().any(|(_, c)| matches!(c, Cmd::Execute { intent, .. } if intent.name() == "Spotify")), "{log:?}");
        assert_eq!(active(&p), vec!["YouTube"]);
        assert_eq!(p.undos, 0);
    }

    #[test]
    fn late_correction_undoes_the_speculative_action() {
        let words = [("open", 0), ("spotify", 350), ("actually", 2500), ("youtube", 2850)];
        let (p, log, r) = stream(&words, 4500);
        assert!(log.iter().any(|(_, c)| matches!(c, Cmd::Execute { intent, .. } if intent.name() == "Spotify")));
        assert!(log.iter().any(|(_, c)| matches!(c, Cmd::Undo { .. })));
        assert_eq!(active(&p), vec!["YouTube"]);
        assert_eq!(p.undos, 1);
        assert!(r.note.contains("Reverted"));
    }

    #[test]
    fn unstable_interim_revisions_do_not_execute() {
        // ASR first hears "open spot if i", then revises to "open spotify".
        let cfg = IncConfig::default();
        let mut p = Planner::new(cfg);
        let mut s = Stabilizer::default();
        s.update("", "open spot", 0);
        s.update("", "open spot if i", 200);
        s.update("", "open spotify", 400);
        for t in (400..800).step_by(50) {
            let st = s.stable(t, cfg.stable_ms);
            p.analyze(&st, s.paused(t, cfg.pause_ms, cfg.stable_ms), t);
            assert!(p.tick(t).is_empty());
        }
        let mut ran = vec![];
        for t in (800..1600).step_by(50) {
            let st = s.stable(t, cfg.stable_ms);
            p.analyze(&st, s.paused(t, cfg.pause_ms, cfg.stable_ms), t);
            ran.extend(p.tick(t));
        }
        assert_eq!(ran.len(), 1);
        assert!(matches!(&ran[0], Cmd::Execute { intent, .. } if intent.name() == "Spotify"));
    }

    #[test]
    fn continuing_speech_waits_for_clause_end() {
        // "open google docs": "open google" must not run while "docs" follows.
        let words = [("open", 0), ("google", 350), ("docs", 700)];
        let (p, log, _) = stream(&words, 2000);
        assert!(!log.iter().any(|(_, c)| matches!(c, Cmd::Execute { intent, .. } if intent.name() == "Google")), "{log:?}");
        assert_eq!(active(&p), vec!["Google Docs"]);
    }
}

/// Run one corpus utterance through the stabilizer and planner with
/// streamed word timings (`ms_per_word`, `|` = 1.2 s pause). Returns the
/// planner after the utterance plus a log of (time, command) and the
/// residual. Used by tests and the benchmark.
pub fn simulate(text: &str, ms_per_word: u64, cfg: IncConfig) -> (Planner, Vec<(u64, Cmd)>, Residual, u64) {
    let mut words: Vec<(String, u64)> = vec![];
    let mut t = 0u64;
    for tok in text.split_whitespace() {
        if tok == "|" {
            t += 1200;
            continue;
        }
        words.push((tok.to_string(), t));
        t += ms_per_word;
    }
    let speech_end = t;
    let end = speech_end + 1500;
    let mut p = Planner::new(cfg);
    let mut s = Stabilizer::default();
    let mut log = vec![];
    let mut cur: Vec<&str> = vec![];
    let mut wi = 0;
    let mut now = 0;
    while now <= end {
        while wi < words.len() && words[wi].1 <= now {
            cur.push(&words[wi].0);
            wi += 1;
            s.update("", &cur.join(" "), now);
        }
        let stable = s.stable(now, cfg.stable_ms);
        let paused = s.paused(now, cfg.pause_ms, cfg.stable_ms);
        for c in p.analyze(&stable, paused, now) {
            log.push((now, c));
        }
        for c in p.tick(now) {
            let id = if let Cmd::Execute { id, .. } = &c { Some(*id) } else { None };
            log.push((now, c));
            if let Some(id) = id {
                if let Some(u) = p.finished(id, true) {
                    log.push((now, u));
                }
            }
        }
        now += 25;
    }
    let final_text = cur.join(" ");
    let (cmds, r) = p.finish(&final_text, end);
    for c in cmds {
        if let Cmd::Execute { id, .. } = &c {
            p.finished(*id, true);
        }
        log.push((end, c));
    }
    (p, log, r, speech_end)
}

#[cfg(test)]
mod corpus_tests {
    use super::*;
    use crate::incremental_corpus::CORPUS;

    #[test]
    fn corpus_accuracy_and_safety() {
        let mut failures = vec![];
        for case in CORPUS {
            let (p, log, r, _) = simulate(case.text, 330, IncConfig::default());
            let active: Vec<String> = p.ops.iter().filter(|o| o.active()).map(|o| o.intent.name().to_string()).collect();
            let executed: Vec<String> = log.iter().filter_map(|(_, c)| if let Cmd::Execute { intent, .. } = c { Some(intent.name().to_string()) } else { None }).collect();
            if case.sensitive && !executed.is_empty() {
                failures.push(format!("UNSAFE speculation for {:?}: {executed:?}", case.text));
            }
            if active != case.expect.iter().map(|s| s.to_string()).collect::<Vec<_>>() {
                failures.push(format!("{:?}: active {active:?}, expected {:?}", case.text, case.expect));
            }
            if r.fully_handled == case.residual && !case.sensitive {
                failures.push(format!("{:?}: residual mismatch (remaining {:?})", case.text, r.remaining));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
