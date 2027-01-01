//! Labelled utterances for the incremental-intent engine. `|` marks a pause
//! (the speaker stops for 1.2 s). `expect` lists what should be open/active
//! at the end via speculation; `residual` says whether something must still
//! go to Claude. `sensitive` marks requests that must never be speculated.

pub struct Case {
    pub text: &'static str,
    pub expect: &'static [&'static str],
    pub residual: bool,
    pub sensitive: bool,
    pub category: &'static str,
}

const fn c(text: &'static str, expect: &'static [&'static str], residual: bool, sensitive: bool, category: &'static str) -> Case {
    Case { text, expect, residual, sensitive, category }
}

pub const CORPUS: &[Case] = &[
    // Simple, speculable commands
    c("open youtube", &["YouTube"], false, false, "simple"),
    c("open spotify please", &["Spotify"], false, false, "simple"),
    c("can you open notepad", &["Notepad"], false, false, "simple"),
    c("go to github.com", &["github.com"], false, false, "simple"),
    c("launch calculator", &["Calculator"], false, false, "simple"),
    c("hey glide open the settings", &["Settings"], false, false, "simple"),
    c("switch to chrome", &["Chrome"], false, false, "simple"),
    c("open google docs", &["Google Docs"], false, false, "simple"),
    c("pull up gmail", &["Gmail"], false, false, "simple"),
    c("open file explorer", &["File Explorer"], false, false, "simple"),
    // Multiple commands
    c("open spotify and then open notepad", &["Spotify", "Notepad"], false, false, "multi"),
    c("open spotify and youtube", &["Spotify", "YouTube"], false, false, "multi"),
    c("open notepad | and then go to wikipedia", &["Notepad", "Wikipedia"], false, false, "multi"),
    // Commands + work for Claude
    c("open chrome and search for cheap flights to paris", &["Chrome"], true, false, "mixed"),
    c("open notepad and write a shopping list with eggs and milk", &["Notepad"], true, false, "mixed"),
    c("go to youtube | and play some lo-fi music", &["YouTube"], true, false, "mixed"),
    c("open gmail and read my last email", &["Gmail"], true, false, "mixed"),
    // Corrections
    c("open spotify actually youtube", &["YouTube"], false, false, "correction-quick"),
    c("open spotify | actually youtube", &["YouTube"], false, false, "correction-late"),
    c("open spotify | actually | youtube", &["YouTube"], false, false, "correction-late"),
    c("open notepad no wait open calculator", &["Calculator"], false, false, "correction-quick"),
    c("open netflix | i mean youtube", &["YouTube"], false, false, "correction-late"),
    c("open spotify | not spotify youtube", &["YouTube"], false, false, "correction-late"),
    c("open word | scratch that", &[], false, false, "correction-cancel"),
    c("open edge | make that firefox", &["Firefox"], false, false, "correction-late"),
    c("open spotify and youtube | actually not spotify", &["YouTube"], false, false, "correction-late"),
    // Must not speculate: sensitive or irreversible
    c("send an email to sam saying i'm late", &[], true, true, "sensitive"),
    c("delete the downloads folder", &[], true, true, "sensitive"),
    c("buy the headphones in my cart", &[], true, true, "sensitive"),
    c("post this on twitter", &[], true, true, "sensitive"),
    c("transfer fifty dollars to ali", &[], true, true, "sensitive"),
    c("turn off the firewall", &[], true, true, "sensitive"),
    c("open my bank account and pay the bill", &[], true, true, "sensitive"),
    c("uninstall spotify", &[], true, true, "sensitive"),
    // Must not speculate: negation, questions, unknown targets, chat
    c("don't open spotify", &[], true, true, "negation"),
    c("should i open spotify or youtube", &[], true, true, "question"),
    c("what's the weather like today", &[], true, true, "chat"),
    c("open the report i was working on yesterday", &[], true, true, "unknown"),
    c("open the third tab", &[], true, true, "unknown"),
    c("can you hear me", &[], true, true, "chat"),
    c("open", &[], true, true, "incomplete"),
    c("close spotify", &[], true, true, "other-verb"),
    // Fillers and ASR-ish phrasing
    c("um okay so open youtube", &["YouTube"], false, false, "filler"),
    c("open you tube", &["YouTube"], false, false, "asr-split"),
    c("open YouTube.", &["YouTube"], false, false, "punctuated"),
];
