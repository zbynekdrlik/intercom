//! Whether the mic is muted, and why. It starts muted, and every fault mutes it. Only a button press
//! unmutes it, but for the one mute that ends by itself (below).
//!
//! Each fault also moves the epoch on. A press is applied only in the epoch it was read in, so a
//! press from before a fault can never unmute after it.
//!
//! The cause tells a mute the cameraman chose (`user`, or `start` before his first press) from one a
//! fault forced on an open mic (its code). A fault while the mic is muted already changes nothing he
//! hears, so it keeps the cause he chose; the status shows the fault elsewhere.
//!
//! One mute ends by itself (intercom#119, [`Mute::stuck`]): while the button's reader stands still an
//! open mic is off, because he could not switch it off himself. The kernel keeps his presses
//! meanwhile, so when the reader runs again the mic is what he left it, and a press from meanwhile
//! counts from there. Any other mute that comes in between takes over and stays.
//!
//! The cutter can switch an open mic OFF from the level page (intercom#80, [`Mute::remote`]): the
//! hub's TEXT command. It is no fault: it leaves the epoch alone, so the button reader keeps its
//! devices open and the cameraman's next single press unmutes exactly as after his own mute. The
//! cutter never switches a mic on.

use std::sync::atomic::{AtomicBool, Ordering};

use intercom_audio::pi_mutex::{PiMutex, PiMutexGuard};

/// Why the mic is muted (or, unmuted, `User`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// Muted since the start; nobody pressed yet.
    Start,
    /// The cameraman's own press.
    User,
    /// A fault muted an open mic. The code is in the status.
    Fault(&'static str),
    /// The cutter switched the open mic off from the level page (intercom#80).
    Cutter,
    /// The mic is open, but off while the button's reader stands still (intercom#119).
    Stuck,
}

impl Cause {
    /// The status's `mute_reason`: `user`, `start` or the fault's code.
    pub fn code(self) -> &'static str {
        match self {
            Cause::Start => "start",
            Cause::User => "user",
            Cause::Cutter => "cutter",
            Cause::Stuck => "button_stuck",
            Cause::Fault(code) => code,
        }
    }
}

pub struct Mute {
    /// A copy of `state.muted` that the audio thread reads without the lock.
    muted: AtomicBool,
    /// The receive thread takes it for the cutter's command, so its holder is lent the priority.
    state: PiMutex<State>,
}

struct State {
    muted: bool,
    reason: String,
    cause: Cause,
    epoch: u64,
    /// When [`Mute::stuck`] muted it, on the reader's clock.
    stuck_at_us: u64,
}

impl State {
    /// Muted for a cause that stays. A stuck reader is none.
    fn stays_muted(&self) -> bool {
        self.muted && self.cause != Cause::Stuck
    }
}

impl Default for Mute {
    fn default() -> Self {
        Mute {
            muted: AtomicBool::new(true),
            state: PiMutex::new(State {
                muted: true,
                reason: "muted since the start".to_string(),
                cause: Cause::Start,
                epoch: 0,
                stuck_at_us: 0,
            }),
        }
    }
}

impl Mute {
    fn lock(&self) -> PiMutexGuard<'_, State> {
        self.state.lock()
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::SeqCst)
    }

    /// Muted or not, and why.
    pub fn status(&self) -> (bool, String) {
        let (muted, reason, _) = self.snapshot();
        (muted, reason)
    }

    /// [`Mute::status`] and [`Mute::cause`] of the same moment.
    pub fn snapshot(&self) -> (bool, String, Cause) {
        let state = self.lock();
        (state.muted, state.reason.clone(), state.cause)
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
        if !state.stays_muted() {
            state.muted = true;
            state.cause = Cause::Fault(code);
            reason.clone_into(&mut state.reason);
            self.muted.store(true, Ordering::SeqCst);
        }
    }

    /// The cutter's remote mute (intercom#80): mute an open mic with cause `cutter`. `false` when
    /// it was muted already (nothing changes, not even the cause). The epoch stays, so a press read
    /// before still counts: it toggles the mic from what it is NOW, i.e. unmutes it. Not so while the
    /// button's reader stands still: a press that waits there was his own mute, so it is voided.
    pub fn remote(&self) -> bool {
        let mut state = self.lock();
        if state.stays_muted() {
            return false;
        }
        if state.cause == Cause::Stuck {
            state.epoch += 1;
        }
        state.muted = true;
        state.cause = Cause::Cutter;
        "muted remotely by the cutter".clone_into(&mut state.reason);
        self.muted.store(true, Ordering::SeqCst);
        true
    }

    /// The button's reader stands still: an open mic is off until [`Mute::runs_again`]. `false` when
    /// it was muted already. The epoch stays: no press is lost.
    pub fn stuck(&self, now_us: u64) -> bool {
        let mut state = self.lock();
        if state.muted {
            // It still stands still, or does again: a pass from before now has not read everything.
            if state.cause == Cause::Stuck {
                state.stuck_at_us = now_us;
            }
            return false;
        }
        state.muted = true;
        state.cause = Cause::Stuck;
        state.stuck_at_us = now_us;
        "power button: its reader is stuck".clone_into(&mut state.reason);
        self.muted.store(true, Ordering::SeqCst);
        true
    }

    /// The reader has read everything that waited, in a pass that began at `pass_us`. `true` when
    /// this opened the mic. Not when it stood still within that pass: a press may wait again.
    pub fn runs_again(&self, pass_us: u64) -> bool {
        let mut state = self.lock();
        if state.cause != Cause::Stuck || state.stuck_at_us > pass_us {
            return false;
        }
        state.muted = false;
        state.cause = Cause::User;
        "open again: the power button is read again".clone_into(&mut state.reason);
        self.muted.store(false, Ordering::SeqCst);
        true
    }

    /// A single press that was read in `epoch`. `None` when a fault came in between, else whether
    /// the mic is muted now.
    pub fn press(&self, epoch: u64) -> Option<bool> {
        let mut state = self.lock();
        if state.epoch != epoch {
            return None;
        }
        state.muted = !state.stays_muted();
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

    /// intercom#80: the cutter switches an open mic off; the cameraman's next single press
    /// unmutes it as usual (the epoch did not move), and a second remote mute changes nothing.
    #[test]
    fn the_cutter_mutes_an_open_mic_and_the_next_press_unmutes_it_80() {
        let mute = Mute::default();
        let epoch = mute.epoch();
        assert_eq!(mute.press(epoch), Some(false), "the cameraman unmutes");
        assert!(mute.remote(), "the cutter's mute takes");
        assert!(mute.is_muted());
        assert_eq!(mute.cause(), Cause::Cutter);
        assert_eq!(mute.cause().code(), "cutter");
        assert_eq!(mute.status(), (true, "muted remotely by the cutter".into()));
        assert_eq!(
            mute.epoch(),
            epoch,
            "no fault: the button reader stays open"
        );
        assert!(!mute.remote(), "muted already: nothing to do");
        assert_eq!(mute.cause(), Cause::Cutter);
        assert_eq!(mute.press(epoch), Some(false), "one press unmutes");
        assert!(!mute.is_muted());
        assert_eq!(mute.cause(), Cause::User);
        assert_eq!(mute.status(), (false, "unmuted by the button".into()));
    }

    #[test]
    fn a_stuck_readers_mute_ends_with_it_and_any_other_mute_takes_over_119() {
        let mute = Mute::default();
        let epoch = mute.epoch();
        assert!(!mute.stuck(1), "muted already");
        assert!(!mute.runs_again(2));
        assert_eq!(mute.cause(), Cause::Start);

        mute.press(epoch);
        assert!(mute.stuck(1));
        assert!(mute.is_muted());
        assert_eq!(mute.epoch(), epoch, "no press is lost");
        assert!(!mute.runs_again(0), "that pass began before the stall");
        assert!(!mute.stuck(5), "off already");
        assert!(!mute.runs_again(4), "it stood still again within that pass");
        assert!(mute.runs_again(6));
        assert!(!mute.is_muted());
        assert_eq!(mute.cause(), Cause::User);

        // he pressed meanwhile: from the open mic he knew
        mute.stuck(1);
        assert_eq!(mute.press(epoch), Some(true));
        assert!(!mute.runs_again(2));
        assert!(mute.is_muted());

        mute.press(epoch);
        mute.stuck(1);
        assert!(mute.remote(), "the cutter's mute stays");
        assert!(!mute.runs_again(2));
        assert_eq!((mute.is_muted(), mute.cause()), (true, Cause::Cutter));
        assert_eq!(mute.press(epoch), None, "a press that waited is void");

        mute.press(mute.epoch());
        mute.stuck(1);
        mute.fault("card_error", "the card is gone");
        assert!(!mute.runs_again(2));
        assert_eq!(mute.status(), (true, "the card is gone".into()));
        assert_eq!(mute.cause(), Cause::Fault("card_error"));
    }

    #[test]
    fn a_remote_mute_never_changes_a_mic_that_is_muted_already_80() {
        let mute = Mute::default();
        assert!(!mute.remote());
        assert_eq!(mute.cause(), Cause::Start);
        assert_eq!(mute.status(), (true, "muted since the start".into()));
        mute.press(mute.epoch());
        mute.press(mute.epoch());
        assert!(!mute.remote());
        assert_eq!(mute.cause(), Cause::User, "his own mute stays his");
    }
}
