//! The sidetone's latency (intercom#55, owner 6.12.2026: the cameraman hearing himself must be
//! fast): from the moment a mic sample is captured to the moment the headset card plays it, in
//! frame counts on simulated time, so every run gives the same numbers:
//! `cargo test -p intercom-cambox --test sidetone_bench -- --nocapture`.
//!
//! **The model.** The capture ends a period (128 frames; the old loop 256), its last 1 ms USB
//! packet reaches the program (snd-usb-audio makes capture URBs at most 1 ms,
//! `sound/usb/endpoint.c` `data_ep_set_params`), the audio thread wakes some time later and writes
//! it. The card plays what was written in order, at its own rate, from the moment the written
//! frames reach the start threshold (one period). `snd_pcm_delay` is what was written minus what
//! was played, the played part counted in whole 1 ms USB frames as `snd_usb_pcm_delay` does. When everything written was
//! played, the stream stops (an underrun): the next write fails, its frames are lost, the stream is
//! prepared again.
//!
//! **Before** is the loop without [`PlaybackLead`]: nothing holds the lead, so it keeps what the
//! start left. cam7 (6.12.2026, the in-program intercom with the same 256-frame periods and the same
//! card) read `snd_pcm_delay` at 256..768 frames, median 576, over 300 reads; the start values here
//! are that median and both ends; the old loop's numbers are those of this model, nothing of the old
//! code runs. **After** is the real [`PlaybackLead`] and the real [`OutputClock`] of the output
//! resampler (its frame counts; the samples themselves are graded in `lead.rs`).
//!
//! **What this cannot show:** the converters (ADC and DAC, about 1 ms together on such a card),
//! the real thread wake-up times on a camera (the model's are made up and named), and how it
//! sounds. These are no measurements on a camera; after the install the status's
//! `card.playback_queue_frames` (read once a second, after a write) shows the real lead.

use std::collections::VecDeque;

use intercom_audio::asrc::{ASRC_HISTORY, ASRC_LOOKAHEAD};
use intercom_cambox::card::PERIOD_FRAMES;
use intercom_cambox::lead::{LeadPlan, OutputClock, PlaybackLead, LEAD_MARGIN_FRAMES};
use intercom_cambox::return_queue::BLOCK_FRAMES;

/// The old loop's period and write: one network block.
const P: f64 = BLOCK_FRAMES as f64;
/// The service's card period and write ([`PERIOD_FRAMES`]); also its start threshold.
const W: f64 = PERIOD_FRAMES as f64;
/// The capture's last USB packet: 1 ms.
const TRANSPORT: f64 = 48.0;
/// Frames per USB frame, the step of the delay estimate.
const USB_FRAME: f64 = 48.0;

fn ms(frames: f64) -> f64 {
    frames / 48.0
}

/// How the thread wakes after the capture's packet arrived, in frames.
#[derive(Clone, Copy)]
enum Wake {
    /// 0 .. this, spread over the writes.
    Spread(f64),
    /// [`Wake::Spread`], plus this much later every 2000 writes (5.3 s of 128-frame writes).
    WithStall(f64, f64),
    /// [`Wake::Spread`], plus on every 40th write or so a late wake of 0 .. `late` more: a
    /// SCHED_OTHER thread at nice 10 on a busy camera (cam7 1.9.45, 7.12.2026: 0..50 underruns
    /// per 10 s at a 128-frame lead, so wakes later than 2.7 ms again and again).
    Busy(f64, f64),
}

impl Wake {
    fn late(self, k: u64) -> f64 {
        let spread = |max: f64| (k * 7919 % 101) as f64 / 100.0 * max;
        match self {
            Wake::Spread(max) => spread(max),
            Wake::WithStall(max, stall) => spread(max) + if k % 2000 == 1000 { stall } else { 0.0 },
            Wake::Busy(max, late) => {
                let busy = k.wrapping_mul(2_654_435_761) % 40 == 7;
                spread(max)
                    + if busy {
                        (k * 104_729 % 97) as f64 / 96.0 * late
                    } else {
                        0.0
                    }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Scenario {
    name: &'static str,
    /// The capture's clock against the playback's (adaptive, the USB host's), in ppm.
    capture_ppm: f64,
    wake: Wake,
    seconds: f64,
}

/// What the old loop starts with: the lead the start left, as `snd_pcm_delay` after a write.
#[derive(Clone, Copy)]
enum Loop {
    Before { start_lead: f64 },
    After,
}

#[derive(Default, Debug)]
struct Outcome {
    min: f64,
    mean: f64,
    max: f64,
    end: f64,
    underruns: u64,
    primes: u64,
    /// The lead's ratio at the end.
    rate_ppm: f64,
    /// The ratio's mean over the writes after the first 30 s. It wobbles a few ppm from second
    /// to second on the quantized delay readings (P 6 ppm per frame of the 1 s mean), so the
    /// value at one instant says little.
    rate_mean_ppm: f64,
    /// The ratio's largest excursion over the same writes: the wobble stays bounded.
    rate_max_abs_ppm: f64,
    /// The extremes from the start on (the others leave out the first 30 s).
    start_min: f64,
    start_max: f64,
}

/// The playback stream: frames `base..` play from `since`, one per frame of time.
struct Stream {
    written: f64,
    base: f64,
    since: Option<f64>,
    xrun: bool,
}

impl Stream {
    fn played(&self, t: f64) -> f64 {
        self.since.map_or(self.base, |s| self.base + (t - s))
    }

    /// An underrun before `t` stops the stream.
    fn advance(&mut self, t: f64) {
        if self.since.is_some() && self.played(t) >= self.written {
            self.since = None;
            self.base = self.written;
            self.xrun = true;
        }
    }

    fn delay(&self, t: f64) -> Option<i64> {
        if self.xrun {
            return None; // snd_pcm_delay fails with EPIPE
        }
        let Some(since) = self.since else {
            return Some((self.written - self.base) as i64);
        };
        let played = self.base + ((t - since) / USB_FRAME).floor() * USB_FRAME;
        Some((self.written - played) as i64)
    }
}

fn simulate(s: Scenario, how: Loop) -> Outcome {
    simulate_at(s, how, LEAD_MARGIN_FRAMES)
}

/// The held lead after a write plus the transport, the look-ahead, the delay reading's USB frame
/// and the 0..0.5 ms wake-up: the most the sidetone may be, in ms, at a `margin`.
fn held_bound_ms(margin: i64) -> f64 {
    ms(margin as f64 + W + TRANSPORT + ASRC_LOOKAHEAD as f64 + USB_FRAME + 24.0)
}

/// [`simulate`] with the lead held at `margin` (the config's `playback_lead_frames`).
fn simulate_at(s: Scenario, how: Loop, margin: i64) -> Outcome {
    // What one read and one write move: a card period, the old loop a whole block.
    let write = match how {
        Loop::After => W,
        Loop::Before { .. } => P,
    };
    let capture_step = write / (1.0 + s.capture_ppm * 1e-6);
    let mut lead = PlaybackLead::new(margin);
    let mut clock = OutputClock::default();
    // The input frames the resampler dropped (its queue starts with the history's silence).
    let mut dropped = 0.0;
    let mut stream = Stream {
        written: 0.0,
        base: 0.0,
        since: None,
        xrun: false,
    };
    let mut out = Outcome {
        min: f64::MAX,
        start_min: f64::MAX,
        ..Outcome::default()
    };
    let mut measured = 0u64;
    let mut rate_writes = 0u64;
    // The first sample of each period still to be written: its input frame and its capture time.
    let mut pending: VecDeque<(f64, f64)> = VecDeque::new();
    let blocks = (s.seconds * 48_000.0 / write) as u64;
    for k in 0..blocks {
        let captured_end = capture_step * (k + 1) as f64;
        let now = captured_end + TRANSPORT + s.wake.late(k);
        stream.advance(now);
        let (plan, ratio) = match how {
            Loop::After => {
                let plan = lead.plan(stream.delay(now));
                if now >= 30.0 * 48_000.0 {
                    out.rate_mean_ppm += lead.rate_ppm();
                    out.rate_max_abs_ppm = out.rate_max_abs_ppm.max(lead.rate_ppm().abs());
                    rate_writes += 1;
                }
                (plan, lead.ratio())
            }
            // The start left this lead: silence in front of the first block.
            Loop::Before { start_lead } if k == 0 => {
                (LeadPlan::Prime((start_lead - P) as usize), 1.0)
            }
            Loop::Before { .. } => (LeadPlan::Keep, 1.0),
        };
        let input = ASRC_HISTORY as f64 + write * k as f64;
        pending.push_back((input, captured_end - capture_step));
        let silence = match plan {
            LeadPlan::Prime(n) if !stream.xrun => n as f64,
            _ => 0.0,
        };
        // Which input frame each written frame carries.
        let (first, step, frames) = match how {
            Loop::After => {
                clock.push(PERIOD_FRAMES);
                let take = clock.take(ratio);
                let first = dropped + take.read.pos;
                dropped += take.drop as f64;
                (first, take.read.ratio, take.frames as f64)
            }
            Loop::Before { .. } => (input, 1.0, P),
        };
        let index = stream.written + silence;
        let lost = stream.xrun;
        if lost {
            // The write fails, its frames are lost, the stream is prepared again.
            out.underruns += 1;
            stream.xrun = false;
        } else {
            out.primes += u64::from(silence > 0.0 && k > 0);
            stream.written += silence + frames;
            if stream.since.is_none() && stream.written - stream.base >= write {
                stream.since = Some(now);
            }
        }
        while let Some(&(frame, captured)) = pending.front() {
            let j = ((frame - first) / step - 1e-9).ceil().max(0.0);
            if j >= frames {
                break;
            }
            pending.pop_front();
            let Some(since) = stream.since.filter(|_| !lost) else {
                continue;
            };
            let latency = since + (index + j - stream.base) - captured;
            out.start_min = out.start_min.min(latency);
            out.start_max = out.start_max.max(latency);
            if now < 30.0 * 48_000.0 {
                continue;
            }
            out.min = out.min.min(latency);
            out.max = out.max.max(latency);
            out.end = latency;
            out.mean += latency;
            measured += 1;
        }
    }
    out.rate_ppm = lead.rate_ppm();
    out.mean /= measured as f64;
    out.rate_mean_ppm /= rate_writes.max(1) as f64;
    out
}

fn report(scenario: &str, how: &str, o: &Outcome) {
    println!(
        "SIDETONE {scenario} | {how}: mean {:.1} ms, min {:.1}, max {:.1}, at the end {:.1}; \
         underruns {}, primes after the start {}, the ratio at the end {:+.1} ppm (mean {:+.2}); \
         from the start {:.1}..{:.1} ms",
        ms(o.mean),
        ms(o.min),
        ms(o.max),
        ms(o.end),
        o.underruns,
        o.primes,
        o.rate_ppm,
        o.rate_mean_ppm,
        ms(o.start_min),
        ms(o.start_max)
    );
}

const STEADY: Scenario = Scenario {
    name: "equal clocks, the thread wakes 0..0.5 ms late",
    capture_ppm: 0.0,
    wake: Wake::Spread(24.0),
    seconds: 120.0,
};

/// The owner's target for the sidetone (intercom#55, 6.12.2026), before the converters.
const SIDETONE_TARGET_MS: f64 = 10.0;

#[test]
fn the_lead_holds_the_sidetone_under_10_ms_before_the_converters_and_never_drifts() {
    // cam7's median, and the two ends of its 300 reads.
    let mut before = Vec::new();
    for start_lead in [576.0, 256.0 + P, 768.0] {
        let o = simulate(STEADY, Loop::Before { start_lead });
        report(STEADY.name, &format!("before, started at {start_lead}"), &o);
        before.push(o);
    }
    let after = simulate(STEADY, Loop::After);
    report(STEADY.name, "after", &after);
    // The lead after the write, the transport, the resampler's look-ahead and the wake-up.
    let held = LEAD_MARGIN_FRAMES as f64 + W + TRANSPORT + ASRC_LOOKAHEAD as f64;
    assert!(after.min >= held - USB_FRAME && after.max <= held + USB_FRAME + 24.0);
    assert!(
        ms(after.max) < held_bound_ms(LEAD_MARGIN_FRAMES),
        "{after:?}"
    );
    assert_eq!(after.underruns, 0);
    // The target at the default lead, every sample (cam7 1.9.46 read ~12-12.5 ms with a whole
    // 256-frame block written on top of the lead).
    assert!(ms(after.max) < SIDETONE_TARGET_MS, "{after:?}");
    assert!(
        after.rate_mean_ppm.abs() < 1.0,
        "equal clocks: the ratio stays near 1: {after:?}"
    );
    // Its wobble on the quantized readings (+-5.7 ppm seen) stays small: an oscillating
    // controller could average near 0 too.
    assert!(after.rate_max_abs_ppm < 10.0, "{after:?}");
    // Before (the model of the old loop, printed above): whatever the start left, for good. It
    // only shows the comparison; nothing of the old code runs. The 256-frame lead (intercom#55,
    // 7.12.2026; 128 underran on cam7) with 128-frame writes sits under every start the old
    // loop had (11.7..17 ms), and it does not drift (the test below).
    for old in &before {
        assert!(old.min > after.max, "{old:?} vs {after:?}");
    }
}

#[test]
fn drifting_clocks_move_the_old_lead_and_not_the_new_one() {
    for (capture_ppm, name) in [
        (30.0, "capture 30 ppm fast"),
        (-30.0, "capture 30 ppm slow"),
        // cam1's headset ADC against the hub, as the far end of what a card does.
        (540.0, "capture 540 ppm fast"),
        (-540.0, "capture 540 ppm slow"),
    ] {
        let s = Scenario {
            name,
            capture_ppm,
            seconds: 600.0,
            ..STEADY
        };
        let before = simulate(s, Loop::Before { start_lead: 576.0 });
        let after = simulate(s, Loop::After);
        report(name, "before", &before);
        report(name, "after", &after);
        assert_eq!(after.underruns, 0, "{name}");
        assert!(
            ms(after.end) < held_bound_ms(LEAD_MARGIN_FRAMES),
            "{name}: {after:?}"
        );
        assert!(ms(after.end) < SIDETONE_TARGET_MS, "{name}: {after:?}");
        // At 540 ppm the integral takes the offset up over the first minute after a start; the
        // lead meanwhile rides deeper (a fast capture) or shallower (a slow one, which then covers
        // a shorter late wake-up), by up to 1.7 ms from the start on.
        let settling = if capture_ppm.abs() > 100.0 { 1.8 } else { 0.7 };
        assert!(
            ms(after.start_max) < ms(after.end) + settling,
            "{name}: {after:?}"
        );
        assert!(
            ms(after.start_min) > ms(after.end) - settling,
            "{name}: {after:?}"
        );
        assert!(
            (after.rate_ppm - capture_ppm).abs() < capture_ppm.abs() / 2.0,
            "{after:?}"
        );
        if capture_ppm > 0.0 {
            // 30 ppm for 10 min is 864 frames more lead, 18 ms.
            assert!(ms(before.end) > ms(before.min) + 10.0);
        } else {
            // The lead runs out: the old loop drops out again and again.
            assert!(before.underruns > 0);
        }
    }
}

/// What the margin covers: the longest late wake-up (once every 2000 writes, on top of the 0..0.5 ms)
/// that never drops a block. A longer one drops one block and the lead primes the stream back.
#[test]
fn the_margin_covers_a_late_wake_up() {
    let late = |stall_ms: f64| Scenario {
        name: "a late wake every 2000 writes",
        wake: Wake::WithStall(24.0, stall_ms * 48.0),
        ..STEADY
    };
    let steps = (1..=100).map(|i| f64::from(i) * 0.1);
    let covered = steps
        .take_while(|&ms| simulate(late(ms), Loop::After).underruns == 0)
        .last()
        .unwrap_or(0.0);
    println!("SIDETONE the longest late wake-up without a dropout: {covered:.1} ms");
    // The margin less the delay reading's USB frame and the 0..0.5 ms wake-up: 256 covers 5.0 ms in
    // this model.
    assert!(covered >= 4.0, "{covered}");
    let uncovered = simulate(late(covered + 0.5), Loop::After);
    report(
        &format!("{:.1} ms late every 2000 writes", covered + 0.5),
        "after",
        &uncovered,
    );
    assert!(uncovered.underruns > 0 && uncovered.primes == uncovered.underruns);
    assert!(
        ms(uncovered.end) < held_bound_ms(LEAD_MARGIN_FRAMES),
        "back at the held lead"
    );
}

/// The live finding (intercom#55, cam7 1.9.45, 7.12.2026): a writer that wakes up to ~4 ms late
/// (the `audio` thread without real-time priority) underruns a 128-frame lead again and again
/// (0..50 per 10 s live, each an audible gap). The default lead must cover it: 0 underruns.
#[test]
fn a_late_waking_writer_never_underruns_at_the_default_lead() {
    let busy = Scenario {
        name: "a busy camera: 0..4 ms late on every 40th write",
        wake: Wake::Busy(24.0, 192.0),
        ..STEADY
    };
    let o = simulate(busy, Loop::After);
    report(busy.name, "after, the default lead", &o);
    assert_eq!(o.underruns, 0, "{o:?}");
    assert!(ms(o.max) < held_bound_ms(LEAD_MARGIN_FRAMES), "{o:?}");
    assert!(ms(o.max) < SIDETONE_TARGET_MS, "{o:?}");
    // The control: the same wake-ups at 1.9.45's 128 frames drop blocks, as cam7 did live (0..50
    // per 10 s; 120 s here).
    let old = simulate_at(busy, Loop::After, 128);
    report(busy.name, "after, 1.9.45's 128 frames", &old);
    assert!(old.underruns >= 24, "{old:?}");
}
