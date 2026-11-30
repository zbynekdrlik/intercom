//! How much latency the service adds, against a model of camera-box's in-program intercom
//! (`src/intercom.rs`, MIT, dev `d15f3275e5`). Simulated time, so every run gives the same numbers:
//! `cargo test -p intercom-cambox --test latency_bench -- --nocapture`.
//!
//! **Return path.** The hub sends a slow ramp, so each played sample tells which hub frame it was.
//! The latency of a frame is the time it is handed to the card minus the time it would be played if
//! its packet started playing the moment it was sent. So it covers the queue alone, for both.
//!
//! **Mic and sidetone.** Nothing is queued. `voice.rs` proves both sample-identical to the
//! in-program code, so they add 0 frames.
//!
//! **What this cannot show:** the card's own buffers (the same settings in both), the real card and
//! network timing, the operating system's scheduling, the hub's part, and how it sounds. The old
//! buffer's depth depends on its history since the start, so any one of its numbers holds only
//! for its scenario. These are no measurements on a camera.

use std::collections::VecDeque;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use intercom_audio::vban_jitter::{vban_cap_blocks, NetworkFill, PopPlan};
use intercom_cambox::config::HubTarget;
use intercom_cambox::hubs::Hubs;
use intercom_cambox::return_queue::{CardClock, BLOCK_FRAMES, TARGET_FRAMES};
use intercom_cambox::wire::{return_packet_of, RETURN_FRAMES, RETURN_SAMPLES};

const HUB: Ipv4Addr = Ipv4Addr::new(127, 62, 0, 1);
const RATE: f64 = 48_000.0;

/// The ramp: one step per [`STEP`] frames, between [`LOW`] and [`LOW`] + [`SPAN`].
const STEP: u64 = 4;
const SPAN: u64 = 20_000;
const LOW: i16 = 1000;

fn ramp(frame: u64) -> i16 {
    LOW + ((frame / STEP) % SPAN) as i16
}

/// How one simulated hub and card run.
#[derive(Clone, Copy)]
struct Scenario {
    name: &'static str,
    hub_ppm: f64,
    card_ppm: f64,
    /// Packet n is this late.
    late_ms: fn(u64) -> f64,
    seconds: f64,
    /// The hub's phase against the card's blocks, in blocks.
    phase: f64,
}

/// A packet up to 1 ms late, and a 12 ms stall every 1000 packets (5.3 s).
fn jitter(n: u64) -> f64 {
    if n % 1000 == 500 {
        12.0
    } else {
        (n * 7919 % 100) as f64 / 100.0
    }
}

fn steady(_: u64) -> f64 {
    0.0
}

trait Player {
    fn receive(&mut self, counter: u32, samples: &[i16; RETURN_SAMPLES], now: Instant);
    fn play(&mut self, now: Instant) -> Vec<i16>;
}

/// The service's own table: the real parsing, queue, clock and sum.
struct New(Hubs);

impl Player for New {
    fn receive(&mut self, counter: u32, samples: &[i16; RETURN_SAMPLES], now: Instant) {
        let packet = return_packet_of("cam7", counter, samples);
        self.0.receive(HUB, &packet, now);
    }

    fn play(&mut self, now: Instant) -> Vec<i16> {
        self.0.mix_block(now).to_vec()
    }
}

/// The in-program `AudioBuffer`: 48 000 samples, the oldest drop out, a short read is padded.
#[derive(Default)]
struct Old(VecDeque<i16>);

impl Player for Old {
    fn receive(&mut self, _: u32, samples: &[i16; RETURN_SAMPLES], _: Instant) {
        while self.0.len() + samples.len() > 48_000 {
            self.0.pop_front();
        }
        self.0.extend(samples);
    }

    fn play(&mut self, _: Instant) -> Vec<i16> {
        let available = (BLOCK_FRAMES * 2).min(self.0.len());
        let mut block: Vec<i16> = self.0.drain(..available).collect();
        block.resize(BLOCK_FRAMES * 2, 0);
        block
    }
}

/// Latencies in ms, after the first 30 s, and how many blocks had silence in them.
struct Outcome {
    min: f64,
    mean: f64,
    max: f64,
    end: f64,
    silent_blocks: u64,
}

fn simulate(player: &mut dyn Player, s: Scenario) -> Outcome {
    let t0 = Instant::now();
    let block = BLOCK_FRAMES as f64 / RATE;
    let hub_step = block / (1.0 + s.hub_ppm * 1e-6);
    let card_step = block / (1.0 + s.card_ppm * 1e-6);
    let sent_at = |n: u64| hub_step * (n as f64 + s.phase);
    let (mut next, mut arrived) = (0u64, f64::MIN);
    let mut out = Outcome {
        min: f64::MAX,
        mean: 0.0,
        max: 0.0,
        end: 0.0,
        silent_blocks: 0,
    };
    let mut measured = 0u64;
    let mut n = 0u64;
    loop {
        let now = card_step * n as f64;
        n += 1;
        if now > s.seconds {
            break;
        }
        loop {
            // One sender's packets stay in order, so a late one holds the next ones back.
            let arrives = (sent_at(next) + (s.late_ms)(next) / 1000.0).max(arrived);
            if arrives > now {
                break;
            }
            arrived = arrives;
            let first = next * RETURN_FRAMES as u64;
            let samples = std::array::from_fn(|i| ramp(first + i as u64 / 2));
            let at = t0 + Duration::from_secs_f64(arrives);
            player.receive(next as u32, &samples, at);
            next += 1;
        }
        let played = player.play(t0 + Duration::from_secs_f64(now));
        if now < 30.0 {
            continue;
        }
        out.silent_blocks += u64::from(played.contains(&0));
        let value = played[0];
        let edge = 100;
        if value < LOW + edge || value > LOW + SPAN as i16 - edge {
            continue; // silence, or near the ramp's jump
        }
        // The resampler rings at that jump, so a block that does not start on the ramp is no
        // measurement.
        let smooth = |pair: &[i16]| (0..=1).contains(&(pair[1] - pair[0]));
        let left: Vec<i16> = played.iter().copied().step_by(2).take(32).collect();
        if !left.windows(2).all(smooth) {
            continue;
        }
        // The newest frame of that value that the hub can have sent. The ramp repeats after 1.7 s,
        // which is longer than either buffer can hold.
        let newest = next * RETURN_FRAMES as u64;
        let (value, period) = (u64::from((value - LOW) as u16) * STEP, SPAN * STEP);
        let frame = value + (newest - value) / period * period;
        let ideal = sent_at(0) + frame as f64 / RATE / (1.0 + s.hub_ppm * 1e-6);
        let latency = (now - ideal) * 1000.0;
        out.min = out.min.min(latency);
        out.max = out.max.max(latency);
        out.end = latency;
        out.mean += latency;
        measured += 1;
    }
    out.mean /= measured as f64;
    out
}

fn new_player() -> New {
    New(Hubs::new("cam7", &[HubTarget::Literal(HUB)]))
}

fn report(name: &str, player: &str, o: &Outcome) {
    println!(
        "LATENCY {name} | {player}: mean {:.1} ms, min {:.1}, max {:.1}, at the end {:.1}; \
         blocks with silence {}",
        o.mean, o.min, o.max, o.end, o.silent_blocks
    );
}

#[test]
fn the_return_path_holds_its_fixed_depth_and_the_old_one_depends_on_its_history() {
    let base = Scenario {
        name: "equal clocks, no jitter",
        hub_ppm: 0.0,
        card_ppm: 0.0,
        late_ms: steady,
        seconds: 90.0,
        phase: 0.5,
    };
    let jittery = Scenario {
        name: "equal clocks, up to 1 ms jitter and a 12 ms stall every 5.3 s",
        late_ms: jitter,
        ..base
    };
    let fast_card = Scenario {
        name: "card +100 ppm, no jitter",
        card_ppm: 100.0,
        seconds: 150.0,
        ..base
    };
    let slow_card = Scenario {
        name: "card -100 ppm (it falls behind the hub), no jitter",
        card_ppm: -100.0,
        seconds: 150.0,
        ..base
    };
    let mut outcomes = Vec::new();
    for scenario in [base, jittery, fast_card, slow_card] {
        let new = simulate(&mut new_player(), scenario);
        let old = simulate(&mut Old::default(), scenario);
        report(scenario.name, "new", &new);
        report(scenario.name, "old model", &old);
        println!(
            "ADDED {}: mean {:+.1} ms",
            scenario.name,
            new.mean - old.mean
        );
        // The new path: its 16 ms, give or take one packet of phase and the dead band.
        assert!(new.min > 5.0 && new.max < 30.0, "{}", scenario.name);
        outcomes.push((new, old));
    }
    // 768 frames less the half packet of phase = 640 frames, against 128 in the old buffer.
    let (new, old) = &outcomes[0];
    assert!((new.mean - 640.0 / 48.0).abs() < 0.1, "{}", new.mean);
    assert!((old.mean - 128.0 / 48.0).abs() < 0.1, "{}", old.mean);
    assert_eq!((new.silent_blocks, old.silent_blocks), (0, 0));
    // The old buffer got two blocks deeper from a stall before the measurement and stays there, so
    // the next stalls fit into it. The new one keeps its depth and drops out at each of them.
    let (new, old) = &outcomes[1];
    assert!(old.min > 13.0 && old.silent_blocks == 0);
    assert!(new.silent_blocks > 0);
    // A fast card empties the old buffer, and a slow one fills it further and further.
    assert!(outcomes[2].1.silent_blocks > 0 && outcomes[2].0.silent_blocks == 0);
    assert!(outcomes[3].1.end > outcomes[3].1.min + 5.0);
    assert_eq!(outcomes[3].0.silent_blocks, 0);
}

/// The queue's controller on frame counts alone, for many runs. Packet `stall.0` is `stall.1` ms
/// late, the others up to `jitter_ms`. Returns the underruns.
fn underruns(
    blocks: usize,
    hub_ppm: f64,
    phase: f64,
    jitter_ms: f64,
    stall: (u64, f64),
    seconds: f64,
) -> u32 {
    let t0 = Instant::now();
    let cap = vban_cap_blocks(blocks) * BLOCK_FRAMES;
    let mut fill = NetworkFill::with_rate(blocks * BLOCK_FRAMES, cap, 48_000);
    let mut clock = CardClock::default();
    let block = BLOCK_FRAMES as f64 / RATE;
    let hub_step = block / (1.0 + hub_ppm * 1e-6);
    let (mut queued, mut next, mut arrived, mut count) = (0, 0u64, f64::MIN, 0);
    for n in 0..(seconds / block) as u64 {
        let now = block * n as f64;
        loop {
            let late = if next == stall.0 {
                stall.1
            } else {
                (next * 7919 % 100) as f64 / 100.0 * jitter_ms
            };
            let arrives = (hub_step * (next as f64 + phase) + late / 1000.0).max(arrived);
            if arrives > now {
                break;
            }
            (arrived, next) = (arrives, next + 1);
            let at = t0 + Duration::from_secs_f64(arrives);
            fill.note_arrival(RETURN_FRAMES, clock.seconds(at));
            queued += RETURN_FRAMES;
            queued = fill.overrun_keep(queued).unwrap_or(queued);
        }
        clock.block(t0 + Duration::from_secs_f64(now));
        match fill.plan_pop(queued, BLOCK_FRAMES) {
            PopPlan::Silent { ran_dry } => count += u32::from(ran_dry),
            PopPlan::Audio { skip, consume, .. } => queued -= skip + consume,
        }
    }
    count
}

fn phases() -> impl Iterator<Item = f64> {
    (0..10).map(|i| f64::from(i) / 10.0 + 0.03)
}

/// Why the fixed depth is three blocks: with two, ordinary 1 ms jitter already causes dropouts at
/// several phases between the hub and the card. With three it never does.
#[test]
fn two_blocks_drop_out_at_some_phases_and_three_at_none() {
    const NO_STALL: (u64, f64) = (u64::MAX, 0.0);
    let total = |blocks| -> u32 {
        [-540.0, -200.0, -50.0, 0.0, 50.0, 200.0, 540.0]
            .iter()
            .flat_map(|&ppm| phases().map(move |p| underruns(blocks, ppm, p, 1.0, NO_STALL, 120.0)))
            .sum()
    };
    let (two, three) = (total(2), total(TARGET_FRAMES / BLOCK_FRAMES));
    println!("UNDERRUNS, 70 runs of 120 s with 1 ms jitter: 2 blocks {two}, 3 blocks {three}");
    assert!(two > 0);
    assert_eq!(three, 0);
}

/// What the fixed depth covers: one late packet, on top of no other jitter.
#[test]
fn the_longest_late_packet_without_a_dropout() {
    let longest = |phase| {
        let steps = (1..160).map(|i| f64::from(i) * 0.25);
        steps
            .take_while(|&ms| underruns(3, 0.0, phase, 0.0, (1000, ms), 8.0) == 0)
            .last()
            .unwrap_or(0.0)
    };
    let covered: Vec<f64> = phases().map(longest).collect();
    println!("LONGEST late packet without a dropout, per phase: {covered:?} ms");
    assert!(covered.iter().all(|&ms| (5.0..=11.0).contains(&ms)));
}
