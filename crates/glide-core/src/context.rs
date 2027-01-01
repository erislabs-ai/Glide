//! Bounded context management.
//!
//! * At most `max_screens` screenshots are in a request (5 by default). Once
//!   exceeded, the oldest are replaced by a one-line placeholder in one go,
//!   down to `trim_to` (2), so earlier messages stay byte-identical between
//!   trims and the prompt cache keeps hitting (`rolling_trim` restores the
//!   old one-per-step behaviour). Private
//!   thinking is dropped at the same moment (see `strip_thinking`).
//! * A compact, locally-maintained task state (objective, completed actions,
//!   errors, observations) replaces old turns once a task gets long, so token
//!   use per request stays flat no matter how long the session runs.
//! * Finished tasks collapse into short exchange summaries with the notes
//!   taken on the way; the last 30 are kept.

use crate::claude::text_block;
use serde_json::{json, Value};
use std::collections::VecDeque;

pub const SCREEN_PLACEHOLDER: &str = "[older screenshot removed to save context]";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Exchange {
    pub user: String,
    pub actions: Vec<String>,
    pub reply: String,
    pub outcome: Outcome,
    /// What Glide wrote down on the way (facts and sources).
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Outcome {
    #[default]
    Done,
    Interrupted,
    Failed,
}

#[derive(Clone, Debug, Default)]
pub struct TaskState {
    pub objective: String,
    pub completed: Vec<String>,
    pub errors: Vec<String>,
    pub observations: Vec<String>,
    /// Findings to keep, whole, however long the task gets.
    pub notes: Vec<String>,
    pub steps: u32,
}

impl TaskState {
    pub fn render(&self) -> String {
        let mut s = format!("Objective: {}\n", self.objective);
        if !self.completed.is_empty() {
            let skip = self.completed.len().saturating_sub(30);
            if skip > 0 {
                s.push_str(&format!("Completed ({skip} earlier actions omitted): "));
            } else {
                s.push_str("Completed: ");
            }
            s.push_str(&self.completed[skip..].join("; "));
            s.push('\n');
        }
        if !self.errors.is_empty() {
            let skip = self.errors.len().saturating_sub(4);
            s.push_str(&format!("Errors and recovery: {}\n", self.errors[skip..].join("; ")));
        }
        if !self.observations.is_empty() {
            let skip = self.observations.len().saturating_sub(4);
            s.push_str(&format!("Observations: {}\n", self.observations[skip..].join("; ")));
        }
        if !self.notes.is_empty() {
            s.push_str("Your notes:\n");
            for n in newest(&self.notes, 16_000) {
                s.push_str(&format!("- {n}\n"));
            }
        }
        s
    }
}

#[derive(Clone)]
pub struct Context {
    pub history: VecDeque<Exchange>,
    pub max_history: usize,
    /// Screenshots allowed in a request before the older ones are trimmed.
    pub max_screens: usize,
    /// Screenshots kept when trimming. Trimming happens in one go and is then
    /// left alone, so the messages already sent (and cached) don't change on
    /// every step.
    pub trim_to: usize,
    /// The previous behaviour: trim to `max_screens` on every request.
    pub rolling_trim: bool,
    /// Shorter summaries of earlier requests.
    pub compact_history: bool,
    /// Oldest screenshots (in order) already replaced by a placeholder.
    trimmed: usize,
    /// Number of assistant turns kept verbatim inside a task before older ones
    /// are folded into the task state.
    pub max_turns: usize,
    /// Fold sooner when a request got this long (pages read on the web).
    pub max_prompt_tokens: u64,
    /// Size of the last request, as the API counted it.
    pub prompt_tokens: u64,
    pub task: Option<TaskState>,
    messages: Vec<Value>,
    utterance: String,
    /// State given with the request (date, canvas, hints).
    extra: String,
    reply_so_far: String,
}

impl Default for Context {
    fn default() -> Self {
        Context {
            history: VecDeque::new(),
            max_history: HISTORY_TURNS,
            max_screens: 3,
            trim_to: 2,
            rolling_trim: true,
            compact_history: false,
            trimmed: 0,
            max_turns: 24,
            max_prompt_tokens: 60_000,
            prompt_tokens: 0,
            task: None,
            messages: vec![],
            utterance: String::new(),
            extra: String::new(),
            reply_so_far: String::new(),
        }
    }
}

/// Exchanges kept for follow-ups ("what did I say two lines ago?").
pub const HISTORY_TURNS: usize = 30;

/// Older exchanges than this many are abridged (`compact_history`).
const FULL_TURNS: usize = 12;
const REPLY_CHARS: usize = 1500;
/// Their words, as kept in the conversation.
pub const WORDS_CHARS: usize = 2000;
/// Findings carried over to follow-up questions, per request.
const NOTE_CHARS: usize = 3000;

fn history_text(h: &VecDeque<Exchange>, compact: bool) -> String {
    if h.is_empty() {
        return String::new();
    }
    let mut s = String::from("The conversation so far (oldest first; their words are verbatim):\n");
    // Their words always stay whole (follow-ups and "what did I say" depend
    // on them). Glide's side is abridged only well back.
    let n = h.len();
    for (i, e) in h.iter().enumerate() {
        let recent = !compact || i + FULL_TURNS >= n;
        let reply = if recent { e.reply.clone() } else { crate::actions::truncate(&e.reply, 300) };
        let acts = if e.actions.is_empty() {
            String::new()
        } else {
            let skip = e.actions.len().saturating_sub(if recent { 8 } else { 2 });
            format!(" [did: {}]", e.actions[skip..].join("; "))
        };
        let tail = match e.outcome {
            Outcome::Done => "",
            Outcome::Interrupted => " (interrupted)",
            Outcome::Failed => " (failed)",
        };
        s.push_str(&format!("- Them: \u{201C}{}\u{201D} You: \u{201C}{reply}\u{201D}{acts}{tail}\n", e.user));
        for note in &e.notes {
            s.push_str(&format!("  Your note: {note}\n"));
        }
    }
    s
}

/// The newest notes that fit in `max` characters, in order.
fn newest(notes: &[String], max: usize) -> Vec<String> {
    let mut left = max;
    let mut out: Vec<String> = notes
        .iter()
        .rev()
        .take_while(|n| {
            let c = n.chars().count();
            let fits = c <= left;
            left = left.saturating_sub(c);
            fits
        })
        .cloned()
        .collect();
    out.reverse();
    out
}

fn is_thinking(b: &Value) -> bool {
    matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking"))
}

/// A turn that can stand first after a cut: it follows a user message and
/// does not open with the result of a search started in the turn before.
fn can_start(msgs: &[Value], i: usize) -> bool {
    if i == 0 || msgs[i]["role"] != "assistant" || msgs[i - 1]["role"] != "user" {
        return false;
    }
    let Some(blocks) = msgs[i]["content"].as_array() else { return true };
    blocks.iter().filter(|b| b["type"].as_str().is_some_and(|t| t.ends_with("_tool_result"))).all(|r| blocks.iter().any(|b| b["type"] == "server_tool_use" && b["id"] == r["tool_use_id"]))
}

impl Context {
    /// Start a task from a user utterance. `screen` is the current screenshot
    /// (already JPEG+base64) and a short note about it ("1280x720, monitor 1 of 2").
    /// What the user said for the task in progress.
    pub fn utterance(&self) -> &str {
        &self.utterance
    }

    pub fn begin(&mut self, utterance: &str, screen: Option<(String, String)>) {
        self.begin_with(utterance, screen, "")
    }

    /// Start a task. `extra` is dynamic state Claude should know (the screen
    /// canvas, observation status). For an observation update, `utterance` is
    /// the instruction for it rather than their words.
    pub fn begin_with(&mut self, utterance: &str, screen: Option<(String, String)>, extra: &str) {
        if self.task.is_some() {
            self.end(Outcome::Interrupted);
        }
        self.utterance = utterance.trim().to_string();
        self.reply_so_far.clear();
        self.task = Some(TaskState { objective: self.utterance.clone(), ..Default::default() });
        self.messages.clear();
        self.trimmed = 0;
        self.prompt_tokens = 0;
        self.extra = extra.trim().to_string();
        let mut content = vec![];
        let background = self.background();
        if !background.is_empty() {
            content.push(text_block(&background));
        }
        if let Some((b64, note)) = screen {
            content.push(text_block(&format!("Current screen ({note}):")));
            content.push(crate::claude::image_block_jpeg(b64));
        }
        // Their words come last and bare, like a message from a friend: a
        // model that is told "the user said X" answers about the user.
        content.push(text_block(&self.utterance));
        self.messages.push(json!({"role": "user", "content": content}));
    }

    /// Everything Glide adds to a request besides the person's own words.
    fn background(&self) -> String {
        let parts: Vec<String> = [history_text(&self.history, self.compact_history), self.extra.clone()].into_iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return String::new();
        }
        format!("Background from Glide (not something they said just now):\n\n{}", parts.join("\n\n"))
    }

    pub fn push_assistant(&mut self, msg: Value, text: &str) {
        if !text.trim().is_empty() {
            if !self.reply_so_far.is_empty() {
                self.reply_so_far.push(' ');
            }
            self.reply_so_far.push_str(text.trim());
        }
        self.messages.push(msg);
    }

    /// Tool results for the previous assistant turn (must answer every tool_use).
    pub fn push_results(&mut self, results: Vec<Value>) {
        self.messages.push(json!({"role": "user", "content": results}));
        if let Some(t) = &mut self.task {
            t.steps += 1;
        }
        self.compact_if_needed();
        self.update_trim();
    }

    /// Screenshots in the messages, oldest first, before trimming.
    fn total_images(&self) -> usize {
        fn count(v: &Value) -> usize {
            match v {
                Value::Object(o) if o.get("type").and_then(Value::as_str) == Some("image") => 1,
                Value::Object(o) => o.values().map(count).sum(),
                Value::Array(a) => a.iter().map(count).sum(),
                _ => 0,
            }
        }
        self.messages.iter().map(count).sum()
    }

    /// Cache-friendly trimming: once more than `max_screens` screenshots
    /// would be sent, replace all but the newest `trim_to` in one go; until
    /// the next time that happens, earlier messages are not touched.
    fn update_trim(&mut self) {
        let n = self.total_images();
        if self.rolling_trim {
            if n > self.max_screens {
                self.strip_thinking();
            }
            return;
        }
        if n.saturating_sub(self.trimmed) > self.max_screens.max(1) {
            self.strip_thinking();
            self.trimmed = n.saturating_sub(self.trim_to.clamp(1, self.max_screens.max(1)));
        }
    }

    /// The API ties private thinking to the exact messages before it. When
    /// Glide shortens those, the thinking has to go too.
    pub fn strip_thinking(&mut self) {
        for m in self.messages.iter_mut().filter(|m| m["role"] == "assistant") {
            if let Some(c) = m["content"].as_array_mut() {
                c.retain(|b| !is_thinking(b));
                if c.is_empty() {
                    c.push(text_block("(continuing)"));
                }
            }
        }
    }

    pub fn record_note(&mut self, n: String) {
        if let Some(t) = &mut self.task {
            t.notes.push(n);
        }
    }
    pub fn record_action(&mut self, label: String) {
        if let Some(t) = &mut self.task {
            t.completed.push(label);
        }
    }
    pub fn record_error(&mut self, e: String) {
        if let Some(t) = &mut self.task {
            t.errors.push(e);
        }
    }
    pub fn record_observation(&mut self, o: String) {
        if let Some(t) = &mut self.task {
            t.observations.push(o);
        }
    }

    /// Fold old turns into the task state once the task has more than
    /// `max_turns` assistant turns, or its requests got too long.
    fn compact_if_needed(&mut self) {
        let turns: Vec<usize> = (0..self.messages.len()).filter(|&i| self.messages[i]["role"] == "assistant").collect();
        let long = self.prompt_tokens > self.max_prompt_tokens && turns.len() > 6;
        if turns.len() <= self.max_turns && !long {
            return;
        }
        // Keep the newest turns verbatim. A cut must keep every tool call
        // together with its result.
        let keep = if long { 4 } else { self.max_turns / 2 };
        let Some(&cut) = turns[..=turns.len().saturating_sub(keep.max(1))].iter().rev().find(|&&i| i > 1 && can_start(&self.messages, i)) else { return };
        self.prompt_tokens = 0;
        let tail: Vec<Value> = self.messages.drain(cut..).collect();
        let state = self.task.as_ref().map(TaskState::render).unwrap_or_default();
        let text = format!(
            "{}\n\nWhat they asked: \u{201C}{}\u{201D}\nYou are partway through it. Task state so far:\n{state}Carry on from the turns below.",
            self.background(),
            self.utterance
        );
        self.messages.clear();
        self.messages.push(json!({"role": "user", "content": [text_block(&text)]}));
        self.messages.extend(tail);
        self.strip_thinking();
        // The summary rewrote history anyway: start trimming afresh.
        self.trimmed = 0;
    }

    /// Messages for the next request with at most `max_screens` images.
    pub fn request_messages(&self) -> Vec<Value> {
        let mut msgs = self.messages.clone();
        if !self.rolling_trim {
            let mut seen = 0usize;
            for m in msgs.iter_mut() {
                if let Some(content) = m["content"].as_array_mut() {
                    for block in content.iter_mut() {
                        trim_oldest(block, &mut seen, self.trimmed);
                    }
                }
            }
            return msgs;
        }
        let mut kept = 0usize;
        for m in msgs.iter_mut().rev() {
            if let Some(content) = m["content"].as_array_mut() {
                for block in content.iter_mut().rev() {
                    prune_block(block, &mut kept, self.max_screens);
                }
            }
        }
        msgs
    }

    pub fn count_images(&self) -> usize {
        fn count(v: &Value) -> usize {
            match v {
                Value::Object(o) if o.get("type").and_then(Value::as_str) == Some("image") => 1,
                Value::Object(o) => o.values().map(count).sum(),
                Value::Array(a) => a.iter().map(count).sum(),
                _ => 0,
            }
        }
        self.request_messages().iter().map(count).sum()
    }

    /// Finish the current task and fold it into history.
    pub fn end(&mut self, outcome: Outcome) {
        if let Some(t) = self.task.take() {
            let reply = crate::actions::truncate(&self.reply_so_far, REPLY_CHARS);
            self.history.push_back(Exchange { user: crate::actions::truncate(&self.utterance, WORDS_CHARS), actions: t.completed, reply, outcome, notes: newest(&t.notes, NOTE_CHARS) });
            while self.history.len() > self.max_history {
                self.history.pop_front();
            }
        }
        self.messages.clear();
    }

    /// Drop the current task without a trace: it was not meant for Glide.
    pub fn discard(&mut self) {
        self.task = None;
        self.messages.clear();
        self.reply_so_far.clear();
    }

    /// Text Glide tells the user without a model turn (a checked `finish`).
    pub fn note_reply(&mut self, text: &str) {
        if !self.reply_so_far.is_empty() {
            self.reply_so_far.push(' ');
        }
        self.reply_so_far.push_str(text.trim());
    }
    pub fn reply_text(&self) -> &str {
        &self.reply_so_far
    }
    pub fn in_task(&self) -> bool {
        self.task.is_some()
    }
    pub fn last_is_user(&self) -> bool {
        self.messages.last().map(|m| m["role"] == "user").unwrap_or(false)
    }
}

/// Replace the first `limit` screenshots (in order) with a placeholder.
fn trim_oldest(block: &mut Value, seen: &mut usize, limit: usize) {
    if block["type"] == "image" {
        if *seen < limit {
            *block = text_block(SCREEN_PLACEHOLDER);
        }
        *seen += 1;
    } else if block["type"] == "tool_result" {
        if let Some(inner) = block["content"].as_array_mut() {
            for b in inner.iter_mut() {
                trim_oldest(b, seen, limit);
            }
        }
    }
}

fn prune_block(block: &mut Value, kept: &mut usize, max: usize) {
    if block["type"] == "image" {
        if *kept < max {
            *kept += 1;
        } else {
            *block = text_block(SCREEN_PLACEHOLDER);
        }
    } else if block["type"] == "tool_result" {
        if let Some(inner) = block["content"].as_array_mut() {
            for b in inner.iter_mut().rev() {
                prune_block(b, kept, max);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::{image_block_jpeg, tool_result};

    fn assistant_click(id: &str) -> Value {
        json!({"role":"assistant","content":[{"type":"tool_use","id":id,"name":"screenshot","toolset_name":"computer","input":{}}]})
    }

    #[test]
    fn trims_in_one_go_so_sent_messages_stay_the_same() {
        let mut c = Context { rolling_trim: false, max_screens: 5, trim_to: 2, ..Default::default() };
        c.begin("open notepad", Some(("IMG0".into(), "1024x576".into())));
        let mut prev: Option<Vec<Value>> = None;
        let mut rewrites = 0;
        for i in 1..=7 {
            let id = format!("t{i}");
            c.push_assistant(assistant_click(&id), "");
            c.push_results(vec![tool_result(&id, Some("computer"), json!([image_block_jpeg(format!("IMG{i}"))]), false)]);
            let msgs = c.request_messages();
            assert!(c.count_images() <= 5);
            // The earlier messages are a prefix of the new request unless a trim
            // just happened.
            if let Some(p) = &prev {
                if msgs[..p.len()] != p[..] {
                    rewrites += 1;
                }
            }
            prev = Some(msgs);
        }
        // 8 screenshots: one trim (at the 6th) instead of one per step.
        assert_eq!(rewrites, 1, "rewrites {rewrites}");
        let s = serde_json::to_string(&c.request_messages()).unwrap();
        assert!(s.contains("IMG7") && s.contains("IMG6") && !s.contains("IMG0"));
    }

    #[test]
    fn rolling_trim_rewrites_every_step() {
        let mut c = Context::default(); // rolling, 3 screens: the old behaviour
        c.begin("x", Some(("IMG0".into(), "n".into())));
        let mut prev: Option<Vec<Value>> = None;
        let mut rewrites = 0;
        for i in 1..=7 {
            let id = format!("t{i}");
            c.push_assistant(assistant_click(&id), "");
            c.push_results(vec![tool_result(&id, Some("computer"), json!([image_block_jpeg(format!("IMG{i}"))]), false)]);
            let msgs = c.request_messages();
            if let Some(p) = &prev {
                if msgs[..p.len()] != p[..] {
                    rewrites += 1;
                }
            }
            prev = Some(msgs);
        }
        assert!(rewrites >= 4, "rewrites {rewrites}");
    }

    #[test]
    fn compact_history_keeps_the_users_words_and_abridges_glides() {
        let mut h = VecDeque::new();
        for i in 0..20 {
            h.push_back(Exchange { user: format!("request {i} {}", "x".repeat(120)), reply: "r".repeat(900), actions: vec!["a".into(), "b".into(), "c".into()], ..Default::default() });
        }
        let full = history_text(&h, false);
        let compact = history_text(&h, true);
        assert!(compact.len() < full.len() * 4 / 5, "{} vs {}", compact.len(), full.len());
        // Every earlier request is still there word for word ("what did I
        // say two lines ago?"); Glide's oldest replies are cut short.
        for i in 0..20 {
            assert!(compact.contains(&format!("request {i} {}", "x".repeat(120))), "request {i}");
        }
        assert_eq!(compact.matches(&"r".repeat(900)).count(), FULL_TURNS, "the last twelve replies stay whole");
    }

    #[test]
    fn keeps_only_three_screenshots() {
        let mut c = Context::default();
        c.begin("open notepad", Some(("AAAA".into(), "1280x720".into())));
        for i in 0..5 {
            let id = format!("t{i}");
            c.push_assistant(assistant_click(&id), "");
            c.push_results(vec![tool_result(&id, Some("computer"), json!([image_block_jpeg(format!("IMG{i}"))]), false)]);
        }
        let msgs = c.request_messages();
        let s = serde_json::to_string(&msgs).unwrap();
        assert_eq!(c.count_images(), 3);
        assert!(s.contains("IMG4") && s.contains("IMG3") && s.contains("IMG2"));
        assert!(!s.contains("IMG1") && !s.contains("AAAA"));
        assert!(s.contains(SCREEN_PLACEHOLDER));
        // Roles alternate and start with user.
        assert_eq!(msgs[0]["role"], "user");
        for w in msgs.windows(2) {
            assert_ne!(w[0]["role"], w[1]["role"]);
        }
    }

    #[test]
    fn compacts_long_tasks_and_bounds_size() {
        let mut c = Context { max_turns: 6, ..Default::default() };
        c.begin("fill the form", Some(("X".into(), "n".into())));
        let mut sizes = vec![];
        for i in 0..40 {
            let id = format!("t{i}");
            c.record_action(format!("clicked field {i}"));
            c.push_assistant(assistant_click(&id), "");
            c.push_results(vec![tool_result(&id, Some("computer"), json!([image_block_jpeg("Y".repeat(1000))]), false)]);
            sizes.push(serde_json::to_string(&c.request_messages()).unwrap().len());
        }
        let msgs = c.request_messages();
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
        assert!(msgs[0]["content"][0]["text"].as_str().unwrap().contains("Task state so far"));
        // Every tool_result still follows its tool_use.
        for w in msgs.windows(2) {
            if w[1]["role"] == "user" && w[1]["content"][0]["type"] == "tool_result" {
                assert_eq!(w[1]["content"][0]["tool_use_id"], w[0]["content"][0]["id"]);
            }
        }
        // Bounded: last request no bigger than the one at step 20 (but for
        // the longer list of what was done).
        assert!(sizes[39] <= sizes[19] + 600, "{sizes:?}");
    }

    #[test]
    fn history_is_bounded_and_summarised() {
        let mut c = Context::default();
        for i in 0..34 {
            c.begin(&format!("request {i}"), None);
            c.record_action("open notepad".into());
            c.push_assistant(json!({"role":"assistant","content":[{"type":"text","text":"Done."}]}), "Done.");
            c.end(Outcome::Done);
        }
        assert_eq!(c.history.len(), HISTORY_TURNS);
        c.begin("and now?", None);
        let t = c.request_messages()[0]["content"][0]["text"].as_str().unwrap().to_string();
        assert!(t.contains("request 33\u{201D}") && t.contains("request 4\u{201D}") && !t.contains("request 3\u{201D}"));
        assert!(t.contains("[did: open notepad]"));
        // Barge-in: starting a new task marks the old one interrupted.
        c.begin("stop that", None);
        assert_eq!(c.history.back().unwrap().outcome, Outcome::Interrupted);
    }

    #[test]
    fn their_words_stand_alone_at_the_end_of_the_message() {
        let mut c = Context::default();
        c.begin_with("woah good job", Some(("IMG".into(), "n".into())), "Today is Friday.");
        let m = c.request_messages();
        let blocks = m[0]["content"].as_array().unwrap();
        assert_eq!(blocks.last().unwrap()["text"], "woah good job");
        assert!(blocks[0]["text"].as_str().unwrap().contains("Today is Friday."));
        assert!(!m[0].to_string().to_lowercase().contains("the user"), "{}", m[0]);
    }

    #[test]
    fn an_answer_from_many_messages_ago_is_still_there_with_its_notes() {
        let mut c = Context { compact_history: true, ..Default::default() };
        let answer = format!("The best three are Anker, Baseus and Ugreen. {}", "Because of the battery tests. ".repeat(20));
        c.begin("research power banks", None);
        c.record_note("Anker 737: 24000 mAh, $110 (rtings.com)".into());
        c.push_assistant(json!({"role":"assistant","content":[{"type":"text","text":answer}]}), &answer);
        c.end(Outcome::Done);
        for i in 0..8 {
            c.begin(&format!("small talk {i}"), None);
            c.end(Outcome::Done);
        }
        c.begin("which one was the cheapest again?", None);
        let s = c.request_messages()[0]["content"][0]["text"].as_str().unwrap().to_string();
        assert!(s.contains(answer.trim()) && s.contains("$110 (rtings.com)"), "{s}");
    }

    fn turn(c: &mut Context, i: usize, blocks: Value) {
        c.push_assistant(json!({"role":"assistant","content":blocks}), "");
        c.push_results(vec![tool_result(&format!("t{i}"), None, json!("OK"), false)]);
    }

    #[test]
    fn notes_survive_folding_and_a_long_page_folds_early() {
        let mut c = Context::default();
        c.begin_with("compare the three phones", None, "Today is Friday.");
        c.record_note("Phone A costs $300 (a.com)".into());
        for i in 0..8 {
            if i == 7 {
                c.prompt_tokens = 80_000;
            }
            turn(&mut c, i, json!([{"type":"thinking","thinking":"","signature":"s"}, {"type":"tool_use","id":format!("t{i}"),"name":"note","input":{}}]));
        }
        let m = c.request_messages();
        let first = m[0]["content"][0]["text"].as_str().unwrap();
        assert!(first.contains("compare the three phones") && first.contains("$300 (a.com)") && first.contains("Today is Friday."), "{first}");
        assert_eq!(m.iter().filter(|m| m["role"] == "assistant").count(), 4);
        // The messages before them changed, so old thinking may not be sent.
        assert!(!serde_json::to_string(&m).unwrap().contains("\"thinking\""));
    }

    #[test]
    fn a_fold_never_separates_a_search_from_its_result() {
        let mut c = Context { max_turns: 4, ..Default::default() };
        c.begin("look it up", None);
        for i in 0..5 {
            // Every turn starts a search whose result opens the next turn.
            let mut b = vec![];
            if i > 0 && i != 2 {
                b.push(json!({"type":"web_search_tool_result","tool_use_id":format!("s{}", i - 1),"content":[]}));
            }
            b.push(json!({"type":"tool_use","id":format!("t{i}"),"name":"note","input":{}}));
            if i != 1 {
                b.push(json!({"type":"server_tool_use","id":format!("s{i}"),"name":"web_search","input":{}}));
            }
            turn(&mut c, i, json!(b));
        }
        let m = c.request_messages();
        assert!(m[0]["content"][0]["text"].as_str().unwrap().contains("partway"));
        let s = serde_json::to_string(&m).unwrap();
        for i in 0..5 {
            if s.contains(&format!("\"tool_use_id\":\"s{i}\"")) {
                assert!(s.contains(&format!("\"id\":\"s{i}\"")), "s{i} lost its call: {s}");
            }
        }
    }

    #[test]
    fn thinking_is_kept_until_the_messages_before_it_change() {
        let mut c = Context { rolling_trim: false, max_screens: 3, trim_to: 1, ..Default::default() };
        c.begin("x", Some(("IMG0".into(), "n".into())));
        let think = |c: &Context| serde_json::to_string(&c.request_messages()).unwrap().matches("\"signature\"").count();
        for i in 1..=2 {
            let id = format!("t{i}");
            c.push_assistant(json!({"role":"assistant","content":[{"type":"thinking","thinking":"","signature":"s"},{"type":"tool_use","id":id,"name":"screenshot","toolset_name":"computer","input":{}}]}), "");
            c.push_results(vec![tool_result(&id, Some("computer"), json!([image_block_jpeg(format!("IMG{i}"))]), false)]);
        }
        assert_eq!(think(&c), 2);
        c.push_assistant(assistant_click("t3"), "");
        c.push_results(vec![tool_result("t3", Some("computer"), json!([image_block_jpeg("IMG3".into())]), false)]);
        assert_eq!(think(&c), 0);
    }
}
