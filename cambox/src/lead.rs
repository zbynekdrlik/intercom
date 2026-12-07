//! How far ahead of the headset the playback is written (intercom#55, owner 6.12.2026: the
//! sidetone, the cameraman's own voice in his headphones, must be fast).
//!
//! **Why the lead is the sidetone's latency.** The loop reads one capture period and writes it.
//! Sample `i` of a period was captured `P - i` frames before the read returned, and it plays
//! `D - P + i` frames after the write, where `D` is `snd_pcm_delay` right after the write. So EVERY
//! sample's sidetone latency is `D` plus the time between the read and the write plus the capture's
//! USB transport (at most one 1 ms packet: snd-usb-audio makes capture URBs at most 1 ms,
//! `sound/usb/endpoint.c` `data_ep_set_params`). The capture period itself cancels out.
//!
//! **Why it has to be held.** Nothing held `D` before: it was whatever the start left. On cam7
//! (6.12.2026, the in-program intercom with the same 256-frame periods) `snd_pcm_delay` read
//! 256..768 frames, median 576. snd-usb-audio in its low-latency mode moves the ring's frames into
//! URBs as soon as a whole URB is there (`pcm.c` `prepare_playback_urb`,
//! `snd_usb_pcm_playback_ack`; 3 URBs of 256 frames for a 256-frame period), and `snd_pcm_delay`
//! counts both the ring and those URBs (`snd_usb_pcm_delay`), so `D` is the whole lead. The capture
//! endpoint is ASYNC (the card's crystal) and the playback ADAPTIVE (the USB host's clock), so an
//! unheld lead also drifts: deeper, or down into underruns.
//!
//! **What this does.** Before each write the loop reads `D` (the trough, just before new frames
//! arrive). [`PlaybackLead`] steers the 1 s mean of those troughs to [`LEAD_MARGIN_FRAMES`] by the
//! RATIO of [`OutputResampler`], the hub's own resampler
//! (`intercom_audio::asrc`, issue 1461: a crossing between two clocks is a resampler, never a
//! dropped or repeated frame). A 128-frame write is then 127, 128 or 129 frames because the ratio
//! says so. A stream that is not playing (just opened, or prepared again after an underrun: `D` = 0) gets
//! the margin as silence in front of the write. At ratio 1 the resampler is the identity, 16 frames
//! (0.33 ms, [`asrc::ASRC_LOOKAHEAD`]) late.
//!
//! The margin covers the audio thread waking late. It is the config's `playback_lead_frames`
//! (default [`LEAD_MARGIN_FRAMES`], 256 = 5.3 ms, refused outside
//! [`LEAD_MARGIN_MIN_FRAMES`]..=[`LEAD_MARGIN_MAX_FRAMES`]). 1.9.45 held 128 (2.7 ms) with the
//! thread at SCHED_OTHER nice 10, and cam7 underran 0..50 times per 10 s (7.12.2026): a held lead
//! needs a real-time writer ([`crate::audio_sched`]) AND a margin above the wake-ups that remain.
//! A write is one card period, [`PERIOD_FRAMES`] = 128 (half a block, intercom#55: the sidetone
//! must stay under 10 ms). After the write `D` = margin + one period = 384 frames = 8 ms; with the
//! 1 ms capture packet and the 16-frame look-ahead the sidetone is about 9.6 ms before the
//! converters (`tests/sidetone_bench.rs`, simulated; the ADC and DAC add about 1 ms). With
//! 256-frame writes it was 512 frames after the write, 12.3 ms (cam7 1.9.46: 519..551).

use intercom_audio::asrc::{self, ReadPoint, ASRC_HISTORY, ASRC_LOOKAHEAD};

use crate::card::PERIOD_FRAMES;
use crate::return_queue::BLOCK_FRAMES;
use crate::wire::SAMPLE_RATE;

/// The default lead kept in the ring and the URBs just before a write (the config's
/// `playback_lead_frames`): 5.3 ms for the thread to wake late. 128 (2.7 ms) underran on cam7.
pub const LEAD_MARGIN_FRAMES: i64 = 256;
/// The smallest `playback_lead_frames` the config takes (1.3 ms).
pub const LEAD_MARGIN_MIN_FRAMES: i64 = 64;
/// The largest `playback_lead_frames` the config takes (16 ms): the 1024-frame ring minus one
/// 256-frame block (two writes of 128 since intercom#55's sidetone cut, so it leaves room), so the
/// held lead plus a write always fits the ring and the controller never sits at a limit (review of
/// the underrun fix). cam7 read up to 768 with an unheld lead; only the default 256 is benched and
/// measured.
pub const LEAD_MARGIN_MAX_FRAMES: i64 = 768;
/// `snd_pcm_delay` on a USB card counts the played frames in whole 1 ms USB frames
/// (`snd_usb_pcm_delay`), so a reading is 0..47 frames high, 23.5 on average: the 1 s mean of the
/// readings is steered to the margin plus that.
pub const DELAY_READ_BIAS_FRAMES: f64 = 23.5;
/// Writes per steering step: one second of writes of [`PERIOD_FRAMES`].
pub const STEER_WRITES: u32 = (SAMPLE_RATE as usize).div_ceil(PERIOD_FRAMES) as u32;
/// The proportional part, in ppm per frame of the 1 s mean off its goal (one ppm moves the lead by
/// 0.048 frames a second). With the integral below the loop is damped (about 1.2) and takes up a
/// 540 ppm offset within half a minute, the lead 1.7 ms off meanwhile (`tests/sidetone_bench.rs`).
pub const LEAD_P_PPM_PER_FRAME: f64 = 6.0;
/// The integral part, in ppm per frame and second: it takes up a clock offset, so the lead keeps
/// no lasting error.
pub const LEAD_I_PPM_PER_FRAME_S: f64 = 0.3;
/// The ratio's limit: the resampler's own (cam1's headset ADC ran +540 ppm against the hub).
pub const LEAD_MAX_PPM: f64 = asrc::ASRC_MAX_PPM;
/// The integral only learns while the 1 s mean is this close to its goal: a stalled card (the ring
/// full until the stall detector opens it again) or a deep start must not wind it up.
pub const LEAD_I_WINDOW_FRAMES: f64 = 300.0;

/// What goes in front of the next write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeadPlan {
    /// The resampled block alone.
    Keep,
    /// This many frames of silence, then the block: the stream is not playing.
    Prime(usize),
}

/// A PI controller on the 1 s mean of the pre-write `snd_pcm_delay`; its output is the ratio.
#[derive(Debug)]
pub struct PlaybackLead {
    /// The lead held before each write, in frames.
    margin: i64,
    sum: f64,
    count: u32,
    integral_ppm: f64,
    ppm: f64,
}

impl Default for PlaybackLead {
    /// The default margin, [`LEAD_MARGIN_FRAMES`].
    fn default() -> Self {
        PlaybackLead::new(LEAD_MARGIN_FRAMES)
    }
}

impl PlaybackLead {
    /// Hold `margin` frames before each write (a checked config's `playback_lead_frames`).
    pub fn new(margin: i64) -> Self {
        PlaybackLead {
            margin,
            sum: 0.0,
            count: 0,
            integral_ppm: 0.0,
            ppm: 0.0,
        }
    }

    pub fn margin(&self) -> i64 {
        self.margin
    }

    /// Forget the readings of this second (a new playback stream). The ratio and its integral
    /// stay: the clocks did not change.
    pub fn restart(&mut self) {
        self.sum = 0.0;
        self.count = 0;
    }

    /// The ratio the next write renders at (input frames per written frame).
    pub fn ratio(&self) -> f64 {
        1.0 + self.ppm * 1e-6
    }

    pub fn rate_ppm(&self) -> f64 {
        self.ppm
    }

    /// The plan for the next write, from `snd_pcm_delay` read just before it. `None` = it could
    /// not be read (an underrun the write is about to report): the second starts over.
    pub fn plan(&mut self, delay_before: Option<i64>) -> LeadPlan {
        let Some(delay) = delay_before else {
            self.restart();
            return LeadPlan::Keep;
        };
        if delay <= 0 {
            self.restart();
            return LeadPlan::Prime(self.margin as usize);
        }
        self.sum += delay as f64;
        self.count += 1;
        if self.count >= STEER_WRITES {
            let goal = self.margin as f64 + DELAY_READ_BIAS_FRAMES;
            let err = self.sum / f64::from(self.count) - goal;
            self.restart();
            let lim = LEAD_MAX_PPM;
            if err.abs() <= LEAD_I_WINDOW_FRAMES {
                self.integral_ppm =
                    (self.integral_ppm + err * LEAD_I_PPM_PER_FRAME_S).clamp(-lim, lim);
            }
            self.ppm = (self.integral_ppm + err * LEAD_P_PPM_PER_FRAME).clamp(-lim, lim);
        }
        LeadPlan::Keep
    }
}

/// The output resampler's state in frame counts: where it reads in the queued input. Pure, so the
/// bench runs it without samples.
#[derive(Debug, Clone, Copy)]
pub struct OutputClock {
    read: ReadPoint,
    queued: usize,
}

/// One write of [`OutputClock::take`]: render `frames` from `read`, then drop `drop` input frames.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Take {
    pub read: ReadPoint,
    pub frames: usize,
    pub drop: usize,
}

impl Default for OutputClock {
    /// [`ASRC_HISTORY`] frames of silence queued: the history the first output frame reads.
    fn default() -> Self {
        OutputClock {
            read: ReadPoint::at_prime(1.0),
            queued: ASRC_HISTORY,
        }
    }
}

impl OutputClock {
    pub fn push(&mut self, frames: usize) {
        self.queued += frames;
    }

    /// Every frame the queued input renders at `ratio`, keeping the look-ahead.
    pub fn take(&mut self, ratio: f64) -> Take {
        let read = ReadPoint { ratio, ..self.read };
        let room = self.queued as f64 - ASRC_LOOKAHEAD as f64 - read.pos;
        let mut frames = if room > 0.0 {
            (room / ratio).ceil() as usize
        } else {
            0
        };
        while frames > 0 && read.frames_needed(frames) > self.queued {
            frames -= 1;
        }
        while read.frames_needed(frames + 1) <= self.queued {
            frames += 1;
        }
        let (next, drop) = read.advanced(frames);
        self.read = next;
        self.queued -= drop;
        Take { read, frames, drop }
    }
}

/// The last stage before the card: the mixed blocks at the loop's (the capture's) clock in,
/// resampled at [`PlaybackLead::ratio`] onto the card's.
pub struct OutputResampler {
    clock: OutputClock,
    /// The queued input, interleaved stereo, the history first.
    queue: Vec<i16>,
    out: Vec<i16>,
}

impl Default for OutputResampler {
    fn default() -> Self {
        OutputResampler::new(LEAD_MARGIN_FRAMES)
    }
}

impl OutputResampler {
    /// Room for a prime of `margin` frames plus the blocks, so a write never allocates.
    pub fn new(margin: i64) -> Self {
        // The polyphase table is built here, never on the first real-time write.
        asrc::warm();
        let mut queue = Vec::with_capacity((ASRC_HISTORY + ASRC_LOOKAHEAD + 4 * BLOCK_FRAMES) * 2);
        queue.resize(ASRC_HISTORY * 2, 0);
        OutputResampler {
            clock: OutputClock::default(),
            queue,
            out: Vec::with_capacity((margin.max(0) as usize + 4 * BLOCK_FRAMES) * 2),
        }
    }

    /// What to write for `block` (interleaved stereo): the silence of `plan`, then every frame the
    /// queue renders at `ratio`. Nothing is allocated once the buffers have their size.
    pub fn frames(&mut self, block: &[i16], plan: LeadPlan, ratio: f64) -> &[i16] {
        self.queue.extend_from_slice(block);
        self.clock.push(block.len() / 2);
        let take = self.clock.take(ratio);
        self.out.clear();
        if let LeadPlan::Prime(silence) = plan {
            self.out.resize(silence * 2, 0);
        }
        let start = self.out.len();
        self.out.resize(start + take.frames * 2, 0);
        asrc::render_interleaved(take.read, &self.queue, 2, &mut self.out[start..]);
        self.queue.drain(..take.drop * 2);
        &self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steer(lead: &mut PlaybackLead, delay: i64, writes: u32) {
        for _ in 0..writes {
            assert_eq!(lead.plan(Some(delay)), LeadPlan::Keep);
        }
    }

    /// The in-file tests below hold the 1.9.45 margin, 128 (their delays are written for it); the
    /// default and any configured margin take the same code.
    #[test]
    fn the_margin_is_the_configured_one_and_256_by_default() {
        assert_eq!(PlaybackLead::default().margin(), 256);
        let mut lead = PlaybackLead::new(512);
        assert_eq!(lead.plan(Some(0)), LeadPlan::Prime(512));
        // 512 + 23.5 is the goal: exactly there for 5 s leaves the ratio at 1.
        steer(&mut lead, 535, STEER_WRITES * 5);
        assert!(lead.rate_ppm().abs() < 6.0, "{}", lead.rate_ppm());
        let mut lead = PlaybackLead::default();
        // 128 + 23.5 under the default's goal: the ratio goes down to deepen the lead.
        steer(&mut lead, 152, STEER_WRITES);
        assert!(lead.rate_ppm() < -600.0, "{}", lead.rate_ppm());
    }

    #[test]
    fn a_stream_that_is_not_playing_is_primed_with_the_margin() {
        let mut lead = PlaybackLead::new(128);
        assert_eq!(lead.plan(Some(0)), LeadPlan::Prime(128));
        assert_eq!(lead.plan(Some(-3)), LeadPlan::Prime(128));
        assert_eq!(lead.plan(None), LeadPlan::Keep);
    }

    #[test]
    fn the_ratio_is_a_pi_controller_on_the_one_second_mean() {
        let mut lead = PlaybackLead::new(128);
        // Exactly the goal (the margin plus the reading's half USB frame): ratio 1.
        steer(&mut lead, 152, STEER_WRITES * 5);
        assert!(
            (lead.rate_ppm() - (0.5 * LEAD_P_PPM_PER_FRAME + 2.5 * LEAD_I_PPM_PER_FRAME_S)).abs()
                < 1e-9,
            "152 is 0.5 over 151.5"
        );
        let mut lead = PlaybackLead::new(128);
        // 10.5 frames too deep for one second: P and one second of I.
        steer(&mut lead, 162, STEER_WRITES - 1);
        assert_eq!(lead.rate_ppm(), 0.0, "a whole second first");
        steer(&mut lead, 162, 1);
        assert!(
            (lead.rate_ppm() - 10.5 * (LEAD_P_PPM_PER_FRAME + LEAD_I_PPM_PER_FRAME_S)).abs() < 1e-9,
            "{}",
            lead.rate_ppm()
        );
        // Too shallow, far: P alone moves it hard the other way.
        steer(&mut lead, 1, STEER_WRITES);
        assert!(lead.rate_ppm() < -600.0, "{}", lead.rate_ppm());
        // The mean, not the lowest: one low reading in a second moves it by little.
        let mut lead = PlaybackLead::new(128);
        steer(&mut lead, 152, STEER_WRITES - 1);
        steer(&mut lead, 1, 1);
        assert!(lead.rate_ppm().abs() < 3.0, "{}", lead.rate_ppm());
    }

    /// Review finding: 3 s of a stalled card (the ring full) before its re-open must not leave
    /// the integral wound up for the fresh stream.
    #[test]
    fn a_full_ring_does_not_wind_up_the_integral() {
        let mut lead = PlaybackLead::new(128);
        steer(&mut lead, 900, STEER_WRITES * 3);
        assert_eq!(lead.rate_ppm(), LEAD_MAX_PPM, "P alone, at the limit");
        lead.restart();
        assert_eq!(lead.plan(Some(0)), LeadPlan::Prime(128));
        steer(&mut lead, 151, STEER_WRITES);
        assert!(
            lead.rate_ppm().abs() < 5.0,
            "only this second: {}",
            lead.rate_ppm()
        );
    }

    #[test]
    fn a_restart_starts_the_second_over_and_keeps_the_ratio() {
        let mut lead = PlaybackLead::new(128);
        steer(&mut lead, 200, STEER_WRITES);
        let ppm = lead.rate_ppm();
        steer(&mut lead, 900, STEER_WRITES - 1);
        lead.restart();
        steer(&mut lead, 151, STEER_WRITES - 1);
        assert_eq!(
            lead.rate_ppm(),
            ppm,
            "the readings before the restart are gone"
        );
        steer(&mut lead, 151, 1);
        assert!(lead.rate_ppm() < ppm, "{}", lead.rate_ppm());
    }

    /// At ratio 1 the block comes out bit for bit, [`ASRC_LOOKAHEAD`] frames late; silence goes
    /// first only when primed.
    #[test]
    fn at_ratio_one_the_output_is_the_input_a_look_ahead_late() {
        let mut resampler = OutputResampler::default();
        let block = |n: usize| -> Vec<i16> {
            (0..BLOCK_FRAMES * 2)
                .map(|i| (n * BLOCK_FRAMES + i / 2) as i16 * if i % 2 == 0 { 1 } else { -1 })
                .collect()
        };
        let first = resampler.frames(&block(0), LeadPlan::Keep, 1.0).to_vec();
        assert_eq!(first.len(), (BLOCK_FRAMES - ASRC_LOOKAHEAD) * 2);
        assert_eq!(first, block(0)[..first.len()]);
        let second = resampler
            .frames(&block(1), LeadPlan::Prime(3), 1.0)
            .to_vec();
        assert_eq!(second.len(), (3 + BLOCK_FRAMES) * 2);
        assert_eq!(second[..6], [0; 6]);
        let lookahead = ASRC_LOOKAHEAD * 2;
        assert_eq!(second[6..6 + lookahead], block(0)[first.len()..]);
        assert_eq!(
            second[6 + lookahead..],
            block(1)[..BLOCK_FRAMES * 2 - lookahead]
        );
    }

    /// The written frames follow the ratio and the queue never grows: 1000 blocks at +-500 ppm.
    #[test]
    fn a_ratio_writes_fewer_or_more_frames_and_the_queue_stays_bounded() {
        for (ppm, sign) in [(500.0, -1.0), (-500.0, 1.0)] {
            let mut clock = OutputClock::default();
            let mut written = 0usize;
            for _ in 0..1000 {
                clock.push(BLOCK_FRAMES);
                written += clock.take(1.0 + ppm * 1e-6).frames;
                assert!(clock.queued <= ASRC_HISTORY + ASRC_LOOKAHEAD + 2, "{ppm}");
            }
            let expected = 256_000.0 / (1.0 + ppm * 1e-6) - ASRC_LOOKAHEAD as f64;
            assert!((written as f64 - expected).abs() <= 2.0, "{ppm}: {written}");
            assert_eq!((written as f64 - 256_000.0).signum(), sign);
        }
    }

    /// The hub's resampler grade on this stage: a 1 kHz tone through it at 30 and 500 ppm has no
    /// cut or repeated frame (each written frame lies on the continuous sine).
    #[test]
    fn a_tone_through_a_steered_ratio_stays_a_clean_sine() {
        for ppm in [30.0, -30.0, 500.0] {
            let ratio = 1.0 + ppm * 1e-6;
            let mut resampler = OutputResampler::default();
            let tone = |frame: f64| (frame * 2.0 * std::f64::consts::PI * 1000.0 / 48_000.0).sin();
            let (mut out, mut worst) = (0usize, 0.0f64);
            for n in 0..400 {
                let block: Vec<i16> = (0..BLOCK_FRAMES * 2)
                    .map(|i| (tone((n * BLOCK_FRAMES + i / 2) as f64) * 16_000.0) as i16)
                    .collect();
                for frame in resampler.frames(&block, LeadPlan::Keep, ratio).chunks(2) {
                    // Written frame k reads input frame k x ratio (the history is the delay).
                    let want = tone(out as f64 * ratio) * 16_000.0;
                    if n > 2 {
                        worst = worst.max((f64::from(frame[0]) - want).abs());
                    }
                    out += 1;
                }
            }
            // A cut or a repeated frame at 1 kHz is an error of ~2000 at this level.
            assert!(worst < 20.0, "{ppm} ppm: {worst}");
        }
    }
}
