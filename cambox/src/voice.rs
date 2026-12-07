//! What happens to the sound itself, ported from camera-box `src/intercom.rs` (MIT, dev
//! `d15f3275e5`): the mic's pre-clip, gain and limiter, and the headset's mix of return audio and
//! sidetone. The gains, the order and the rounding are the same.

use std::collections::VecDeque;

use crate::config::Config;
use crate::gate::{MicAudio, MIC_PACKET_FRAMES};
use crate::limiter::PeakLimiter;
use crate::wire::SAMPLE_RATE;

/// Samples near full scale are plug/unplug garbage: clipped before the gain multiplies them.
const PRE_CLIP: i16 = 30_000;
/// The most sidetone samples kept waiting.
const SIDETONE_MAX: usize = 512;

pub struct Voice {
    mic_gain: f32,
    headphone_gain: f32,
    sidetone_gain: f32,
    limiter: Option<PeakLimiter>,
    sidetone: VecDeque<i16>,
}

impl Voice {
    pub fn new(config: &Config) -> Self {
        Voice {
            mic_gain: config.mic_gain,
            headphone_gain: config.headphone_gain,
            sidetone_gain: config.sidetone_gain,
            limiter: config
                .limiter_enabled
                .then(|| PeakLimiter::new(config.limiter_threshold, SAMPLE_RATE)),
            sidetone: VecDeque::with_capacity(SIDETONE_MAX * 2),
        }
    }

    /// Captured samples of an UNMUTED mic, as soon as they are read: the raw sidetone for the next
    /// [`Voice::headset`].
    pub fn sidetone(&mut self, captured: &[i16]) {
        for &sample in captured {
            if self.sidetone.len() < SIDETONE_MAX {
                self.sidetone.push_back(sample);
            }
        }
    }

    /// Captured samples of an UNMUTED mic: the packets' audio.
    pub fn mic(&mut self, captured: &[i16]) -> Vec<MicAudio> {
        let mut samples: Vec<i16> = captured
            .iter()
            .map(|&s| {
                let clipped = s.clamp(-PRE_CLIP, PRE_CLIP);
                (clipped as f32 * self.mic_gain).clamp(-32768.0, 32767.0) as i16
            })
            .collect();
        if let Some(limiter) = &mut self.limiter {
            limiter.process_buffer(&mut samples);
        }
        samples
            .chunks(MIC_PACKET_FRAMES)
            .map(MicAudio::new)
            .collect()
    }

    /// What the headset plays (interleaved stereo, as long as `returns`): the hub's return audio
    /// plus the sidetone. The right channel takes the NEXT sidetone sample, as before; at the end
    /// of a write, where the next one is not captured yet, it repeats the left one (intercom#55:
    /// 0 there was a one-sample dip per write).
    pub fn headset(&mut self, returns: &[i16], muted: bool, out: &mut [i16]) {
        let mut left = 0;
        for (i, (out, &sample)) in out.iter_mut().zip(returns).enumerate() {
            let ret = (sample as f32 * self.headphone_gain) as i32;
            let sidetone = if muted {
                0
            } else {
                let mono = if i % 2 == 0 {
                    left = self.sidetone.pop_front().unwrap_or(0);
                    left
                } else {
                    self.sidetone.front().copied().unwrap_or(left)
                };
                (mono as f32 * self.sidetone_gain) as i32
            };
            *out = ret.saturating_add(sidetone).clamp(-32768, 32767) as i16;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::ReturnGate;
    use crate::return_queue::BLOCK_FRAMES;
    use std::time::Instant;

    fn config(extra: &str) -> Config {
        let text = "stream_name = \"cam7\"\nhub = \"a\"\nstatus_bind = \"127.0.0.1:1\"\n";
        Config::parse(&format!("{text}{extra}")).unwrap()
    }

    /// Any repeatable signal with loud and quiet parts.
    fn signal(block: usize, i: usize) -> i16 {
        let x = (block * BLOCK_FRAMES + i) as f32;
        let loud = if block.is_multiple_of(7) {
            32_000.0
        } else {
            900.0
        };
        ((x * 0.05).sin() * loud) as i16
    }

    /// The mic samples as an open gate lets them out (its silent start already passed).
    fn sent(gate: &mut ReturnGate, packets: &[MicAudio], now: Instant) -> Vec<i16> {
        let mut bytes = Vec::new();
        for packet in packets {
            gate.payload(packet, now).write_stereo(&mut bytes);
        }
        let frames = bytes.chunks(4);
        frames.map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
    }

    /// The mic chain and the mix of camera-box's `run_intercom_inner`, copied literally, against
    /// the ported ones: the same samples, so neither path gained a frame of latency.
    #[test]
    fn mic_sidetone_and_return_mix_are_sample_identical_to_the_in_program_code() {
        for extra in [
            "",
            "limiter_enabled = false",
            "mic_gain = 2.0\nsidetone_gain = 3.0\nheadphone_gain = 0.5",
        ] {
            let config = config(extra);
            let mut voice = Voice::new(&config);
            let now = Instant::now();
            let mut gate = ReturnGate::default();
            for n in 0..8 {
                gate.valid_packet(n, now).unwrap();
            }
            gate.payload(&MicAudio::new(&[0; 128]), now);

            let mut limiter = config
                .limiter_enabled
                .then(|| PeakLimiter::new(config.limiter_threshold, 48_000));
            let mut sidetone_buf = VecDeque::<i16>::with_capacity(1024);
            for block in 0..60 {
                let is_muted = (20..30).contains(&block);
                let capture_buf: Vec<i16> = (0..BLOCK_FRAMES).map(|i| signal(block, i)).collect();
                let returns: [i16; BLOCK_FRAMES * 2] =
                    std::array::from_fn(|i| signal(block + 3, i) / 9);

                if !is_muted {
                    for &sample in &capture_buf {
                        if sidetone_buf.len() < 512 {
                            sidetone_buf.push_back(sample);
                        }
                    }
                    const PRE_CLIP_THRESHOLD: i16 = 30000;
                    let mut vban_samples: Vec<i16> = capture_buf
                        .iter()
                        .map(|&s| {
                            let clipped = s.clamp(-PRE_CLIP_THRESHOLD, PRE_CLIP_THRESHOLD);
                            (clipped as f32 * config.mic_gain).clamp(-32768.0, 32767.0) as i16
                        })
                        .collect();
                    if let Some(ref mut lim) = limiter {
                        lim.process_buffer(&mut vban_samples);
                    }
                    voice.sidetone(&capture_buf);
                    let packets = voice.mic(&capture_buf);
                    assert_eq!(packets.len(), 2);
                    assert_eq!(
                        sent(&mut gate, &packets, now),
                        vban_samples,
                        "block {block}"
                    );
                }
                let mut playback_buf = [0i16; BLOCK_FRAMES * 2];
                // The one deliberate difference (intercom#55): with the queue empty at the end of
                // a write, the right channel repeats the left sample (`last`) instead of 0.
                let mut last = 0;
                for (i, sample) in playback_buf.iter_mut().enumerate() {
                    let vban = (returns.get(i).copied().unwrap_or(0) as f32 * config.headphone_gain)
                        as i32;
                    let sidetone = if is_muted {
                        0
                    } else {
                        let mono = if i % 2 == 0 {
                            last = sidetone_buf.pop_front().unwrap_or(0);
                            last
                        } else {
                            sidetone_buf.front().copied().unwrap_or(last)
                        };
                        (mono as f32 * config.sidetone_gain) as i32
                    };
                    *sample = (vban + sidetone).clamp(-32768, 32767) as i16;
                }
                let mut out = [0i16; BLOCK_FRAMES * 2];
                voice.headset(&returns, is_muted, &mut out);
                assert_eq!(out, playback_buf, "block {block}");
            }
        }
    }

    /// intercom#55: the sidetone of one card period is played in that period's write, so the
    /// queue is empty at its end. The right channel's NEXT sample is not there yet: it repeats
    /// the left one, never drops to 0 for one sample per write (a buzz at the write rate).
    #[test]
    fn the_sidetone_never_dips_to_zero_at_the_end_of_a_write() {
        let mut voice = Voice::new(&config("sidetone_gain = 1.0\nheadphone_gain = 1.0"));
        let period = crate::card::PERIOD_FRAMES;
        let captured: Vec<i16> = (0..period).map(|i| 1000 + i as i16).collect();
        voice.sidetone(&captured);
        let mut out = vec![7i16; period * 2];
        voice.headset(&vec![0; period * 2], false, &mut out);
        let left: Vec<i16> = out.iter().step_by(2).copied().collect();
        assert_eq!(left, captured);
        // Right = the next sample, and at the end of the write the last one again.
        let mut right = captured[1..].to_vec();
        right.push(captured[period - 1]);
        assert_eq!(
            out.iter().skip(1).step_by(2).copied().collect::<Vec<_>>(),
            right
        );
    }

    #[test]
    fn the_largest_gains_never_overflow() {
        let gains = "mic_gain = 1000.0\nsidetone_gain = 1000.0\nheadphone_gain = 1000.0";
        let mut voice = Voice::new(&config(gains));
        voice.sidetone(&[i16::MAX; BLOCK_FRAMES]);
        voice.mic(&[i16::MAX; BLOCK_FRAMES]);
        let mut out = [0i16; BLOCK_FRAMES * 2];
        voice.headset(&[i16::MAX; BLOCK_FRAMES * 2], false, &mut out);
        assert_eq!(out[0], i16::MAX);
    }
}
