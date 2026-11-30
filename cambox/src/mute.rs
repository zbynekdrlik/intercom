//! Whether the mic is muted, and why. It starts muted. Only a button press unmutes it, and every
//! fault mutes it.
//!
//! Each fault also moves the epoch on. A press is applied only in the epoch it was read in, so a
//! press from before a fault can never unmute after it.
//!
//! The cause tells a mute the cameraman chose (`user`, or `start` before his first press) from one a
//! fault forced on an open mic (its code). A fault while the mic is muted already changes nothing he
//! hears, so it keeps the cause he chose; the status shows the fault elsewhere.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Why the mic is muted (or, unmuted, `User`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// Muted since the start; nobody pressed yet.
    Start,
    /// The cameraman's own press.
    User,
    /// A fault muted an open mic. The code is in the status.
    Fault(&'static str),
}

impl Cause {
    /// The status's `mute_reason`: `user`, `start` or the fault's code.
    pub fn code(self) -> &'static str {
        match self {
            Cause::Start => "start",
            Cause::User => "user",
            Cause::Fault(code) => code,
        }
    }
}

pub struct Mute {
    /// A copy of `state.muted` that the audio thread reads without the lock.
    muted: AtomicBool,
    state: Mutex<State>,
}

struct State {
    muted: bool,
    reason: String,
    cause: Cause,
    epoch: u64,
}

impl Default for Mute {
    fn default() -> Self {
        Mute {
            muted: AtomicBool::new(true),
            state: Mutex::new(State {
                muted: true,
                reason: "muted since the start".to_string(),
                cause: Cause::Start,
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

    pub fn cause(&self) -> Cause {
        self.lock().cause
    }

    pub fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    /// A fault: mute, and make every press read so far worthless. `code` is a short machine code.
    pub fn fault(&self, code: &'static str, reason: &str) {
        let mut state = self.lock();
        state.epoch += 1;
        if !state.muted {
            state.muted = true;
            state.cause = Cause::Fault(code);
            reason.clone_into(&mut state.reason);
            self.muted.store(true, Ordering::SeqCst);
        }
    }

    /// A single press that was read in `epoch`. `None` when a fault came in between, else whether
    /// the mic is muted now.
    pub fn press(&self, epoch: u64) -> Option<bool> {
        let mut state = self.lock();
        if state.epoch != epoch {
            return None;
        }
        state.muted = !state.muted;
        state.cause = Cause::User;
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
        assert_eq!(mute.cause(), Cause::Start);
        assert_eq!(mute.press(0), Some(false));
        assert!(!mute.is_muted());
        assert_eq!(mute.press(0), Some(true));
        assert!(mute.is_muted());
        assert_eq!(mute.cause(), Cause::User);
    }

    #[test]
    fn a_fault_mutes_an_open_mic_and_an_older_press_never_unmutes() {
        let mute = Mute::default();
        let before = mute.epoch();
        mute.press(before);
        mute.fault("card_error", "the card is gone");
        assert!(mute.is_muted());
        assert_eq!(mute.cause(), Cause::Fault("card_error"));
        assert_eq!(mute.press(before), None);
        assert_eq!(mute.status(), (true, "the card is gone".into()));
        assert_eq!(mute.press(mute.epoch()), Some(false));
        assert_eq!(mute.cause(), Cause::User);
    }

    #[test]
    fn a_fault_on_a_muted_mic_keeps_the_chosen_cause_but_still_voids_presses() {
        let mute = Mute::default();
        let before = mute.epoch();
        mute.fault("button_lost", "lost events");
        assert_eq!(
            (mute.cause(), mute.status().1.as_str()),
            (Cause::Start, "muted since the start")
        );
        assert_eq!(mute.press(before), None);
        mute.press(mute.epoch());
        mute.press(mute.epoch());
        mute.fault("card_error", "x");
        assert_eq!(mute.cause(), Cause::User);
    }
}
