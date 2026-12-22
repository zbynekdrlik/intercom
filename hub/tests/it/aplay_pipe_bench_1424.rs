//! issue 1424 part 3: an aplay leg's pipe against a modelled `aplay` on a hw PCM, two clocks
//! (built for the HDMI leg; since intercom#85 removed it, the card leg of issue 1438 at its
//! default period).
//!
//! aplay reads its stdin one 256-frame period at a time and writes it into a 1024-frame ALSA buffer
//! that the card's clock drains; it starts playing once the buffer is full, and blocks on the
//! PCM while it holds a period that does not fit. The hub writes one 256-frame block per tick on its
//! own clock; the sink thread reads the pipe every millisecond between blocks, also while the hub's
//! block loop stalls (it is its own thread). A stalled block loop runs every due tick at once when it
//! wakes (up to four late ticks + the current one, `block_clock`).
//!
//! The spawn must not starve the pipe (the prime carries aplay's buffer + the period it holds), a
//! late aplay start is the start hold (never a trim), a block-loop stall that aplay's own buffer
//! rides out must never get silence written into it, and the pipe must sit at the 640-frame setpoint.
//! Since issue 1461 the card clock is crossed by the resampler: the ratio follows the drift and the
//! depth keeps the phase its spawn gave it inside the dead band (480: a quarter of the pipe +
//! aplay's buffer), no correction is counted.
//! Std-only (Tier-0 replica).

use intercom_hub::alsa_card::{ALSA_CARD_DEFAULT_PERIOD_FRAMES, ALSA_CARD_PERIODS};
use intercom_hub::alsa_leg::aplay_pipe_control_for;
use intercom_hub::asrc::ASRC_LOOKAHEAD;
use intercom_hub::pipe_fill::PipeFillPlan;

const APLAY_PERIOD: usize = ALSA_CARD_DEFAULT_PERIOD_FRAMES;
const APLAY_BUFFER: usize = ALSA_CARD_PERIODS * ALSA_CARD_DEFAULT_PERIOD_FRAMES;
const RATE: f64 = 48_000.0;
const BLOCK: usize = 256;
const NS: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;
const STEP_NS: u64 = 100_000; // the model's 0.1 ms resolution

#[derive(Default)]
struct Run {
    topups_after_prime: u32,
    trims: u32,
    start_holds: u32,
    xruns: u32,
    first: Option<PipeFillPlan>,
    depth_end: usize,
    setpoint: usize,
    /// The resampler's ratio at the end, ppm.
    rate_ppm: f64,
}

struct Case {
    secs: u64,
    ppm: f64,
    /// aplay begins reading this long after the spawn (its process start + PCM open).
    connect_ns: u64,
    /// The block loop stalls this long every `stall_every_ns` (0 = never).
    stall_ns: u64,
    stall_every_ns: u64,
}

fn case(secs: u64, ppm: f64) -> Case {
    Case {
        secs,
        ppm,
        connect_ns: 0,
        stall_ns: 0,
        stall_every_ns: 0,
    }
}

fn run(k: &Case) -> Run {
    let mut c = aplay_pipe_control_for(48_000, APLAY_PERIOD, APLAY_BUFFER);
    let tick_ns = BLOCK as f64 * 1e9 / RATE; // the exact hub period
    let drain_per_ns = RATE * (1.0 + k.ppm * 1e-6) / 1e9;
    let mut pipe: usize = 0;
    let mut alsa: f64 = 0.0;
    let mut in_hand = false;
    let mut started = false;
    let mut next_tick = 0f64;
    let mut next_sample: u64 = MS;
    let mut r = Run::default();
    let mut t: u64 = 0;
    let stalled =
        |t: u64| k.stall_every_ns > 0 && t >= k.stall_every_ns && t % k.stall_every_ns < k.stall_ns;
    while t < k.secs * NS {
        // the card clock drains the ALSA buffer once aplay started the PCM
        if started {
            alsa -= drain_per_ns * STEP_NS as f64;
            if alsa < 0.0 {
                r.xruns += 1;
                alsa = 0.0;
                started = false; // ALSA stops on an xrun; aplay re-prepares and restarts when full
            }
        }
        // aplay: read a period when it has none, put it into the PCM when it fits
        let mut progress = t >= k.connect_ns;
        while progress {
            progress = false;
            if !in_hand && pipe >= APLAY_PERIOD {
                pipe -= APLAY_PERIOD;
                in_hand = true;
                progress = true;
            }
            if in_hand && alsa + APLAY_PERIOD as f64 <= APLAY_BUFFER as f64 {
                alsa += APLAY_PERIOD as f64;
                in_hand = false;
                progress = true;
                if alsa >= APLAY_BUFFER as f64 {
                    started = true;
                }
            }
        }
        // the hub's writes (every due tick at once after a stall), the sink's 1 ms readings
        let mut wrote = false;
        while !stalled(t) && t as f64 >= next_tick {
            let rep = c.plan_block(t, pipe, BLOCK);
            pipe += rep.written_frames();
            match rep.plan {
                PipeFillPlan::TopUp { .. } if rep.first => r.first = Some(rep.plan),
                PipeFillPlan::TopUp { .. } => r.topups_after_prime += 1,
                PipeFillPlan::Drop => r.trims += 1,
                PipeFillPlan::StartHold => r.start_holds += 1,
                PipeFillPlan::Write => {}
            }
            next_tick += tick_ns;
            wrote = true;
        }
        if wrote {
            next_sample = t + MS;
        } else if t >= next_sample {
            c.sample(t, pipe);
            next_sample += MS;
        }
        t += STEP_NS;
    }
    if let Some(d) = c.asrc_stats() {
        r.depth_end = d.depth_frames;
        r.setpoint = d.setpoint_frames;
        r.rate_ppm = d.rate_ppm;
    }
    r
}

#[test]
fn the_spawn_primes_aplays_buffer_and_the_pipe_never_starves() {
    let r = run(&case(60, 0.0));
    assert_eq!(
        r.first,
        Some(PipeFillPlan::TopUp {
            silence_frames: 512 + APLAY_BUFFER + ASRC_LOOKAHEAD
        }),
        "the prime = the pipe target + aplay's ALSA buffer + the period it holds, less the one read it keeps taking in step (+ the resampler's look-ahead)"
    );
    assert_eq!(r.topups_after_prime, 0, "no refill after the prime");
    assert_eq!(r.trims, 0);
    assert_eq!(r.xruns, 0);
    assert_eq!(r.setpoint, 640);
    assert!(
        r.depth_end.abs_diff(640) <= 200,
        "the pipe sits inside the dead band of the setpoint: {}",
        r.depth_end
    );
}

#[test]
fn a_late_aplay_start_is_the_start_hold_never_a_trim() {
    for connect_ms in [0u64, 5, 20, 50, 200] {
        let r = run(&Case {
            connect_ns: connect_ms * MS,
            ..case(60, 0.0)
        });
        assert_eq!(
            r.trims, 0,
            "{connect_ms} ms: a block before aplay's first read is not a trim"
        );
        assert_eq!(r.topups_after_prime, 0, "{connect_ms} ms: no refill");
        assert_eq!(r.xruns, 0, "{connect_ms} ms: no xrun");
        if connect_ms >= 20 {
            assert!(
                r.start_holds > 0,
                "{connect_ms} ms: the start hold drops the blocks"
            );
        }
        assert!(
            r.depth_end.abs_diff(640) <= 200,
            "{connect_ms} ms: inside the dead band of the setpoint, depth {}",
            r.depth_end
        );
    }
}

#[test]
fn a_block_loop_stall_aplays_buffer_rides_out_gets_no_silence() {
    for stall_ms in [15u64, 21, 24, 26] {
        for ppm in [0.0, 50.0, -50.0] {
            let r = run(&Case {
                stall_ns: stall_ms * MS,
                stall_every_ns: 7 * NS,
                ..case(70, ppm)
            });
            assert_eq!(
                r.topups_after_prime, 0,
                "{stall_ms} ms stall, {ppm} ppm: no silence written into a pipe aplay's buffer covers"
            );
            assert_eq!(r.xruns, 0, "{stall_ms} ms stall, {ppm} ppm: no xrun");
            assert_eq!(r.trims, 0, "{stall_ms} ms stall, {ppm} ppm: no trim");
            assert!(
                r.depth_end.abs_diff(640) <= 200,
                "{stall_ms} ms stall, {ppm} ppm: the pipe is back inside the dead band, depth {}",
                r.depth_end
            );
        }
    }
}

#[test]
fn a_drifting_card_clock_is_followed_by_the_resampler_without_refills_or_xruns() {
    for ppm in [-200.0, -50.0, 50.0, 200.0] {
        let r = run(&case(120, ppm));
        assert_eq!(r.topups_after_prime, 0, "{ppm} ppm: no refill");
        assert_eq!(r.trims, 0, "{ppm} ppm: no trim");
        assert_eq!(r.xruns, 0, "{ppm} ppm: no xrun");
        // Issue 1461 re-pin (was: the servo corrects the drift): the ratio IS the card clock, hub
        // frames per written frame. Measured over 40..240 s: within 4.6 ppm (the 1 ms readings
        // place aplay's period reads with a bias that turns with the read/write phase), the depth
        // within 183 frames of 640 (the walk before the first fit; the dead band is 480).
        let want = (1.0 / (1.0 + ppm * 1e-6) - 1.0) * 1e6;
        assert!(
            (r.rate_ppm - want).abs() < 6.0,
            "{ppm} ppm: the ratio {:+.1} follows the card clock ({want:+.1})",
            r.rate_ppm
        );
        assert!(
            r.depth_end.abs_diff(640) <= 200,
            "{ppm} ppm: depth {} held near 640",
            r.depth_end
        );
    }
}
