//! Key names Claude uses (xdotool-style: "Return", "ctrl+s", "alt+Tab",
//! "super") -> Windows virtual-key codes. The codes are plain numbers, so this
//! lives in the portable core and is unit tested on any OS.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyCode {
    Vk(u16),
    /// A character with no stable VK (e.g. "@", "é"): sent as KEYEVENTF_UNICODE.
    Unicode(char),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Combo {
    pub mods: Vec<u16>,
    pub key: Option<KeyCode>,
}

pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12;
pub const VK_LWIN: u16 = 0x5B;
pub const VK_RETURN: u16 = 0x0D;
pub const VK_DELETE: u16 = 0x2E;

fn named(n: &str) -> Option<u16> {
    let l = n.to_ascii_lowercase();
    let vk = match l.as_str() {
        "return" | "enter" | "kp_enter" => 0x0D,
        "tab" | "iso_left_tab" => 0x09,
        "escape" | "esc" => 0x1B,
        "backspace" | "back_space" => 0x08,
        "delete" | "del" | "kp_delete" => 0x2E,
        "insert" | "ins" => 0x2D,
        "home" | "kp_home" => 0x24,
        "end" | "kp_end" => 0x23,
        "page_up" | "pageup" | "prior" | "pgup" => 0x21,
        "page_down" | "pagedown" | "next" | "pgdn" => 0x22,
        "up" | "kp_up" | "arrowup" => 0x26,
        "down" | "kp_down" | "arrowdown" => 0x28,
        "left" | "kp_left" | "arrowleft" => 0x25,
        "right" | "kp_right" | "arrowright" => 0x27,
        "space" | "spacebar" => 0x20,
        "ctrl" | "control" | "control_l" | "ctrl_l" => VK_CONTROL,
        "control_r" | "ctrl_r" => 0xA3,
        "shift" | "shift_l" => VK_SHIFT,
        "shift_r" => 0xA1,
        "alt" | "alt_l" | "option" => VK_MENU,
        "alt_r" | "altgr" => 0xA5,
        "super" | "super_l" | "super_r" | "win" | "windows" | "cmd" | "command" | "meta" | "meta_l" => VK_LWIN,
        "menu" | "apps" => 0x5D,
        "caps_lock" | "capslock" => 0x14,
        "num_lock" => 0x90,
        "scroll_lock" => 0x91,
        "print" | "printscreen" | "print_screen" => 0x2C,
        "pause" | "break" => 0x13,
        "minus" | "kp_subtract" => 0xBD,
        "plus" | "equal" | "kp_add" => 0xBB,
        "comma" => 0xBC,
        "period" | "kp_decimal" => 0xBE,
        "slash" | "kp_divide" => 0xBF,
        "backslash" => 0xDC,
        "semicolon" => 0xBA,
        "apostrophe" | "quoteright" => 0xDE,
        "grave" | "quoteleft" => 0xC0,
        "bracketleft" => 0xDB,
        "bracketright" => 0xDD,
        "xf86audiomute" | "volumemute" => 0xAD,
        "xf86audiolowervolume" | "volumedown" => 0xAE,
        "xf86audioraisevolume" | "volumeup" => 0xAF,
        "xf86audionext" => 0xB0,
        "xf86audioprev" => 0xB1,
        "xf86audioplay" | "xf86audiopause" => 0xB3,
        _ => {
            if let Some(num) = l.strip_prefix('f').and_then(|s| s.parse::<u16>().ok()) {
                if (1..=24).contains(&num) {
                    return Some(0x70 + num - 1);
                }
            }
            if let Some(d) = l.strip_prefix("kp_").and_then(|s| s.parse::<u16>().ok()) {
                if d <= 9 {
                    return Some(0x60 + d);
                }
            }
            return None;
        }
    };
    Some(vk)
}

fn single_char(c: char) -> KeyCode {
    match c {
        'a'..='z' => KeyCode::Vk(c.to_ascii_uppercase() as u16),
        'A'..='Z' | '0'..='9' => KeyCode::Vk(c as u16),
        ' ' => KeyCode::Vk(0x20),
        '-' => KeyCode::Vk(0xBD),
        '=' => KeyCode::Vk(0xBB),
        ',' => KeyCode::Vk(0xBC),
        '.' => KeyCode::Vk(0xBE),
        '/' => KeyCode::Vk(0xBF),
        ';' => KeyCode::Vk(0xBA),
        '`' => KeyCode::Vk(0xC0),
        '[' => KeyCode::Vk(0xDB),
        ']' => KeyCode::Vk(0xDD),
        '\\' => KeyCode::Vk(0xDC),
        '\'' => KeyCode::Vk(0xDE),
        other => KeyCode::Unicode(other),
    }
}

fn is_modifier(vk: u16) -> bool {
    matches!(vk, VK_SHIFT | VK_CONTROL | VK_MENU | VK_LWIN | 0xA0..=0xA5 | 0x5C)
}

/// Parse "ctrl+shift+t", "Return", "alt+F4", "super", "+" (a literal plus).
pub fn parse_combo(s: &str) -> Result<Combo, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty key".into());
    }
    // Allow a literal '+' as the final key: "ctrl++" or "+".
    let mut parts: Vec<&str> = s.split('+').collect();
    if s.ends_with("++") || s == "+" {
        parts.retain(|p| !p.is_empty());
        parts.push("plus");
    }
    let parts: Vec<&str> = parts.into_iter().map(str::trim).filter(|p| !p.is_empty()).collect();
    let mut mods = Vec::new();
    let mut key = None;
    for (i, p) in parts.iter().enumerate() {
        let code = if let Some(vk) = named(p) {
            KeyCode::Vk(vk)
        } else {
            let mut ch = p.chars();
            match (ch.next(), ch.next()) {
                (Some(c), None) => single_char(c),
                _ => return Err(format!("unknown key name '{p}' in '{s}'")),
            }
        };
        let last = i == parts.len() - 1;
        match code {
            KeyCode::Vk(vk) if is_modifier(vk) && !last => mods.push(vk),
            KeyCode::Vk(vk) if is_modifier(vk) && parts.len() == 1 => key = Some(KeyCode::Vk(vk)),
            KeyCode::Vk(vk) if is_modifier(vk) => mods.push(vk),
            c if last => key = Some(c),
            _ => return Err(format!("'{p}' is not a modifier in '{s}'")),
        }
    }
    Ok(Combo { mods, key })
}

/// Keys that need KEYEVENTF_EXTENDEDKEY with SendInput.
pub fn is_extended(vk: u16) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2C | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0x6F | 0x90 | 0xA3 | 0xA5 | 0xAD..=0xB3)
}

/// Human label for the HUD: "Ctrl+S".
pub fn pretty(s: &str) -> String {
    s.split('+')
        .map(|p| match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "Ctrl".to_string(),
            "alt" => "Alt".to_string(),
            "shift" => "Shift".to_string(),
            "super" | "win" | "cmd" | "meta" => "Win".to_string(),
            "return" | "enter" => "Enter".to_string(),
            "escape" | "esc" => "Esc".to_string(),
            "backspace" | "back_space" => "Backspace".to_string(),
            other => {
                let mut c = other.chars();
                match c.next() {
                    Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

#[cfg(test)]
mod tests {
    #[test]
    fn alt_c_is_the_talk_hotkey() {
        let c = super::parse_combo("alt+c").unwrap();
        assert_eq!(c.mods, vec![0x12]);
        assert_eq!(c.key, Some(super::KeyCode::Vk(0x43)));
        assert_eq!(super::pretty("alt+c"), "Alt+C");
    }

    use super::*;
    #[test]
    fn parses_common_combos() {
        assert_eq!(parse_combo("Return").unwrap(), Combo { mods: vec![], key: Some(KeyCode::Vk(0x0D)) });
        assert_eq!(parse_combo("ctrl+s").unwrap(), Combo { mods: vec![VK_CONTROL], key: Some(KeyCode::Vk(b'S' as u16)) });
        assert_eq!(parse_combo("alt+Tab").unwrap(), Combo { mods: vec![VK_MENU], key: Some(KeyCode::Vk(0x09)) });
        assert_eq!(parse_combo("ctrl+shift+t").unwrap().mods, vec![VK_CONTROL, VK_SHIFT]);
        assert_eq!(parse_combo("super").unwrap(), Combo { mods: vec![], key: Some(KeyCode::Vk(VK_LWIN)) });
        assert_eq!(parse_combo("F5").unwrap().key, Some(KeyCode::Vk(0x74)));
        assert_eq!(parse_combo("ctrl++").unwrap(), Combo { mods: vec![VK_CONTROL], key: Some(KeyCode::Vk(0xBB)) });
        assert_eq!(parse_combo("@").unwrap().key, Some(KeyCode::Unicode('@')));
        assert!(parse_combo("ctrl+nonsense").is_err());
        assert!(parse_combo("a+b").is_err());
    }
    #[test]
    fn pretty_labels() {
        assert_eq!(pretty("ctrl+s"), "Ctrl+S");
        assert_eq!(pretty("Return"), "Enter");
        assert_eq!(pretty("alt+Tab"), "Alt+Tab");
    }
}
