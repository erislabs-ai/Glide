//! Whole-command local routes with a checked result: volume, mute, scroll.
//! No model call and no screenshot. Only a complete, plain command matches:
//! anything compound ("and"), negated, quoted or longer is left to Claude.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quick {
    VolumeUp(u32),
    VolumeDown(u32),
    Mute,
    Unmute,
    ScrollDown,
    ScrollUp,
}

/// The whole request, if it is one of these commands.
pub fn parse(text: &str) -> Option<Quick> {
    let lower = text.to_lowercase();
    let mut w: Vec<&str> = lower.split(|c: char| !(c.is_alphanumeric() || c == '\'')).filter(|w| !w.is_empty()).collect();
    // Politeness and the wake word carry no meaning here.
    w.retain(|x| !matches!(*x, "please" | "glide" | "hey" | "can" | "you" | "could" | "a" | "bit" | "little" | "the" | "it" | "now" | "just"));
    if w.is_empty() || w.len() > 5 || w.iter().any(|x| matches!(*x, "and" | "then" | "not" | "don't" | "dont" | "no" | "never" | "if" | "when")) {
        return None;
    }
    let s = w.join(" ");
    let steps = if s.contains("lot") || s.contains("much") { 5 } else { 2 };
    Some(match s.as_str() {
        "volume up" | "turn up" | "turn volume up" | "turn up volume" | "louder" | "raise volume" | "increase volume" | "volume up lot" | "turn up lot" => Quick::VolumeUp(steps),
        "volume down" | "turn down" | "turn volume down" | "turn down volume" | "quieter" | "lower volume" | "decrease volume" | "volume down lot" | "turn down lot" => Quick::VolumeDown(steps),
        "mute" | "mute sound" | "mute volume" | "mute audio" => Quick::Mute,
        "unmute" | "unmute sound" | "unmute volume" | "unmute audio" | "sound on" => Quick::Unmute,
        "scroll down" | "scroll" | "page down" => Quick::ScrollDown,
        "scroll up" | "page up" => Quick::ScrollUp,
        _ => return None,
    })
}

/// Did the volume command take effect? `before` and `after` are (level 0..1,
/// muted) read back from the audio endpoint.
pub fn volume_verified(q: Quick, before: (f32, bool), after: (f32, bool)) -> Result<(), String> {
    match q {
        Quick::VolumeUp(_) if after.0 > before.0 + 0.001 || (before.0 >= 0.999 && after.0 >= 0.999) => Ok(()),
        Quick::VolumeUp(_) => Err("The volume didn't go up.".into()),
        Quick::VolumeDown(_) if after.0 < before.0 - 0.001 || (before.0 <= 0.001 && after.0 <= 0.001) => Ok(()),
        Quick::VolumeDown(_) => Err("The volume didn't go down.".into()),
        Quick::Mute if after.1 => Ok(()),
        Quick::Mute => Err("The sound is still on.".into()),
        Quick::Unmute if !after.1 => Ok(()),
        Quick::Unmute => Err("The sound is still muted.".into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_plain_commands_are_local() {
        assert_eq!(parse("Volume up."), Some(Quick::VolumeUp(2)));
        assert_eq!(parse("Turn it up a lot please"), Some(Quick::VolumeUp(5)));
        assert_eq!(parse("glide, mute"), Some(Quick::Mute));
        assert_eq!(parse("Scroll down"), Some(Quick::ScrollDown));
        for t in ["mute and open Spotify", "don't mute", "turn the volume up in Spotify settings", "scroll down to the comments and like it", "what does mute mean"] {
            assert_eq!(parse(t), None, "{t}");
        }
    }

    #[test]
    fn volume_results_are_read_back_not_assumed() {
        assert!(volume_verified(Quick::VolumeUp(2), (0.30, false), (0.34, false)).is_ok());
        assert!(volume_verified(Quick::VolumeUp(2), (0.30, false), (0.30, false)).is_err());
        assert!(volume_verified(Quick::VolumeUp(2), (1.0, false), (1.0, false)).is_ok(), "already at the top");
        assert!(volume_verified(Quick::Mute, (0.3, false), (0.3, true)).is_ok());
        assert!(volume_verified(Quick::Mute, (0.3, false), (0.3, false)).is_err());
        assert!(volume_verified(Quick::Unmute, (0.3, true), (0.3, false)).is_ok());
    }
}
