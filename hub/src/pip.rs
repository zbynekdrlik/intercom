//! The alive pip (intercom#36, owner 6.12.2026: "vyskusajme 1 ale musis do vediet operativne
//! vypnut").
//!
//! The cameramen cannot tell whether the intercom still runs: an iPhone suspends the page, a
//! cambox headphone output goes silent (cam5/cam6, intercom#59), and silence sounds the same as a
//! quiet rig. So the hub mixes a short soft tone into every LISTENER's return once every
//! [`PIP_INTERVAL_S`] seconds: each cambox VBAN return and the phones participant. It proves the
//! whole path to the ear: when the pip stops, the path is dead. The cutters, the program, the HDMI
//! leg, the Dante device and the speakers never get it ([`is_listener`]).
//!
//! - The shape ([`PipWave`]): a [`PIP_FREQ_HZ`] sine, [`PIP_LENGTH_MS`] long, raised-cosine fades
//!   of [`PIP_FADE_MS`] at both ends (no click), [`PIP_LEVEL_DBFS`] peak. Built once with the
//!   engine, never on the real-time thread.
//! - The timing: on the hub block clock. Block `tick` carries the pip's samples from `(tick mod
//!   interval) x block_frames` on, `interval` = [`interval_blocks`] (1875 blocks of 256 frames at
//!   48 kHz = 10 s). Every leg gets the same samples in the same block: one phase for all.
//! - The switch ([`PipSwitch`]): one atomic flag, a relaxed load per block on the hub-mix thread
//!   (no lock, no log, no allocation there). The owner turns it off live on the cutters' level
//!   page (loopback `:8791`, `POST /api/pip`), it is stored in `levels_file` beside the sliders, and
//!   it is ON when nothing is stored.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::Serialize;

use crate::matrix::{Participant, ADAPTER_JANUS, ADAPTER_VBAN, ADAPTER_WEBRTC};

/// One pip every this many seconds.
pub const PIP_INTERVAL_S: u32 = 10;
/// The pip's length.
pub const PIP_LENGTH_MS: u32 = 60;
/// The raised-cosine fade at each end of the pip (inside its length).
pub const PIP_FADE_MS: u32 = 10;
/// The pip's tone.
pub const PIP_FREQ_HZ: f32 = 1000.0;
/// The pip's peak, dBFS (PCM16 full scale = 0 dBFS): soft, under any talkback.
pub const PIP_LEVEL_DBFS: f32 = -30.0;

/// The pip's peak amplitude in PCM16 units: `32767 x 10^(PIP_LEVEL_DBFS / 20)` (~1036).
pub fn pip_peak() -> f32 {
    f32::from(i16::MAX) * 10f32.powf(PIP_LEVEL_DBFS / 20.0)
}

/// The pip interval in hub blocks: [`PIP_INTERVAL_S`] x `sample_rate` / `block_frames`, rounded,
/// at least 1 (1875 at 48 kHz / 256 frames).
pub fn interval_blocks(sample_rate: u32, block_frames: usize) -> u64 {
    let frames = u64::from(PIP_INTERVAL_S) * u64::from(sample_rate);
    let block = (block_frames as u64).max(1);
    ((frames + block / 2) / block).max(1)
}

/// One block-loop cycle on the pip's clock: `next` is the tick the cycle would have without a
/// loss, `lost` the ticks the grid gave up right before it (only the current cycle of a late wake
/// has any). Returns the tick this cycle mixes and the one after it, so the pip keeps the grid's
/// 10 s across a late wake.
pub fn cycle_tick(next: u64, lost: u64) -> (u64, u64) {
    let tick = next.wrapping_add(lost);
    (tick, tick.wrapping_add(1))
}

/// The start-up line: which legs get the pip, whether it starts on, and its shape. A hub with
/// listener legs but no level sliders has no control listener, so its pip cannot be switched off:
/// a warning says so (no deployed TOML is like that).
pub fn log_start(pip: &PipSwitch, has_controls: bool) {
    if pip.legs() == 0 {
        tracing::info!("alive pip: no listener leg on this hub, no pip");
        return;
    }
    tracing::info!(
        legs = pip.legs(),
        enabled = pip.is_on(),
        interval_s = PIP_INTERVAL_S,
        length_ms = PIP_LENGTH_MS,
        level_dbfs = PIP_LEVEL_DBFS,
        freq_hz = PIP_FREQ_HZ,
        "alive pip: into every cambox return and the phones"
    );
    if !has_controls {
        tracing::warn!(
            legs = pip.legs(),
            "alive pip: this hub has no [[level]], so no control listener: the pip stays on and cannot be switched off live"
        );
    }
}

/// Whether a participant is a listener leg that gets the pip: a cambox's VBAN return (role
/// `cambox`, adapter `vban`, with output channels) or the phones participant (adapter `janus` or
/// `webrtc`). Never the cutters, the program, the HDMI leg, the Dante device or the speakers.
pub fn is_listener(p: &Participant) -> bool {
    if p.out_channels == 0 {
        return false;
    }
    (p.role == "cambox" && p.adapter == ADAPTER_VBAN)
        || p.adapter == ADAPTER_JANUS
        || p.adapter == ADAPTER_WEBRTC
}

/// The pip's samples and its period on the block clock.
#[derive(Debug, Clone)]
pub struct PipWave {
    samples: Vec<f32>,
    interval_blocks: u64,
    block_frames: usize,
}

impl PipWave {
    /// The pip for this hub rate and block size.
    pub fn new(sample_rate: u32, block_frames: usize) -> Self {
        let rate = sample_rate.max(1) as f32;
        let ms = |v: u32| (u64::from(sample_rate) * u64::from(v) / 1000) as usize;
        let n = ms(PIP_LENGTH_MS);
        let fade = ms(PIP_FADE_MS).max(1);
        let peak = pip_peak();
        let step = 2.0 * std::f32::consts::PI * PIP_FREQ_HZ / rate;
        let samples = (0..n)
            .map(|i| {
                let edge = i.min(n - 1 - i);
                let env = if edge < fade {
                    0.5 * (1.0 - (std::f32::consts::PI * edge as f32 / fade as f32).cos())
                } else {
                    1.0
                };
                peak * env * (step * i as f32).sin()
            })
            .collect();
        PipWave {
            samples,
            interval_blocks: interval_blocks(sample_rate, block_frames),
            block_frames: block_frames.max(1),
        }
    }

    /// The whole pip, sample by sample.
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    /// The period in hub blocks.
    pub fn interval_blocks(&self) -> u64 {
        self.interval_blocks
    }

    /// The pip's samples in block `tick` (from the block's first frame on), empty while silent.
    /// No allocation: a slice of the wave built at start.
    #[inline]
    pub fn block_slice(&self, tick: u64) -> &[f32] {
        let phase = tick % self.interval_blocks;
        let start = phase.saturating_mul(self.block_frames as u64);
        if start >= self.samples.len() as u64 {
            return &[];
        }
        let start = start as usize;
        let end = (start + self.block_frames).min(self.samples.len());
        &self.samples[start..end]
    }
}

/// The live on/off switch, shared (an `Arc`) by the engine, the level controls and `/api/state`.
/// ON by default. `legs` = how many listener legs the matrix has (0 = no pip anywhere).
#[derive(Debug, Clone)]
pub struct PipSwitch {
    on: Arc<AtomicBool>,
    legs: usize,
}

impl Default for PipSwitch {
    fn default() -> Self {
        PipSwitch {
            on: Arc::new(AtomicBool::new(true)),
            legs: 0,
        }
    }
}

impl PipSwitch {
    /// The real-time read: one relaxed load.
    #[inline]
    pub fn is_on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    /// Turn it on or off; returns the value before.
    pub fn set(&self, on: bool) -> bool {
        self.on.swap(on, Ordering::Relaxed)
    }

    /// How many listener legs get the pip.
    pub fn legs(&self) -> usize {
        self.legs
    }

    /// Record the listener count (at load, before the matrix is shared).
    pub fn set_legs(&mut self, legs: usize) {
        self.legs = legs;
    }

    /// What `/api/state` and the level controls show.
    pub fn state(&self) -> PipState {
        PipState {
            enabled: self.is_on(),
            interval_s: PIP_INTERVAL_S,
            legs: self.legs,
        }
    }
}

/// The pip as `/api/state` (`pip`) and `GET /api/pip` show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PipState {
    pub enabled: bool,
    pub interval_s: u32,
    /// The listener legs that get it (the cambox returns + the phones).
    pub legs: usize,
}

/// Serialized as its [`PipState`], read when serde runs: the hub-mix thread only clones the `Arc`.
impl Serialize for PipSwitch {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.state().serialize(serializer)
    }
}
