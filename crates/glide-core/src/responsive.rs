//! Is the app Glide is about to act on able to take input?
//!
//! Glide checks the window in front right before each input action, from a
//! few cheap native signals (on Windows: `IsHungAppWindow`, a short
//! `SendMessageTimeout(WM_NULL)` ping, the busy cursor, the "(Not
//! Responding)" ghost window and a Windows Error Reporting dialog). It never
//! polls while idle and makes no model calls.
//!
//! - **Responsive:** act.
//! - **Busy** (loading, or slow to answer the ping): wait without sending
//!   anything. If the screen keeps changing, it is working; if it stays busy
//!   and the screen is still for a long time, treat it like a freeze.
//! - **Not responding** (Windows itself calls it hung): wait, tell the user
//!   after a moment, and give up after a limit. Nothing is clicked or typed
//!   in the meantime, so no input queues up behind the freeze.
//! - **Crashed** (an error-reporting dialog is in front): stop and tell the
//!   user. It will not recover by itself.
//!
//! After a freeze recovers, the screen may not be what Claude last saw, so
//! the agent does not continue blindly: it shows Claude the current screen
//! with a note, and Claude carries on from the last step it can see done.
//! Glide never closes, kills or restarts an app without the user asking.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppState {
    Responsive,
    Busy,
    NotResponding,
    Crashed,
    /// Windows refused to let Glide reach it (a window running with higher
    /// rights): Glide cannot and must not act on it.
    Blocked,
    /// The check itself failed (no window in front, an unexpected error):
    /// not known to be safe.
    Unknown,
}

/// The state of the window in front, and a name for it to tell the user.
#[derive(Clone, Debug, PartialEq)]
pub struct AppHealth {
    pub state: AppState,
    pub app: String,
}

impl AppHealth {
    pub fn ok() -> Self {
        AppHealth { state: AppState::Responsive, app: String::new() }
    }
}

/// How long to wait, in ms.
#[derive(Clone, Copy, Debug)]
pub struct WaitLimits {
    pub poll_ms: u64,
    /// Tell the user after this long without a response.
    pub notify_after_ms: u64,
    /// Busy with an unchanging screen this long looks frozen.
    pub busy_still_ms: u64,
    /// Give up after this long in total.
    pub give_up_ms: u64,
    /// A crash dialog: confirm for this long, then stop.
    pub crash_confirm_ms: u64,
}

impl Default for WaitLimits {
    fn default() -> Self {
        WaitLimits { poll_ms: 250, notify_after_ms: 2500, busy_still_ms: 8000, give_up_ms: 30_000, crash_confirm_ms: 750 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Ready: go ahead (after a short wait, or none).
    Proceed,
    /// Keep waiting; poll again after `poll_ms`.
    Wait,
    /// It was frozen and came back after `waited_ms`: look again before
    /// acting (the screen may have changed).
    Recovered { waited_ms: u64 },
    /// Still frozen (or crashed): stop the task and tell the user.
    GiveUp { state: AppState, waited_ms: u64 },
}

/// One wait, fed an observation per poll. Pure: time and observations come
/// from outside, so it is deterministic in tests.
#[derive(Clone, Debug)]
pub struct Waiter {
    lim: WaitLimits,
    t0: u64,
    /// Windows declared it hung, or it looked frozen (busy, screen still).
    froze: bool,
    worst: AppState,
    last_change_ms: u64,
    crashed_since: Option<u64>,
    notified: bool,
}

impl Waiter {
    pub fn new(now_ms: u64, lim: WaitLimits) -> Self {
        Waiter { lim, t0: now_ms, froze: false, worst: AppState::Responsive, last_change_ms: now_ms, crashed_since: None, notified: false }
    }

    /// Feed what the app looks like now and whether the screen changed since
    /// the previous poll.
    pub fn feed(&mut self, now_ms: u64, health: &AppHealth, screen_changed: bool) -> Step {
        let waited = now_ms.saturating_sub(self.t0);
        if screen_changed {
            self.last_change_ms = now_ms;
        }
        match health.state {
            AppState::Responsive => {
                self.crashed_since = None;
                if self.froze {
                    Step::Recovered { waited_ms: waited }
                } else {
                    Step::Proceed
                }
            }
            AppState::Crashed => {
                self.worst = AppState::Crashed;
                let since = *self.crashed_since.get_or_insert(now_ms);
                if now_ms.saturating_sub(since) >= self.lim.crash_confirm_ms {
                    Step::GiveUp { state: AppState::Crashed, waited_ms: waited }
                } else {
                    Step::Wait
                }
            }
            AppState::Blocked => Step::GiveUp { state: AppState::Blocked, waited_ms: waited },
            AppState::Unknown => {
                // Usually a moment between windows; if it lasts, stop.
                if waited >= 2000 {
                    Step::GiveUp { state: AppState::Unknown, waited_ms: waited }
                } else {
                    Step::Wait
                }
            }
            AppState::NotResponding => {
                self.froze = true;
                self.worst = AppState::NotResponding;
                self.crashed_since = None;
                if waited >= self.lim.give_up_ms {
                    Step::GiveUp { state: AppState::NotResponding, waited_ms: waited }
                } else {
                    Step::Wait
                }
            }
            AppState::Busy => {
                self.crashed_since = None;
                // Slow, not frozen, while the screen keeps changing (a page
                // loading, an app starting). Busy and still for long: frozen.
                if now_ms.saturating_sub(self.last_change_ms) >= self.lim.busy_still_ms {
                    self.froze = true;
                    if self.worst == AppState::Responsive {
                        self.worst = AppState::NotResponding;
                    }
                }
                if waited >= self.lim.give_up_ms {
                    Step::GiveUp { state: if self.froze { AppState::NotResponding } else { AppState::Busy }, waited_ms: waited }
                } else {
                    Step::Wait
                }
            }
        }
    }

    /// Time to tell the user (once): frozen for a while, or crashed.
    pub fn should_notify(&mut self, now_ms: u64) -> bool {
        if self.notified {
            return false;
        }
        let due = self.worst == AppState::Crashed || (self.froze && now_ms.saturating_sub(self.t0) >= self.lim.notify_after_ms);
        if due {
            self.notified = true;
        }
        due
    }

    pub fn poll_ms(&self) -> u64 {
        self.lim.poll_ms
    }
}

/// What to tell the user when Glide gives up waiting.
pub fn give_up_message(app: &str, state: AppState) -> String {
    let name = if app.trim().is_empty() { "The app".to_string() } else { app.trim().to_string() };
    match state {
        AppState::Crashed => format!("{name} seems to have crashed, so I stopped. Close or restart it when you're ready, then ask me again."),
        AppState::Blocked => format!("{name} is running with administrator rights, and Windows doesn't let me control it, so I stopped."),
        AppState::Unknown => "I couldn't tell whether the window in front can take input, so I stopped without clicking anything.".to_string(),
        _ => format!("{name} isn't responding, so I stopped and didn't click anything. Say \u{201C}try again\u{201D} when it's back, or close it yourself if it stays stuck."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(state: AppState) -> AppHealth {
        AppHealth { state, app: "Chrome".into() }
    }

    fn run(states: &[(u64, AppState, bool)]) -> (Step, bool) {
        let mut w = Waiter::new(0, WaitLimits::default());
        let mut notified = false;
        let mut last = Step::Wait;
        for (t, s, changed) in states {
            last = w.feed(*t, &h(*s), *changed);
            notified |= w.should_notify(*t);
            if last != Step::Wait {
                break;
            }
        }
        (last, notified)
    }

    #[test]
    fn responsive_apps_go_ahead_at_once() {
        assert_eq!(run(&[(0, AppState::Responsive, false)]), (Step::Proceed, false));
    }

    #[test]
    fn a_slow_app_that_keeps_drawing_is_waited_for_quietly_then_used() {
        // Loading for 6 s with the screen changing: slow, not frozen. No
        // re-check is needed and the user is not told anything.
        let mut obs: Vec<(u64, AppState, bool)> = (0..24).map(|i| (i * 250, AppState::Busy, true)).collect();
        obs.push((6000, AppState::Responsive, true));
        assert_eq!(run(&obs), (Step::Proceed, false));
    }

    #[test]
    fn busy_with_a_still_screen_for_long_counts_as_frozen() {
        let mut obs: Vec<(u64, AppState, bool)> = (0..40).map(|i| (i * 250, AppState::Busy, false)).collect();
        obs.push((10_000, AppState::Responsive, true));
        let (step, notified) = run(&obs);
        assert_eq!(step, Step::Recovered { waited_ms: 10_000 });
        assert!(notified, "the user was told while it looked frozen");
    }

    #[test]
    fn a_hung_app_that_recovers_needs_a_fresh_look() {
        let obs = [(0, AppState::NotResponding, false), (1000, AppState::NotResponding, false), (3000, AppState::NotResponding, false), (4000, AppState::Responsive, true)];
        let (step, notified) = run(&obs);
        assert_eq!(step, Step::Recovered { waited_ms: 4000 });
        assert!(notified, "told after 2.5 s");
        // Recovered before the notice was due: nobody is bothered.
        let (step, notified) = run(&[(0, AppState::NotResponding, false), (1000, AppState::Responsive, true)]);
        assert_eq!(step, Step::Recovered { waited_ms: 1000 });
        assert!(!notified);
    }

    #[test]
    fn a_freeze_that_persists_is_given_up_on() {
        let obs: Vec<(u64, AppState, bool)> = (0..=130).map(|i| (i * 250, AppState::NotResponding, false)).collect();
        assert_eq!(run(&obs).0, Step::GiveUp { state: AppState::NotResponding, waited_ms: 30_000 });
    }

    #[test]
    fn a_crash_dialog_stops_quickly_and_a_flicker_does_not() {
        let (step, notified) = run(&[(0, AppState::Crashed, false), (250, AppState::Crashed, false), (500, AppState::Crashed, false), (750, AppState::Crashed, false)]);
        assert_eq!(step, Step::GiveUp { state: AppState::Crashed, waited_ms: 750 });
        assert!(notified);
        // A dialog that goes away at once (it was something else): carry on.
        assert_eq!(run(&[(0, AppState::Crashed, false), (250, AppState::Responsive, false)]).0, Step::Proceed);
        assert!(give_up_message("Chrome", AppState::Crashed).contains("crashed"));
        let m = give_up_message("Chrome", AppState::NotResponding);
        assert!(m.contains("isn't responding") && !m.to_lowercase().contains("i closed") && !m.to_lowercase().contains("restarted"));
    }

    #[test]
    fn blocked_stops_at_once_and_unknown_stops_if_it_lasts() {
        assert_eq!(run(&[(0, AppState::Blocked, false)]).0, Step::GiveUp { state: AppState::Blocked, waited_ms: 0 });
        assert_eq!(run(&[(0, AppState::Unknown, false), (250, AppState::Responsive, false)]).0, Step::Proceed, "a moment between windows");
        let obs: Vec<(u64, AppState, bool)> = (0..=8).map(|i| (i * 250, AppState::Unknown, false)).collect();
        assert_eq!(run(&obs).0, Step::GiveUp { state: AppState::Unknown, waited_ms: 2000 });
        assert!(give_up_message("Registry Editor", AppState::Blocked).contains("administrator"));
    }
}

/// Screenshots and password fields. The focused-field check has three
/// answers, and only a definite "no password field" lets an unmasked image
/// out: a timed-out or failed check withholds the image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FocusPrivacy {
    Clear,
    /// A password field at this desktop rectangle (x, y, w, h).
    Protected([i32; 4]),
    Unknown,
}

/// What to do with a frame: Ok(None) send as is, Ok(Some(rect)) mask this
/// rectangle first, Err withhold the image.
pub fn screen_policy(redact: bool, focus: FocusPrivacy) -> Result<Option<[i32; 4]>, String> {
    match (redact, focus) {
        (false, _) | (true, FocusPrivacy::Clear) => Ok(None),
        (true, FocusPrivacy::Protected(r)) => Ok(Some(r)),
        (true, FocusPrivacy::Unknown) => Err("Screen withheld: Glide couldn't check whether a password field has focus. Ask them to move past it, or try again.".into()),
    }
}

#[cfg(test)]
mod privacy_tests {
    use super::*;
    #[test]
    fn an_unresolved_password_check_withholds_the_image() {
        assert_eq!(screen_policy(true, FocusPrivacy::Clear), Ok(None));
        assert_eq!(screen_policy(true, FocusPrivacy::Protected([1, 2, 3, 4])), Ok(Some([1, 2, 3, 4])));
        assert!(screen_policy(true, FocusPrivacy::Unknown).is_err(), "a stalled provider never means clear");
        assert_eq!(screen_policy(false, FocusPrivacy::Unknown), Ok(None), "redaction switched off by the user");
    }
}
