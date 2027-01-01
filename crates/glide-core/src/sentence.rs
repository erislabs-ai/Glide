//! Turns a stream of text deltas into speakable chunks, as early as possible.
//! The first chunk is released at the first clause boundary so TTS can start
//! while Claude is still writing.

#[derive(Default)]
pub struct Chunker {
    buf: String,
    emitted_any: bool,
}

fn clean(s: &str) -> String {
    let s: String = s.chars().filter(|c| !matches!(c, '*' | '#' | '`' | '_' | '>' | '|')).collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Chunker {
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        self.buf.push_str(delta);
        let mut out = vec![];
        loop {
            let chars: Vec<(usize, char)> = self.buf.char_indices().collect();
            let mut cut = None;
            for (i, &(bi, c)) in chars.iter().enumerate() {
                let next_ws = chars.get(i + 1).map(|&(_, n)| n.is_whitespace()).unwrap_or(false);
                let len = bi + c.len_utf8();
                let sentence_end = matches!(c, '.' | '!' | '?' | '\n') && (next_ws || c == '\n');
                let clause = matches!(c, ',' | ';' | ':' | '\u{2014}') && next_ws;
                if sentence_end && len >= if self.emitted_any { 12 } else { 2 } {
                    cut = Some(len);
                    break;
                }
                if !self.emitted_any && clause && len >= 28 {
                    cut = Some(len);
                    break;
                }
                if len >= 220 && c.is_whitespace() {
                    cut = Some(len);
                    break;
                }
            }
            match cut {
                Some(n) => {
                    let piece: String = self.buf.drain(..n).collect();
                    let piece = clean(&piece);
                    if !piece.is_empty() {
                        out.push(piece);
                        self.emitted_any = true;
                    }
                }
                None => break,
            }
        }
        out
    }
    pub fn flush(&mut self) -> Option<String> {
        let p = clean(&std::mem::take(&mut self.buf));
        self.emitted_any = false;
        (!p.is_empty()).then_some(p)
    }
}

/// A reply that only narrates a routine action the user just watched
/// happen ("Done.", "Opened Notepad.", "Playing it now."). After an action
/// these are not shown or spoken: the action is the answer. Anything with
/// information in it (a number, a question, a reason, a name of a problem)
/// is kept.
pub fn is_routine_narration(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    if t.contains('?') || t.contains(':') || t.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    let lower = t.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !(c.is_alphanumeric() || c == '\'')).filter(|w| !w.is_empty()).collect();
    if words.is_empty() || words.len() > 8 {
        return false;
    }
    // Problems and refusals are never routine.
    const BAD: &[&str] = &["can't", "cannot", "couldn't", "unable", "not", "no", "failed", "error", "sorry", "but", "however", "need", "needs", "blocked", "sign", "login", "permission"];
    if words.iter().any(|w| BAD.contains(w)) {
        return false;
    }
    const WHOLE: &[&str] = &["done", "all set", "got it", "okay", "ok", "sure", "there you go", "here you go", "you're all set", "all done", "on it", "there", "that's done", "it's done"];
    if WHOLE.contains(&words.join(" ").as_str()) {
        return true;
    }
    const VERBS: &[&str] = &[
        "done", "opened", "opening", "switched", "switching", "clicked", "clicking", "closed", "closing", "scrolled", "scrolling", "playing", "played", "paused", "pausing",
        "resumed", "resuming", "typed", "typing", "pressed", "pressing", "searched", "searching", "selected", "selecting", "launched", "launching", "went", "going", "navigated",
        "started", "starting", "stopped", "muted", "unmuted", "maximized", "minimized", "focused", "brought", "moved", "now",
    ];
    VERBS.contains(&words[0]) || (words[0] == "okay" || words[0] == "ok" || words[0] == "sure" || words[0] == "alright") && words.get(1).map(|w| VERBS.contains(w)).unwrap_or(false)
}

/// Glide thinking aloud about the person ("The user said this so I should
/// reply warmly.") instead of talking to them. Judged one sentence at a time.
pub fn is_inner_talk(sentence: &str) -> bool {
    let l = sentence.trim().trim_start_matches(['(', '*', '"', '\u{201C}']).to_lowercase().replace('\u{2019}', "'");
    let mut l = l.as_str();
    for lead in ["okay, ", "ok, ", "so, ", "so ", "hmm, ", "well, ", "since ", "because ", "given that ", "it seems ", "it looks like ", "it sounds like ", "looks like ", "seems like ", "i think ", "but ", "and "] {
        l = l.strip_prefix(lead).unwrap_or(l);
    }
    // "The user guide says..." is an answer; "the user says..." is not.
    const ABOUT: &[&str] = &[
        "said", "says", "asked", "asks", "wants", "wanted", "just", "has", "might", "may", "seems", "appears", "probably", "didn't", "doesn't", "gave", "gives", "told", "is saying", "is asking", "is just", "is talking",
        "is likely", "is probably", "is complimenting", "is praising", "is thanking", "is expressing", "is happy", "is giving", "is referring", "is responding", "is reacting", "is being", "is telling", "is not", "isn't", "was",
        "'s message", "'s request", "'s words", "'s last", "expressed", "complimented", "praised", "thanked", "mentioned", "likes",
    ];
    let word = |rest: &str, w: &str| rest.strip_prefix(w).is_some_and(|r| !r.starts_with(char::is_alphanumeric));
    for who in ["the user", "user", "this user", "the speaker"] {
        if let Some(rest) = l.strip_prefix(who) {
            if ABOUT.iter().any(|w| word(rest.trim_start(), w)) {
                return true;
            }
        }
    }
    const STARTS: &[&str] = &[
        "i should respond", "i should reply", "i should acknowledge", "i should just", "i should keep", "i should stay", "i should answer", "i should not respond", "i shouldn't respond", "i need to respond",
        "i need to reply", "i will respond", "i'll respond", "i'll reply with", "i'll acknowledge", "i'll keep my", "i'll stay quiet", "let me respond", "let me think about", "my response should", "my reply should", "no action needed", "no action is needed",
        "no action required", "no response needed", "no response is needed", "no reply needed", "no reply is needed", "no computer use", "this doesn't require", "this does not require", "this is just a compliment",
        "this is a compliment", "this is just feedback", "this is positive feedback", "there's no request", "there is no request", "there's no task", "there is no task", "there's nothing to act on", "nothing to act on",
    ];
    if STARTS.iter().any(|p| l.starts_with(p)) {
        return true;
    }
    // Deciding whether it was spoken to.
    let me = ["meant for me", "directed at me", "addressed to me", "aimed at me", "talking to me", "speaking to me", "intended for me"].iter().any(|p| l.contains(p));
    me && !l.contains('?') && !l.contains("sorry")
}

/// A reply without the sentences where Glide talks to itself, and without
/// any stray markup. May leave nothing.
pub fn strip_inner_talk(text: &str) -> String {
    let mut t = text.to_string();
    // <thinking>...</thinking> and the like, closed or not.
    for tag in ["thinking", "reasoning", "analysis", "scratchpad", "internal"] {
        while let Some(a) = t.to_ascii_lowercase().find(&format!("<{tag}>")) {
            let end = format!("</{tag}>");
            let b = t.to_ascii_lowercase()[a..].find(&end).map_or(t.len(), |i| a + i + end.len());
            t.replace_range(a..b, "");
        }
    }
    let mut out = String::new();
    let mut rest = t.as_str();
    while !rest.is_empty() {
        let mut end = rest.len();
        for (i, c) in rest.char_indices() {
            let after = i + c.len_utf8();
            if c == '\n' || (matches!(c, '.' | '!' | '?') && rest[after..].starts_with(char::is_whitespace)) {
                end = after;
                break;
            }
        }
        let (sentence, r) = rest.split_at(end);
        if !is_inner_talk(sentence) {
            out.push_str(sentence);
        }
        rest = r;
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chunks_early_and_cleanly() {
        let mut c = Chunker::default();
        let mut out = vec![];
        for d in ["Sure", ". Opening ", "**Notepad** now", ", then I'll type your note. Done", "!"] {
            out.extend(c.push(d));
        }
        out.extend(c.flush());
        assert_eq!(out, vec!["Sure.", "Opening Notepad now, then I'll type your note.", "Done!"]);
    }
    #[test]
    fn decimals_do_not_split() {
        let mut c = Chunker::default();
        let mut out = c.push("It costs 3.50 dollars today. ");
        out.extend(c.flush());
        assert_eq!(out, vec!["It costs 3.50 dollars today."]);
    }

    #[test]
    fn talking_to_itself_is_dropped_and_talking_to_people_is_kept() {
        for t in [
            "The user said good job, so I should respond warmly.",
            "The user is just complimenting me.",
            "It seems the user is talking to someone else.",
            "User wants me to acknowledge this.",
            "I should respond briefly.",
            "This doesn't seem to be directed at me.",
            "Okay, the user\u{2019}s message is a compliment.",
            "No action needed here.",
        ] {
            assert!(is_inner_talk(t), "{t}");
        }
        for t in [
            "Got you dude, no worries!",
            "The user guide says to hold the button for 5 seconds.",
            "The username is taken.",
            "Users say the battery is great.",
            "I should mention the last train leaves at 11.",
            "Were you talking to me?",
            "Sorry, wasn't sure that was meant for me.",
            "So the cheapest one is Anker.",
            "Just opened it.",
        ] {
            assert!(!is_inner_talk(t), "{t}");
        }
        assert_eq!(strip_inner_talk("The user said good job. I should respond warmly. Haha got you dude!"), "Haha got you dude!");
        assert_eq!(strip_inner_talk("<thinking>They like it.</thinking>Anytime!"), "Anytime!");
        assert_eq!(strip_inner_talk("The user is talking to someone else."), "");
        assert_eq!(strip_inner_talk("It costs $3.50 today.\nWant me to buy it?"), "It costs $3.50 today.\nWant me to buy it?");
    }

    #[test]
    fn routine_narration_is_recognised_but_answers_and_problems_are_not() {
        use super::is_routine_narration as r;
        for t in ["Done.", "Opened Notepad.", "Playing it now.", "Switching to Chrome.", "Okay, opening YouTube.", "All set!", "Scrolled down."] {
            assert!(r(t), "{t}");
        }
        for t in [
            "It's 3 PM.",
            "Which window, Work or Personal?",
            "I couldn't find a Contrast button.",
            "Opened it, but Instagram needs you to sign in.",
            "The pilot starts on 8 April.",
            "Yep, that green one is Muhammad.",
            "Sorry, that page didn't load.",
        ] {
            assert!(!r(t), "{t}");
        }
    }

}
