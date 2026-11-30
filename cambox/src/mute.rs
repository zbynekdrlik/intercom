//! Whether the mic is muted, and why. It starts muted. Only a button press unmutes it, and every
//! fault mutes it.
//!
//! Each fault also moves the epoch on. A press is applied only in the epoch it was read in, so a
//! press from before a fault can never unmute after it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub struct Mute {
    /// A copy of `state.muted` that the audio thread reads without the lock.
    muted: AtomicBool,
    state: Mutex<State>,
}

struct State {
    muted: bool,
    reason: String,
    epoch: u64,
}

impl Default for Mute {
    fn default() -> Self {
        Mute {
            muted: AtomicBool::new(true),
            state: Mutex::new(State {
                muted: true,
                reason: "muted since the start".to_string(),
                epoch: 0,
            }),
        }
    }
}

impl Mute {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::SeqCst)
    }

    /// Muted or not, and why.
    pub fn status(&self) -> (bool, String) {
        let state = self.lock();
        (state.muted, state.reason.clone())
    }

    pub fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    /// A fault: mute, and make every press read so far worthless.
    pub fn fault(&self, reason: &str) {
        let mut state = self.lock();
        state.muted = true;
        state.epoch += 1;
        reason.clone_into(&mut state.reason);
        self.muted.store(true, Ordering::SeqCst);
    }

    /// A single press that was read in `epoch`. `None` when a fault came in between, else whether
    /// the mic is muted now.
    pub fn press(&self, epoch: u64) -> Option<bool> {
        let mut state = self.lock();
        if state.epoch != epoch {
            return None;
        }
        state.muted = !state.muted;
        state.reason = if state.muted {
            "muted by the button"
        } else {
            "unmuted by the button"
        }
        .to_string();
        self.muted.store(state.muted, Ordering::SeqCst);
        Some(state.muted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_starts_muted_and_a_press_toggles_it() {
        let mute = Mute::default();
        assert_eq!(mute.status(), (true, "muted since the start".into()));
        assert_eq!(mute.press(0), Some(false));
        assert!(!mute.is_muted());
        assert_eq!(mute.press(0), Some(true));
        assert!(mute.is_muted());
    }

    #[test]
    fn a_fault_mutes_and_an_older_press_never_unmutes() {
        let mute = Mute::default();
        let before = mute.epoch();
        mute.press(before);
        mute.fault("the card is gone");
        assert!(mute.is_muted());
        assert_eq!(mute.press(before), None);
        assert_eq!(mute.status(), (true, "the card is gone".into()));
        assert_eq!(mute.press(mute.epoch()), Some(false));
    }
}
