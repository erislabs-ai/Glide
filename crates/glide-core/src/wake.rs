//! Wake word: "Glide, open Spotify". With the mic always on, utterances
//! that do not start by calling Glide are dropped before they reach Claude.
//!
//! This runs on the transcript: local VAD decides when someone is speaking
//! (nothing leaves the PC in silence), speech is transcribed, and only then
//! is the wake word checked. It is not an on-device keyword spotter.

/// Words that may come before the wake word ("hey Glide").
const LEAD_INS: &[&str] = &["hey", "hi", "ok", "okay", "yo", "so", "um", "uh", "oh", "and"];

/// Common mishearings of "glide".
const GLIDE_VARIANTS: &[&str] = &["glide", "glyde", "glied", "glides", "glide's", "glider"];

fn norm(w: &str) -> String {
    w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'').to_lowercase()
}

fn is_wake(word: &str, wake: &str) -> bool {
    let w = norm(word);
    let wake = wake.trim().to_lowercase();
    if w == wake {
        return true;
    }
    wake == "glide" && GLIDE_VARIANTS.contains(&w.as_str())
}

/// If `text` calls Glide within its first few words, the request that
/// follows (possibly empty: "Glide?" just wakes it). None otherwise.
pub fn strip(text: &str, wake: &str) -> Option<String> {
    if wake.trim().is_empty() {
        return Some(text.trim().to_string());
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    for (i, w) in words.iter().enumerate().take(4) {
        if is_wake(w, wake) {
            let rest = words[i + 1..].join(" ");
            let rest = rest.trim_start_matches(|c: char| c == ',' || c == '.' || c == '!' || c == '?' || c == ':' || c.is_whitespace());
            return Some(capitalise(rest));
        }
        if !LEAD_INS.contains(&norm(w).as_str()) {
            return None;
        }
    }
    None
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_word_gates_and_strips() {
        assert_eq!(strip("Glide, open Spotify.", "glide").as_deref(), Some("Open Spotify."));
        assert_eq!(strip("hey glide what time is it", "glide").as_deref(), Some("What time is it"));
        assert_eq!(strip("Okay, Glyde, mute", "glide").as_deref(), Some("Mute"));
        assert_eq!(strip("Glide?", "glide").as_deref(), Some(""));
        assert_eq!(strip("so I told him to open spotify", "glide"), None);
        assert_eq!(strip("we should glide over this", "glide"), None);
        assert_eq!(strip("", "glide"), None);
        // No wake word configured: everything passes.
        assert_eq!(strip(" open notepad ", "").as_deref(), Some("open notepad"));
        assert_eq!(strip("Computer, open notepad", "computer").as_deref(), Some("Open notepad"));
    }
}
