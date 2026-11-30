//! One hub's return audio, waiting to be played.
//!
//! Each hub has a queue of its own. Until 30.11.2026 every hub's packets went into ONE buffer, so
//! two hubs with the same stream name were interleaved into chopped audio. Here each stream crosses
//! into the headset card's clock by itself ([`NetworkFill`], the hub's own controller), and only
//! the finished blocks are added up.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use intercom_audio::asrc::{self, ReadPoint};
use intercom_audio::vban_jitter::{vban_cap_blocks, NetworkFill, NetworkFillStats, PopPlan};

use crate::wire::{RETURN_FRAMES, RETURN_SAMPLES, SAMPLE_RATE};

/// Frames played at a time: one period of the headset card.
pub const BLOCK_FRAMES: usize = 256;

/// The fixed depth the queue starts at and is held around: three blocks, 16 ms. It never adapts.
/// A pop needs one block plus the resampler's 16 frames, and the depth drops by one packet (256
/// frames) each time the hub's clock slips past the card's. Two blocks would not cover both
/// (`tests/latency_bench.rs`).
pub const TARGET_BLOCKS: usize = 3;
pub const TARGET_FRAMES: usize = TARGET_BLOCKS * BLOCK_FRAMES;

/// Above this depth the queue jumps back to its target (counted as a resync).
const CAP_FRAMES: usize = vban_cap_blocks(TARGET_BLOCKS) * BLOCK_FRAMES;

/// A stream silent for longer than this starts over, so its old tail is never played.
const STALE: Duration = Duration::from_millis(500);

pub struct ReturnQueue {
    left: VecDeque<i16>,
    right: VecDeque<i16>,
    fill: NetworkFill,
    out: Vec<Vec<i16>>,
    last_rx: Option<Instant>,
    /// The queue ran dry. It is an underrun only when the stream goes on.
    ran_dry: bool,
    underruns: u64,
}

impl Default for ReturnQueue {
    fn default() -> Self {
        Self::with_target(TARGET_FRAMES)
    }
}

impl ReturnQueue {
    /// A queue with another fixed depth (the benches compare depths).
    pub fn with_target(target_frames: usize) -> Self {
        ReturnQueue {
            left: VecDeque::with_capacity(CAP_FRAMES + 2 * RETURN_FRAMES),
            right: VecDeque::with_capacity(CAP_FRAMES + 2 * RETURN_FRAMES),
            fill: NetworkFill::with_rate(target_frames, CAP_FRAMES, SAMPLE_RATE),
            out: vec![vec![0; BLOCK_FRAMES]; 2],
            last_rx: None,
            ran_dry: false,
            underruns: 0,
        }
    }

    /// Drop what is queued and start again from the fixed depth.
    pub fn restart(&mut self) {
        self.left.clear();
        self.right.clear();
        self.fill.restart();
        self.ran_dry = false;
    }

    /// Forget everything the stream taught, its clock too (the hub has another address).
    pub fn clear(&mut self) {
        let underruns = self.underruns;
        *self = Self::with_target(self.fill.target());
        self.underruns = underruns;
    }

    /// A packet arrived at `now`, which is `card_s` seconds on the card's own clock.
    pub fn push(&mut self, samples: &[i16; RETURN_SAMPLES], card_s: f64, now: Instant) {
        let stale = self
            .last_rx
            .is_some_and(|t| now.saturating_duration_since(t) > STALE);
        if stale {
            self.left.clear();
            self.right.clear();
            self.fill.restart_after_stall();
        } else if self.ran_dry {
            self.underruns += 1;
        }
        self.ran_dry = false;
        self.last_rx = Some(now);
        self.fill.note_arrival(RETURN_FRAMES, card_s);
        for [left, right] in samples.as_chunks::<2>().0 {
            self.left.push_back(*left);
            self.right.push_back(*right);
        }
        if let Some(keep) = self.fill.overrun_keep(self.left.len()) {
            let drop = self.left.len() - keep;
            self.left.drain(..drop);
            self.right.drain(..drop);
        }
    }

    /// Add one block to `sum` (interleaved stereo). A queue without a whole block adds nothing.
    pub fn add_block(&mut self, sum: &mut [i32; BLOCK_FRAMES * 2]) {
        let Some((read, consume)) = self.plan_block() else {
            return;
        };
        let inputs: [&[i16]; 2] = [self.left.make_contiguous(), self.right.make_contiguous()];
        asrc::render_planar(read, &inputs, &mut self.out);
        let frames = self.out[0].iter().zip(&self.out[1]);
        for (pair, (left, right)) in sum.as_chunks_mut::<2>().0.iter_mut().zip(frames) {
            pair[0] += i32::from(*left);
            pair[1] += i32::from(*right);
        }
        self.consume(consume);
    }

    /// The next block's read point and how many frames it uses up. `None` = silence.
    fn plan_block(&mut self) -> Option<(ReadPoint, usize)> {
        match self.fill.plan_pop(self.left.len(), BLOCK_FRAMES) {
            PopPlan::Silent { ran_dry } => {
                self.ran_dry |= ran_dry;
                None
            }
            PopPlan::Audio {
                skip,
                read,
                consume,
            } => {
                self.consume(skip);
                Some((read, consume))
            }
        }
    }

    fn consume(&mut self, frames: usize) {
        self.left.drain(..frames);
        self.right.drain(..frames);
    }

    pub fn underruns(&self) -> u64 {
        self.underruns
    }

    /// The frames queued now.
    pub fn queued(&self) -> usize {
        self.left.len()
    }

    pub fn stats(&self) -> NetworkFillStats {
        self.fill.stats()
    }
}

/// The time on the headset card's clock, which is the clock [`NetworkFill`] has to time arrivals
/// on. The card runs up to ~500 ppm off CLOCK_MONOTONIC, more than the depth correction alone can
/// absorb. Its time is the frames played so far. Between two blocks it runs on with the system
/// clock for at most one block, so it never goes back and stands still while the card does.
#[derive(Debug, Default)]
pub struct CardClock {
    blocks: u64,
    last_block: Option<Instant>,
}

/// A gap between two blocks longer than this means the card lost time: the queues start over.
/// It is above the card's whole buffer (21 ms) and any catch-up from it.
const MAX_GAP: Duration = Duration::from_millis(40);

impl CardClock {
    /// One block is taken at `now`. True when the card stood still before it.
    pub fn block(&mut self, now: Instant) -> bool {
        let gap = self
            .last_block
            .is_some_and(|t| now.saturating_duration_since(t) > MAX_GAP);
        self.blocks += 1;
        self.last_block = Some(now);
        gap
    }

    /// Seconds on the card's clock at `now`.
    pub fn seconds(&self, now: Instant) -> f64 {
        let block_s = BLOCK_FRAMES as f64 / f64::from(SAMPLE_RATE);
        let since = self.last_block.map_or(0.0, |t| {
            now.saturating_duration_since(t).as_secs_f64().min(block_s)
        });
        self.blocks as f64 * block_s + since
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: Duration = Duration::from_nanos(5_333_333);

    fn block(queue: &mut ReturnQueue) -> [i32; BLOCK_FRAMES * 2] {
        let mut sum = [0; BLOCK_FRAMES * 2];
        queue.add_block(&mut sum);
        sum
    }

    /// Run hub and card for `blocks` at their own rates (ppm off the system clock). Returns the
    /// deepest and the shallowest queue after the first 20 s.
    fn drift(queue: &mut ReturnQueue, hub_ppm: f64, card_ppm: f64, blocks: u64) -> (usize, usize) {
        let t0 = Instant::now();
        let period = BLOCK.as_secs_f64();
        let hub_step = period / (1.0 + hub_ppm * 1e-6);
        let card_step = period / (1.0 + card_ppm * 1e-6);
        let mut clock = CardClock::default();
        let (mut sent, mut deepest, mut shallowest) = (0u64, 0, usize::MAX);
        for n in 0..blocks {
            let at = card_step * n as f64;
            while hub_step * sent as f64 <= at {
                let now = t0 + Duration::from_secs_f64(hub_step * sent as f64);
                queue.push(&[1000; RETURN_SAMPLES], clock.seconds(now), now);
                sent += 1;
            }
            clock.block(t0 + Duration::from_secs_f64(at));
            if at > 20.0 {
                deepest = deepest.max(queue.queued());
                shallowest = shallowest.min(queue.queued());
            }
            // Everything but the sound itself, which would take minutes in a debug build.
            if let Some((_, frames)) = queue.plan_block() {
                queue.consume(frames);
            }
        }
        (deepest, shallowest)
    }

    #[test]
    fn nothing_plays_before_the_fixed_depth_is_reached() {
        let t0 = Instant::now();
        let mut queue = ReturnQueue::default();
        for n in 0..3 {
            assert!(block(&mut queue).iter().all(|&s| s == 0));
            queue.push(&[1000; RETURN_SAMPLES], 0.0, t0 + BLOCK * n);
        }
        assert!(
            block(&mut queue).iter().all(|&s| s == 0),
            "768 frames and no history"
        );
        queue.push(&[1000; RETURN_SAMPLES], 0.0, t0 + BLOCK * 3);
        assert!(block(&mut queue).iter().all(|&s| s == 1000));
        assert_eq!(queue.stats().target_frames, TARGET_FRAMES);
    }

    /// The target, the cap and the fixed depth never move, at the worst card seen so far (cam1,
    /// +540 ppm) and at its opposite. Timed on the system clock, the fit would be 540 ppm off.
    #[test]
    fn a_drifting_card_neither_underruns_nor_resyncs_for_twenty_minutes() {
        for (hub, card) in [(0.0, 540.0), (0.0, -540.0), (50.0, -300.0), (-50.0, 300.0)] {
            let mut queue = ReturnQueue::default();
            let (deepest, shallowest) = drift(&mut queue, hub, card, 225_000);
            let stats = queue.stats();
            assert_eq!(queue.underruns(), 0, "hub {hub} card {card}: {stats:?}");
            assert_eq!(stats.resyncs, 0, "hub {hub} card {card}: {stats:?}");
            assert!(
                (stats.rate_ppm - (hub - card)).abs() < 25.0,
                "{hub} {card}: {stats:?}"
            );
            assert!(
                deepest <= TARGET_FRAMES + 2 * BLOCK_FRAMES,
                "{hub} {card}: {deepest}"
            );
            assert!(shallowest >= BLOCK_FRAMES, "{hub} {card}: {shallowest}");
        }
    }

    #[test]
    fn one_missed_packet_run_is_one_underrun_and_a_stop_is_none() {
        let t0 = Instant::now();
        let mut queue = ReturnQueue::default();
        for n in 0..5 {
            queue.push(&[7; RETURN_SAMPLES], 0.0, t0 + BLOCK * n);
        }
        for _ in 0..10 {
            block(&mut queue);
        }
        assert_eq!(queue.underruns(), 0, "not judged before the next packet");
        queue.push(&[7; RETURN_SAMPLES], 0.0, t0 + BLOCK * 15);
        assert_eq!(queue.underruns(), 1);

        for n in 16..21 {
            queue.push(&[7; RETURN_SAMPLES], 0.0, t0 + BLOCK * n);
        }
        for _ in 0..10 {
            block(&mut queue);
        }
        queue.push(&[7; RETURN_SAMPLES], 0.0, t0 + Duration::from_secs(5));
        assert_eq!(queue.underruns(), 1, "the hub had stopped");
        assert_eq!(queue.stats().stalls, 1);
        assert_eq!(queue.queued(), RETURN_FRAMES, "its old tail is gone");
    }

    #[test]
    fn a_card_that_stands_still_never_deepens_the_queue() {
        let t0 = Instant::now();
        let mut queue = ReturnQueue::default();
        for n in 0..2000 {
            queue.push(&[7; RETURN_SAMPLES], 0.0, t0 + BLOCK * n);
            assert!(queue.queued() <= CAP_FRAMES);
        }
        assert!(queue.stats().resyncs > 0);
        queue.restart();
        assert_eq!(queue.queued(), 0);
        assert!(!queue.stats().primed);
    }

    #[test]
    fn clearing_forgets_the_clock_but_keeps_the_underrun_count() {
        let mut queue = ReturnQueue::default();
        drift(&mut queue, 0.0, 540.0, 20_000);
        assert!(queue.stats().rate_ppm < -400.0);
        queue.underruns = 3;
        queue.clear();
        assert_eq!((queue.stats().rate_ppm, queue.queued()), (0.0, 0));
        assert_eq!(queue.underruns(), 3);
    }

    #[test]
    fn the_card_clock_follows_the_blocks_and_stands_still_with_the_card() {
        let t0 = Instant::now();
        let mut clock = CardClock::default();
        assert_eq!(
            clock.seconds(t0 + Duration::from_secs(9)),
            0.0,
            "no block yet"
        );
        assert!(!clock.block(t0));
        let one = clock.seconds(t0);
        assert!((one - 256.0 / 48_000.0).abs() < 1e-12);
        assert!(clock.seconds(t0 + BLOCK / 2) > one);
        let stopped = clock.seconds(t0 + Duration::from_secs(1));
        assert_eq!(stopped, clock.seconds(t0 + Duration::from_secs(60)));
        assert!(
            clock.block(t0 + Duration::from_secs(60)),
            "the card stood still"
        );
        assert!(clock.seconds(t0 + Duration::from_secs(60)) >= stopped);
        assert!(!clock.block(t0 + Duration::from_secs(60) + MAX_GAP));
    }
}
