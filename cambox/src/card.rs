//! The headset card as the audio loop sees it. `alsa_card.rs` is the real one; the tests and the
//! fake service use others. Dropping a stream closes it at once, without playing out its buffer.

use crate::playback_stall::{CardIdentity, IdentityRead};
use crate::return_queue::BLOCK_FRAMES;

/// The card's period, and what the audio loop reads and writes at a time: half a block, 128
/// frames (2.7 ms). The network side keeps [`BLOCK_FRAMES`]: one block is read and written in
/// [`PERIODS_PER_BLOCK`] periods. intercom#55 (owner 6.12.2026: the sidetone must be fast): the
/// sidetone is the held lead plus one write plus the 1 ms capture packet, so a 128-frame write
/// takes it from ~12.3 ms (a whole 256-frame block on top of the lead, cam7 1.9.46) to ~9.6 ms
/// before the converters (`tests/sidetone_bench.rs`).
pub const PERIOD_FRAMES: usize = BLOCK_FRAMES / 2;
/// Periods per network block.
pub const PERIODS_PER_BLOCK: usize = BLOCK_FRAMES / PERIOD_FRAMES;
/// The card's ring, both directions: 1024 frames (21 ms).
pub const RING_FRAMES: usize = 4 * BLOCK_FRAMES;

const _: () = assert!(PERIODS_PER_BLOCK * PERIOD_FRAMES == BLOCK_FRAMES);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardError {
    pub errno: i32,
    pub text: String,
}

pub trait Capture {
    /// Read mono samples, waiting for them. Returns how many frames were read.
    fn read(&mut self, buffer: &mut [i16]) -> Result<usize, CardError>;
    /// Whether the stream works again after this error.
    fn recover(&mut self, errno: i32) -> bool;
}

pub trait Playback {
    /// Write interleaved stereo, waiting for room. Returns how many frames were written.
    fn write(&mut self, samples: &[i16]) -> Result<usize, CardError>;
    fn recover(&mut self, errno: i32) -> bool;
    /// Frames still to be played (`snd_pcm_delay`).
    fn delay(&self) -> Option<i64>;
    /// The card this stream was opened on.
    fn identity(&self) -> Option<CardIdentity>;
}

pub trait Card: Send + 'static {
    type Capture: Capture;
    type Playback: Playback;
    fn open_capture(&self) -> Result<Self::Capture, CardError>;
    fn open_playback(&self) -> Result<Self::Playback, CardError>;
    /// The card with the configured id right now.
    fn present(&self) -> IdentityRead;
}

/// What [`write_all`] met on the way.
pub struct WriteResult {
    /// Writes the card took only part of.
    pub short_writes: u32,
    pub error: Option<CardError>,
}

/// Write every frame: a write the card takes only part of is followed by one for the rest. A write
/// that takes nothing ends it and loses the rest of that block (a blocking ALSA write returns short
/// only on a signal or an error); it counts as a short write. An error ends it too and is returned
/// in `error`. Returns the frames written.
pub fn write_all(playback: &mut impl Playback, frames: &[i16]) -> (u64, WriteResult) {
    let mut done = 0;
    let mut result = WriteResult {
        short_writes: 0,
        error: None,
    };
    while done < frames.len() {
        match playback.write(&frames[done..]) {
            Ok(written) => {
                let samples = (written * 2).min(frames.len() - done);
                done += samples;
                if done < frames.len() {
                    result.short_writes += 1;
                }
                if samples == 0 {
                    break;
                }
            }
            Err(e) => {
                result.error = Some(e);
                break;
            }
        }
    }
    ((done / 2) as u64, result)
}
