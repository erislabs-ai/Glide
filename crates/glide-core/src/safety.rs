//! Local safety backstop.
//!
//! The model is told to call `confirm_action` before consequential steps. This
//! module is the second line of defence that does not depend on the model: it
//! inspects the UI element under a click (via UI Automation on Windows), the
//! foreground window and typed text, and forces a spoken/visual confirmation
//! for purchases, payments, bookings, sending, posting, deleting and security
//! changes. Element names come from the screen and are therefore untrusted;
//! this check can only ever *add* friction, never remove it.

const CLICK_WORDS: &[(&str, &str)] = &[
    ("place order", "place an order"),
    ("buy now", "buy something"),
    ("buy", "buy something"),
    ("purchase", "make a purchase"),
    ("checkout", "check out"),
    ("check out", "check out"),
    ("pay ", "make a payment"),
    ("pay now", "make a payment"),
    ("confirm payment", "make a payment"),
    ("subscribe", "start a subscription"),
    ("book now", "make a booking"),
    ("reserve", "make a booking"),
    ("confirm booking", "make a booking"),
    ("send", "send a message"),
    ("reply all", "send a message"),
    ("post", "post publicly"),
    ("publish", "post publicly"),
    ("tweet", "post publicly"),
    ("share", "share something"),
    ("delete", "delete something"),
    ("remove account", "delete an account"),
    ("empty recycle bin", "permanently delete files"),
    ("uninstall", "uninstall software"),
    ("transfer", "transfer money"),
    ("withdraw", "move money"),
    ("factory reset", "reset the device"),
    ("turn off firewall", "change security settings"),
    ("disable", "change a setting"),
    ("change password", "change account security"),
    ("sign out of all", "change account security"),
];

/// Words that look risky but usually are not when they are the whole label.
const BENIGN: &[&str] = &["send feedback", "share screen", "post office", "repost settings", "postcode", "sender", "disable notifications"];

fn norm(s: &str) -> String {
    format!(" {} ", s.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Returns a reason if clicking an element with this accessible name needs
/// the user's OK.
pub fn assess_click(element_name: Option<&str>) -> Option<String> {
    let name = element_name?.trim();
    if name.is_empty() || name.chars().count() > 60 {
        return None; // long names are paragraphs/documents, not buttons
    }
    let n = norm(name);
    if BENIGN.iter().any(|b| n.contains(b)) {
        return None;
    }
    for (w, why) in CLICK_WORDS {
        // Whole-word match: "send" matches "Send" / "Send now", not "Sender".
        let w = w.trim();
        if n.contains(&format!(" {w} ")) || n.trim_start().starts_with(&format!("{w} ")) {
            return Some(format!("This will {why} (\u{201C}{}\u{201D}). Go ahead?", crate::actions::truncate(name, 40)));
        }
    }
    None
}

/// Chat apps: plain Enter sends.
const CHAT_APPS: &[&str] = &["whatsapp", "telegram", "signal", "slack", "teams", "discord", "messenger", "skype", "instagram"];
/// Email and social apps: Enter is a new line; Ctrl+Enter sends or posts.
const CTRL_ENTER_APPS: &[&str] = &["outlook", "gmail", "mail", "thunderbird", "linkedin", "twitter", "/ x", "facebook", "reddit"];

/// Would this Enter send a message? Plain Enter only sends in chat apps;
/// in Gmail/Outlook it just starts a new line, and only Ctrl+Enter sends.
pub fn assess_enter(window_title: Option<&str>, ctrl: bool) -> Option<String> {
    let t = window_title?.to_lowercase();
    let chat = CHAT_APPS.iter().any(|a| t.contains(a));
    let ctrl_app = CTRL_ENTER_APPS.iter().any(|a| t.contains(a));
    if chat || (ctrl && ctrl_app) {
        Some("This will send it. Go ahead?".to_string())
    } else {
        None
    }
}

/// Delete / Shift+Delete in Explorer or on the desktop removes files.
pub fn assess_delete_key(window_title: Option<&str>, shift: bool) -> Option<String> {
    let t = window_title.unwrap_or("").to_lowercase();
    let explorer = t.contains("file explorer") || t.ends_with(" - explorer") || t.is_empty() || t == "program manager";
    if shift && explorer {
        Some("That would permanently delete the selected files. Go ahead?".into())
    } else if explorer && !t.is_empty() {
        Some("That would delete the selected files. Go ahead?".into())
    } else {
        None
    }
}

const DANGEROUS_COMMANDS: &[&str] = &[
    "format ", "rm -rf", "rmdir /s", "del /s", "del /f", "rd /s", "remove-item", "reg delete", "bcdedit", "diskpart", "cipher /w",
    "set-executionpolicy", "netsh advfirewall", "set-mppreference", "vssadmin delete", "shutdown ", "takeown", "icacls",
];

/// Typed text that would be dangerous if it is a command.
pub fn assess_typed(text: &str) -> Option<String> {
    let t = text.to_lowercase();
    DANGEROUS_COMMANDS
        .iter()
        .find(|c| t.contains(*c))
        .map(|c| format!("That command (\u{201C}{}\u{201D}) can change or delete system data. Run it?", c.trim()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    Unclear,
}

/// Interpret a spoken reply to a confirmation prompt.
/// The kind of thing a confirmation asks about, so "ask once" can remember
/// an approval for the rest of the session.
pub fn permission_kind(question: &str) -> &'static str {
    let q = format!(" {} ", question.to_lowercase());
    let has = |ws: &[&str]| ws.iter().any(|w| q.contains(w));
    if has(&["watch", "observ", "keep an eye", "keep score"]) {
        "watching the screen"
    } else if has(&["buy", "purchase", "pay", "order", "checkout", "book ", "booking", "subscribe"]) {
        "purchases"
    } else if has(&["send", "email", "message", "post", "tweet", "reply", "publish", "share"]) {
        "sending and posting"
    } else if has(&["delete", "remove", "trash", "erase", "uninstall"]) {
        "deleting"
    } else if has(&["install", "download"]) {
        "installing"
    } else if has(&["setting", "security", "privacy", "password", "account", "permission"]) {
        "settings"
    } else {
        "other actions"
    }
}

/// "stop", "cancel that", "never mind": end the current task.
pub fn is_stop(text: &str) -> bool {
    let n = norm(&text.replace(|c: char| c.is_ascii_punctuation() && c != '\'', " "));
    let n = n.trim();
    let n = n.strip_prefix("glide ").unwrap_or(n).trim();
    ["stop", "stop it", "stop that", "stop stop", "cancel", "cancel it", "cancel that", "never mind", "nevermind", "wait stop", "that's enough", "thats enough", "enough", "halt", "abort", "pause", "hold on stop", "no stop"].contains(&n) || n.starts_with("stop ") && n.split_whitespace().count() <= 3
}

/// Sounds and acknowledgements that are not requests ("um", "okay", "hmm").
pub fn is_filler(text: &str) -> bool {
    let n = norm(&text.replace(|c: char| c.is_ascii_punctuation(), " "));
    n.split_whitespace().all(|w| ["um", "uh", "hmm", "hm", "mm", "mhm", "okay", "ok", "yeah", "yes", "right", "huh", "oh", "ah", "wow", "nice", "cool", "so", "well", "alright"].contains(&w))
}

pub fn parse_answer(s: &str) -> Answer {
    let n = norm(&s.replace(|c: char| c.is_ascii_punctuation(), " "));
    let no = [" no ", " nope ", " nah ", " don't ", " dont ", " don t ", " do not ", " stop ", " cancel ", " wait ", " hold on ", " never mind ", " not ", " deny ", " decline "];
    let yes = [
        " yes ", " yeah ", " yea ", " ya ", " yep ", " yup ", " sure ", " go ahead ", " do it ", " confirm ", " ok ", " okay ", " send it ", " please do ", " correct ", " affirmative ", " go for it ", " allow ", " approve ", " approved ", " proceed ", " continue ", " alright ", " all right ", " absolutely ", " of course ", " definitely ", " do that ", " go ", " buy it ", " delete it ", " install it ", " fine ",
    ];
    if no.iter().any(|w| n.contains(w)) {
        Answer::No
    } else if yes.iter().any(|w| n.contains(w)) {
        Answer::Yes
    } else {
        Answer::Unclear
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interruptions_and_kinds() {
        assert!(is_stop("Stop.") && is_stop("cancel that") && is_stop("Glide, stop!") && is_stop("never mind"));
        assert!(!is_stop("stop the music and open youtube please now"));
        assert!(is_filler("Um, okay.") && is_filler("") && !is_filler("play drake instead"));
        assert_eq!(permission_kind("Send the email to Sam?"), "sending and posting");
        assert_eq!(permission_kind("I'll keep watching your screen for score until you say stop. OK?"), "watching the screen");
        assert_eq!(permission_kind("Buy this for $20?"), "purchases");
    }

    #[test]
    fn spoken_answers() {
        for y in ["Yes.", "yeah go ahead", "Sure, do it", "okay", "Allow it", "go", "Yep, send it.", "Alright.", "of course"] {
            assert_eq!(parse_answer(y), Answer::Yes, "{y}");
        }
        for n in ["No.", "nah", "don't", "not now", "wait", "Cancel that"] {
            assert_eq!(parse_answer(n), Answer::No, "{n}");
        }
        assert_eq!(parse_answer("what's the weather"), Answer::Unclear);
    }

    #[test]
    fn clicks() {
        assert!(assess_click(Some("Place order")).is_some());
        assert!(assess_click(Some("Send")).is_some());
        assert!(assess_click(Some("Buy now")).is_some());
        assert!(assess_click(Some("Delete")).is_some());
        assert!(assess_click(Some("Sender")).is_none());
        assert!(assess_click(Some("Send feedback")).is_none());
        assert!(assess_click(Some("Search")).is_none());
        assert!(assess_click(Some("Compose")).is_none());
        assert!(assess_click(None).is_none());
        assert!(assess_click(Some("A long paragraph of text that mentions you can buy things here and other stuff")).is_none());
    }
    #[test]
    fn keys_and_text() {
        // New lines in an email body are fine; Ctrl+Enter sends.
        assert!(assess_enter(Some("Compose Mail - me@example.com - Gmail - Google Chrome"), false).is_none());
        assert!(assess_enter(Some("Compose Mail - me@example.com - Gmail - Google Chrome"), true).is_some());
        assert!(assess_enter(Some("Inbox - sam@example.com - Outlook"), true).is_some());
        // Chat apps send on plain Enter.
        assert!(assess_enter(Some("WhatsApp"), false).is_some());
        assert!(assess_enter(Some("Untitled - Notepad"), false).is_none());
        assert!(assess_delete_key(Some("Documents - File Explorer"), true).is_some());
        assert!(assess_delete_key(Some("Untitled - Notepad"), false).is_none());
        assert!(assess_typed("rm -rf /").is_some());
        assert!(assess_typed("hello world").is_none());
    }
    #[test]
    fn answers() {
        assert_eq!(parse_answer("Yes, go ahead."), Answer::Yes);
        assert_eq!(parse_answer("yeah"), Answer::Yes);
        assert_eq!(parse_answer("No, don't."), Answer::No);
        assert_eq!(parse_answer("okay"), Answer::Yes);
        assert_eq!(parse_answer("what's the weather"), Answer::Unclear);
        assert_eq!(parse_answer("not yet"), Answer::No);
    }
}
