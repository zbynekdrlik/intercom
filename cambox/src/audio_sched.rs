//! The `audio` thread's real-time class (intercom#55, cam7 7.12.2026).
//!
//! The playback lead ([`crate::lead`]) is what the card plays while the thread is away: a write
//! that comes later than the lead lets the card run dry, an audible gap in the headset. On 1.9.45
//! the thread ran SCHED_OTHER at nice 10 and woke later than its 2.7 ms lead many times a minute
//! (0..50 underruns per 10 s on cam7). A held lead needs a real-time writer, so the thread asks for
//! SCHED_FIFO [`AUDIO_RT_PRIORITY`] for itself only, with `SCHED_RESET_ON_FORK`, so a thread it
//! starts is SCHED_OTHER unless that thread asks for itself. The unit grants it with `LimitRTPRIO=10`.
//! Refused, the thread logs ONE warning naming that grant and runs on as SCHED_OTHER; the service
//! never fails over it. The status shows the class the thread really has (`audio_thread_sched`).
//!
//! Priority 10 is the hub's `hub-mix` value, and under every real-time thread of the camera
//! program (camera-box: capture and emit at 90, the painter at 40), so the picture always goes
//! first. The thread sleeps in the card's reads between blocks, so it never holds a core.
//!
//! **The `HubLink` mutex.** The thread takes it once per block (the mic send and the return
//! queue's pop). It is a [`intercom_audio::pi_mutex::PiMutex`] (intercom#137): while this thread
//! waits, the kernel runs the holder at this thread's priority, above the video encoder. Before, a
//! SCHED_OTHER holder preempted inside its (µs-short, no I/O, no logging: the locks rule) section
//! kept this thread waiting until it ran again: 11.5 ms on cam5, 27.12.2026, with `monitor` as the
//! holder and about 6.5 ms of sound in the card. `vban-rx` takes it for every return packet
//! (~187/s): at SNV 10.12.2026 cam2 had 30 and cam5 9 underruns against cam3's 0, and cam5's
//! `vban-rx` waited 3x longer for a CPU than cam3's. So `vban-rx` asks for the same SCHED_FIFO 10
//! ([`enter_realtime_rx`]): no SCHED_OTHER task can preempt it inside the lock any more (a
//! higher real-time thread, a threaded IRQ, still can). A packet flood now also runs at FIFO 10:
//! the loop never blocks while the socket has data, so the SCHED_OTHER threads on CPUs 0-1 get only
//! what the kernel's RT throttling leaves, and `audio` waits for its CPU until `vban-rx` blocks.
//! The hub sends ~187 packets a second. `monitor` and `dns` take the lock about once a second and stay
//! SCHED_OTHER: what they do inside it still counts, their waits for a CPU no longer do. The hub's
//! `hub-mix` still has std mutexes on its jitter buffers. The live check is `playback_underruns` flat.

use std::io;

pub use intercom_audio::realtime::SchedClass;
use intercom_audio::realtime::{current_sched_class, set_realtime_fifo_reset_on_fork};

/// The `audio` thread's SCHED_FIFO priority. The unit's `LimitRTPRIO` must allow it.
pub const AUDIO_RT_PRIORITY: i32 = 10;

/// Ask for [`AUDIO_RT_PRIORITY`] through `set` and decide what the thread runs as: SCHED_FIFO when
/// granted, else SCHED_OTHER plus the ONE warning to log, naming the missing unit grant.
pub fn apply_realtime(set: impl FnOnce(i32) -> io::Result<()>) -> (SchedClass, Option<String>) {
    intercom_audio::realtime::apply_realtime(AUDIO_RT_PRIORITY, set, |e| {
        format!(
            "audio: SCHED_FIFO {AUDIO_RT_PRIORITY} refused ({e}) -- the audio thread runs \
             SCHED_OTHER, so a late wake-up can let the headset playback run dry (an underrun, a \
             gap in the headset); the unit needs LimitRTPRIO={AUDIO_RT_PRIORITY} (or the service's \
             cgroup has no real-time runtime)"
        )
    })
}

/// [`apply_realtime`] for the `vban-rx` thread: the same priority, its own refusal text.
pub fn apply_realtime_rx(set: impl FnOnce(i32) -> io::Result<()>) -> (SchedClass, Option<String>) {
    intercom_audio::realtime::apply_realtime(AUDIO_RT_PRIORITY, set, |e| {
        format!(
            "vban-rx: SCHED_FIFO {AUDIO_RT_PRIORITY} refused ({e}) -- the return receiver runs \
             SCHED_OTHER, so a busy CPU can preempt it while it holds the hub link and the audio \
             thread waits (an underrun, a gap in the headset); the unit needs \
             LimitRTPRIO={AUDIO_RT_PRIORITY}"
        )
    })
}

/// Run on each `vban-rx` thread before its first packet: ask, and log the outcome (once per audio
/// run, so a card that keeps failing repeats it every retry).
/// Returns the outcome it logged.
pub fn enter_realtime_rx() -> (SchedClass, Option<String>) {
    let outcome = apply_realtime_rx(set_realtime_fifo_reset_on_fork);
    match &outcome {
        (_, Some(warning)) => tracing::warn!("{warning}"),
        (_, None) => {
            tracing::info!("vban-rx: the return receiver runs SCHED_FIFO {AUDIO_RT_PRIORITY}")
        }
    }
    outcome
}

/// Run on the `audio` thread once, before its first run: ask, log the outcome once, and return
/// the class the thread really has, as the status shows it.
pub fn enter_realtime() -> String {
    match apply_realtime(set_realtime_fifo_reset_on_fork) {
        (_, Some(warning)) => tracing::warn!("{warning}"),
        (_, None) => {
            tracing::info!("audio: the audio thread runs SCHED_FIFO {AUDIO_RT_PRIORITY}")
        }
    }
    current_sched_class().map_or_else(|e| format!("unknown ({e})"), |class| class.label())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_granted_request_is_fifo_10_and_quiet() {
        let mut asked = None;
        let (class, warning) = apply_realtime(|p| {
            asked = Some(p);
            Ok(())
        });
        assert_eq!(asked, Some(10));
        assert_eq!(class, SchedClass::Fifo(10));
        assert_eq!(warning, None);
    }

    #[test]
    fn a_refusal_is_one_warning_naming_the_grant_and_never_fatal() {
        let (class, warning) = apply_realtime(|_| Err(io::Error::from_raw_os_error(libc::EPERM)));
        assert_eq!(class, SchedClass::Other);
        let warning = warning.expect("one warning");
        assert!(warning.contains("LimitRTPRIO=10"), "{warning}");
        assert!(warning.contains("SCHED_OTHER"), "{warning}");
        assert!(
            warning.contains("Operation not permitted"),
            "the errno: {warning}"
        );
    }

    /// SNV 10.12.2026: the `vban-rx` thread asks for the same class as `audio` (it holds the
    /// `HubLink` the audio thread waits for), and its refusal names the thread and the grant.
    #[test]
    fn the_receive_thread_asks_fifo_10_and_a_refusal_names_it_55() {
        let mut asked = None;
        let (class, warning) = apply_realtime_rx(|p| {
            asked = Some(p);
            Ok(())
        });
        assert_eq!(
            (asked, class, warning),
            (Some(10), SchedClass::Fifo(10), None)
        );
        let (class, warning) =
            apply_realtime_rx(|_| Err(io::Error::from_raw_os_error(libc::EPERM)));
        assert_eq!(class, SchedClass::Other);
        let warning = warning.expect("one warning");
        assert!(warning.contains("vban-rx"), "{warning}");
        assert!(warning.contains("LimitRTPRIO=10"), "{warning}");
    }

    /// dev1 and CI have `ulimit -r` 0, so this takes the refused path there and the granted one on
    /// a box with the grant: either way the label is the thread's real class, and a thread the
    /// audio thread starts afterwards is never real-time.
    #[test]
    fn the_status_label_is_the_threads_real_class() {
        let (label, child) = std::thread::spawn(|| {
            let label = enter_realtime();
            let child = std::thread::spawn(|| current_sched_class().unwrap())
                .join()
                .unwrap();
            (label, child)
        })
        .join()
        .unwrap();
        assert!(
            label == "SCHED_FIFO 10" || label == "SCHED_OTHER",
            "{label}"
        );
        assert_eq!(child, SchedClass::Other);
    }
}
