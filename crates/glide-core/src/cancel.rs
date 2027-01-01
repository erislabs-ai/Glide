//! Generation-based cancellation.
//!
//! Every user interaction gets a new generation number. Work started for an
//! older generation keeps its [`CancelToken`]; the moment the global
//! generation moves on (barge-in, stop button, emergency hotkey, new request)
//! every token from the old generation reports cancelled. The action executor
//! checks the token immediately before each input event, so a stale model
//! response can never move the mouse.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Clone, Default, Debug)]
pub struct Generation(Arc<AtomicU64>, Arc<AtomicBool>, Arc<AtomicBool>);

impl Generation {
    pub fn new() -> Self {
        Self::default()
    }
    /// Invalidate all outstanding tokens and return a token for the new generation.
    pub fn advance(&self) -> CancelToken {
        let g = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        self.1.store(false, Ordering::SeqCst);
        self.2.store(false, Ordering::SeqCst);
        CancelToken { gen: g, global: self.0.clone(), paused: self.1.clone(), hold: self.2.clone() }
    }
    /// Let the current work think but not act yet (it started before the
    /// user's words were final), or release it.
    pub fn hold_actions(&self, on: bool) {
        self.2.store(on, Ordering::SeqCst);
    }
    /// Hold the current work at its next step (the user started talking) or
    /// let it continue.
    pub fn pause(&self, on: bool) {
        self.1.store(on, Ordering::SeqCst);
    }
    pub fn is_paused(&self) -> bool {
        self.1.load(Ordering::SeqCst)
    }
    /// Invalidate everything without starting new work (stop button).
    pub fn cancel_all(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
        self.1.store(false, Ordering::SeqCst);
        self.2.store(false, Ordering::SeqCst);
    }
    pub fn current(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
    pub fn token(&self) -> CancelToken {
        CancelToken { gen: self.current(), global: self.0.clone(), paused: self.1.clone(), hold: self.2.clone() }
    }
}

#[derive(Clone, Debug)]
pub struct CancelToken {
    gen: u64,
    global: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
    hold: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn is_cancelled(&self) -> bool {
        self.global.load(Ordering::SeqCst) != self.gen
    }
    pub fn generation(&self) -> u64 {
        self.gen
    }
    /// A token that is never cancelled (tests, tools).
    pub fn never() -> Self {
        let g = Arc::new(AtomicU64::new(0));
        CancelToken { gen: 0, global: g, paused: Arc::new(AtomicBool::new(false)), hold: Arc::new(AtomicBool::new(false)) }
    }
    /// Block while actions are held. Returns false if it was cancelled.
    pub fn wait_until_actions_allowed(&self) -> bool {
        while self.hold.load(Ordering::SeqCst) && !self.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        !self.is_cancelled()
    }
    /// Block while the work is paused. Returns false if it was cancelled.
    pub fn wait_if_paused(&self) -> bool {
        while self.paused.load(Ordering::SeqCst) && !self.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        !self.is_cancelled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn advancing_cancels_old_tokens() {
        let g = Generation::new();
        let a = g.advance();
        assert!(!a.is_cancelled());
        let b = g.advance();
        assert!(a.is_cancelled());
        assert!(!b.is_cancelled());
        g.cancel_all();
        assert!(b.is_cancelled());
        // Pausing holds work until resumed or cancelled.
        let c = g.advance();
        g.pause(true);
        let c2 = c.clone();
        let h = std::thread::spawn(move || c2.wait_if_paused());
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(!h.is_finished());
        g.pause(false);
        assert!(h.join().unwrap());
    }
}
