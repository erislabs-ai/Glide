//! Decides which recording device to open. Pure logic, so it is testable.
//!
//! Windows' default recording device is not always a microphone: with a
//! virtual or USB microphone installed, the default is often still the sound
//! card's Line In. That jack hums a little, so it does not even look silent.

/// A recording device that is connected and enabled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Input {
    /// waveIn device number.
    pub id: u32,
    pub name: String,
    /// A microphone or headset, not Line In, Stereo Mix or a digital input.
    pub is_mic: bool,
    /// Windows' default device.
    pub default: bool,
    /// Windows' default communications device.
    pub default_comm: bool,
}

/// The device to open: the one the user chose, if it is connected, else
/// Windows' default. A default that is not a microphone is passed over when
/// there is a real one. None: no device is known (let Windows decide).
pub fn choose<'a>(inputs: &'a [Input], wanted: &str) -> Option<&'a Input> {
    let wanted = wanted.trim();
    let by_name = || inputs.iter().find(|i| !wanted.is_empty() && i.name.trim().eq_ignore_ascii_case(wanted));
    by_name()
        .or_else(|| inputs.iter().find(|i| i.is_mic && i.default))
        .or_else(|| inputs.iter().find(|i| i.is_mic && i.default_comm))
        .or_else(|| inputs.iter().find(|i| i.is_mic))
        .or_else(|| inputs.iter().find(|i| i.default))
        .or_else(|| inputs.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(id: u32, name: &str, is_mic: bool, default: bool) -> Input {
        Input { id, name: name.into(), is_mic, default, default_comm: default }
    }
    fn id(inputs: &[Input], wanted: &str) -> Option<u32> {
        choose(inputs, wanted).map(|i| i.id)
    }

    #[test]
    fn a_line_in_default_gives_way_to_a_real_microphone() {
        // The reported PC: WO Mic installed, Windows' default is Line In.
        let v = [input(0, "Line In (Realtek High Definition Audio)", false, true), input(1, "Microphone (WO Mic Device)", true, false)];
        assert_eq!(id(&v, ""), Some(1));
    }

    #[test]
    fn a_default_microphone_is_kept() {
        let v = [input(0, "Microphone (WO Mic Device)", true, false), input(1, "Headset (AMB)", true, true)];
        assert_eq!(id(&v, ""), Some(1));
    }

    #[test]
    fn the_communications_default_breaks_a_tie() {
        let mut v = [input(0, "Line In", false, true), input(1, "Microphone A", true, false), input(2, "Microphone B", true, false)];
        v[0].default_comm = false;
        v[2].default_comm = true;
        assert_eq!(id(&v, ""), Some(2));
    }

    #[test]
    fn the_users_choice_wins_while_it_is_connected() {
        let v = [input(0, "Line In (Realtek)", false, false), input(1, "Microphone (WO Mic Device)", true, true)];
        assert_eq!(id(&v, "line in (realtek) "), Some(0), "even if it is not a microphone");
        assert_eq!(id(&v, "Headset (gone)"), Some(1), "unplugged: automatic until it is back");
    }

    #[test]
    fn without_a_microphone_the_default_is_used() {
        let v = [input(0, "Stereo Mix", false, false), input(1, "Line In", false, true)];
        assert_eq!(id(&v, ""), Some(1));
        assert_eq!(id(&[], "Microphone"), None);
    }
}
