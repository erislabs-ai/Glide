//! Watches what the microphone delivers: when to open it again, and when to
//! tell the user that nothing can be heard. Pure logic, so it is testable.

use std::time::{Duration, Instant};

/// Buffers arrive 50 times a second: once they flow, a gap this long means
/// the device is gone.
const GAP: Duration = Duration::from_millis(1500);
/// A device may need this long for its first buffer. Bluetooth headsets
/// switch to their call mode first, which takes seconds.
const FIRST_AUDIO: Duration = Duration::from_secs(6);
/// Tell the user after this long without any audio.
const TELL_NO_AUDIO: Duration = Duration::from_secs(5);
/// This much pure digital silence (samples at 16 kHz, 4 s) is not a quiet
/// room: the microphone is switched off, muted or blocked.
const SILENT_SAMPLES: usize = 4 * 16_000;
/// Peak level (of 32767) that still counts as digital silence.
const SILENT_PEAK: u16 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicState {
    /// Sound is arriving (first time, or again after trouble).
    Working,
    /// The device is open but sends nothing at all.
    NoAudio,
    /// The device sends only zeros.
    OnlySilence,
}

pub struct MicWatch {
    /// The device was last opened.
    opened: Instant,
    /// Audio last arrived, in this opening of the device.
    last_data: Option<Instant>,
    /// Nothing has arrived since, across openings.
    dry_since: Instant,
    silent: usize,
    state: Option<MicState>,
}

impl MicWatch {
    pub fn new(now: Instant) -> Self {
        MicWatch { opened: now, last_data: None, dry_since: now, silent: 0, state: None }
    }
    pub fn reopened(&mut self, now: Instant) {
        self.opened = now;
        self.last_data = None;
    }
    /// `samples` more have arrived (0: only time has passed), `peak` the
    /// loudest of them. Returns the state when it changed.
    pub fn push(&mut self, now: Instant, samples: usize, peak: u16) -> Option<MicState> {
        let mut next = None;
        if samples > 0 {
            self.last_data = Some(now);
            self.dry_since = now;
            if peak > SILENT_PEAK {
                self.silent = 0;
                next = Some(MicState::Working);
            } else {
                self.silent += samples;
                if self.silent >= SILENT_SAMPLES && self.state != Some(MicState::Working) {
                    next = Some(MicState::OnlySilence);
                }
            }
        } else if now.duration_since(self.dry_since) >= TELL_NO_AUDIO {
            next = Some(MicState::NoAudio);
        }
        if next.is_some() && next != self.state {
            self.state = next;
            return next;
        }
        None
    }
    /// The device should be closed and opened again.
    pub fn stalled(&self, now: Instant) -> bool {
        match self.last_data {
            Some(t) => now.duration_since(t) > GAP,
            None => now.duration_since(self.opened) > FIRST_AUDIO,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_slow_start_is_waited_for() {
        let t = Instant::now();
        let mut w = MicWatch::new(t);
        assert!(!w.stalled(t + ms(4000)));
        assert_eq!(w.push(t + ms(4000), 320, 500), Some(MicState::Working));
        assert!(!w.stalled(t + ms(5000)));
        assert!(w.stalled(t + ms(5600)), "audio flowed, then stopped");
        w.reopened(t + ms(6000));
        assert!(!w.stalled(t + ms(8000)), "a reopened device may be slow too");
        assert!(w.stalled(t + ms(12_100)));
    }

    #[test]
    fn no_audio_is_reported_once_even_across_reopens() {
        let t = Instant::now();
        let mut w = MicWatch::new(t);
        assert_eq!(w.push(t + ms(4900), 0, 0), None);
        w.reopened(t + ms(4950));
        assert_eq!(w.push(t + ms(5000), 0, 0), Some(MicState::NoAudio));
        assert_eq!(w.push(t + ms(9000), 0, 0), None);
        assert_eq!(w.push(t + ms(9100), 320, 90), Some(MicState::Working));
    }

    #[test]
    fn only_zeros_is_reported_but_a_noise_gate_is_not() {
        let t = Instant::now();
        let mut w = MicWatch::new(t);
        let said: Vec<_> = (0..300).filter_map(|i| w.push(t + ms(i * 20), 320, 0)).collect();
        assert_eq!(said, [MicState::OnlySilence]);
        // Heard once, then zeros between words: that is a noise gate.
        let mut w = MicWatch::new(t);
        w.push(t, 320, 4000);
        assert!((1..900).all(|i| w.push(t + ms(i * 20), 320, 0).is_none()));
    }
}
