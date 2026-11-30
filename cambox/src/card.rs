//! The headset card as the audio loop sees it. `alsa_card.rs` is the real one; the tests and the
//! fake service use others. Dropping a stream closes it at once, without playing out its buffer.

use crate::playback_stall::{CardIdentity, IdentityRead};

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
