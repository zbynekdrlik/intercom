//! The phones' codec (issue 1345, 25.9.2026; the in-hub WebRTC leg since intercom#42): Opus
//! 48 kHz mono 20 ms with in-band FEC. (The G.711 PCMU option went with the Janus leg in 1.9.43.)
//!
//! [`TxEncoder`] turns exactly one 20 ms frame of 48 kHz mono (one [`FRAME_48K`] pop of the paced
//! ring) into one RTP payload. [`RxDecoder`] turns each received payload back into 48 kHz mono and
//! conceals a short loss, using the sequence-gap plan from [`crate::phone_pacing::rx_gap`]:
//!
//! - the frame right before the packet is rebuilt from the packet's in-band FEC;
//! - earlier missing frames (up to [`MAX_CONCEAL_FRAMES`]) use the decoder's packet-loss
//!   concealment;
//! - duplicates and late packets are dropped.
//!
//! libopus comes from the `opus` crate, whose `opusic-sys` builds the bundled libopus source with
//! cmake. No system libopus is needed at build time or at run time.

use anyhow::{bail, Context, Result};

use crate::phone_pacing::{rx_gap, RxGap, FRAME_48K, MAX_CONCEAL_FRAMES};

/// The Opus sample rate: the hub's own rate, so nothing is resampled on this leg.
pub const OPUS_SAMPLE_RATE: u32 = 48_000;
/// The Opus bitrate: wideband-to-fullband speech with enough room for the in-band FEC copy.
pub const OPUS_BITRATE_BPS: i32 = 32_000;
/// The packet loss the encoder plans for. In-band FEC is only produced when this is above zero.
pub const OPUS_EXPECTED_LOSS_PERC: i32 = 10;
/// The largest Opus packet (RFC 6716: 1275 bytes for one frame).
pub const OPUS_MAX_PACKET: usize = 1275;
/// The largest Opus frame a decode can return: 120 ms at 48 kHz.
const OPUS_MAX_FRAME: usize = 5760;

/// One Opus payload per 20 ms frame: 48 kHz mono, VoIP mode, in-band FEC on.
pub struct TxEncoder {
    enc: Box<opus::Encoder>,
}

impl TxEncoder {
    /// An Opus encoder configured for the phones' leg.
    pub fn new() -> Result<Self> {
        let mut enc = opus::Encoder::new(
            OPUS_SAMPLE_RATE,
            opus::Channels::Mono,
            opus::Application::Voip,
        )
        .context("opus encoder create")?;
        enc.set_bitrate(opus::Bitrate::Bits(OPUS_BITRATE_BPS))
            .context("opus set bitrate")?;
        enc.set_inband_fec(true).context("opus enable FEC")?;
        enc.set_packet_loss_perc(OPUS_EXPECTED_LOSS_PERC)
            .context("opus set expected loss")?;
        Ok(TxEncoder { enc: Box::new(enc) })
    }

    /// Encode exactly one 20 ms frame ([`FRAME_48K`] samples of 48 kHz mono).
    pub fn encode(&mut self, frame: &[i16]) -> Result<Vec<u8>> {
        let mut out = vec![0u8; OPUS_MAX_PACKET];
        let n = self.encode_into(frame, &mut out)?;
        out.truncate(n);
        Ok(out)
    }

    /// [`TxEncoder::encode`] into a caller's buffer (intercom#42: the phones-room thread encodes one
    /// packet per phone every 20 ms into fixed buffers of [`OPUS_MAX_PACKET`] bytes). Returns the
    /// payload length.
    pub fn encode_into(&mut self, frame: &[i16], out: &mut [u8]) -> Result<usize> {
        if frame.len() != FRAME_48K {
            bail!(
                "phone encoder takes one 20 ms frame ({FRAME_48K} samples), got {}",
                frame.len()
            );
        }
        self.enc.encode(frame, out).context("opus encode")
    }

    /// Start from a clean state.
    pub fn reset(&mut self) -> Result<()> {
        self.enc.reset_state().context("opus encoder reset")
    }
}

/// One received payload, decoded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RxDecoded {
    /// 48 kHz mono samples: the concealed frames (if any) followed by the packet's own audio.
    /// Empty for a dropped duplicate or late packet, and for one that carries no audio.
    pub samples: Vec<i16>,
    /// Frames rebuilt by FEC or PLC because packets before this one were lost.
    pub concealed_frames: u32,
}

/// The receive side of a phone: Opus payload -> 48 kHz mono, with loss concealment.
pub struct RxDecoder {
    dec: Box<opus::Decoder>,
    last_seq: Option<u16>,
    last_ssrc: Option<u32>,
}

impl RxDecoder {
    /// An Opus decoder (48 kHz mono).
    pub fn new() -> Result<Self> {
        Ok(RxDecoder {
            dec: Box::new(
                opus::Decoder::new(OPUS_SAMPLE_RATE, opus::Channels::Mono)
                    .context("opus decoder create")?,
            ),
            last_seq: None,
            last_ssrc: None,
        })
    }

    /// Start from a clean state.
    pub fn reset(&mut self) -> Result<()> {
        self.last_seq = None;
        self.last_ssrc = None;
        self.dec.reset_state().context("opus decoder reset")
    }

    /// Note the SSRC of the packet about to be decoded. A new SSRC is a new sender with its own
    /// sequence numbers, so the sequence plan and the codec state start over.
    pub fn observe_ssrc(&mut self, ssrc: u32) {
        if self.last_ssrc != Some(ssrc) {
            if self.last_ssrc.is_some() {
                self.last_seq = None;
                if let Err(e) = self.dec.reset_state() {
                    tracing::warn!(error = %e, "phone: decoder reset on a new SSRC failed");
                }
            }
            self.last_ssrc = Some(ssrc);
        }
    }

    /// Decode the payload of the RTP packet with sequence number `seq`.
    pub fn decode(&mut self, seq: u16, payload: &[u8]) -> Result<RxDecoded> {
        let gap = rx_gap(self.last_seq, seq);
        if gap == RxGap::Stale {
            return Ok(RxDecoded::default());
        }
        self.last_seq = Some(seq);
        let lost = match gap {
            RxGap::Lost(n) => n.min(MAX_CONCEAL_FRAMES),
            _ => 0,
        };
        let mut samples = Vec::with_capacity(FRAME_48K * (lost as usize + 1));
        let mut frame = vec![0i16; FRAME_48K];
        // A packet with no audio (padding, intercom#149) uses up its number and nothing else. It
        // has no FEC either, so every frame lost before it is concealed.
        let has_audio = !payload.is_empty();
        let by_plc = if has_audio {
            lost.saturating_sub(1)
        } else {
            lost
        };
        // Frames lost before the one right ahead of this packet: packet-loss concealment.
        for _ in 0..by_plc {
            let n = self
                .dec
                .decode(&[], &mut frame, false)
                .context("opus PLC")?;
            samples.extend_from_slice(&frame[..n]);
        }
        if !has_audio {
            return Ok(RxDecoded {
                samples,
                concealed_frames: u32::from(lost),
            });
        }
        // The frame right before this packet: rebuilt from this packet's in-band FEC.
        if lost > 0 {
            let n = self
                .dec
                .decode(payload, &mut frame, true)
                .context("opus FEC")?;
            samples.extend_from_slice(&frame[..n]);
        }
        let mut own = vec![0i16; OPUS_MAX_FRAME];
        let n = self
            .dec
            .decode(payload, &mut own, false)
            .context("opus decode")?;
        samples.extend_from_slice(&own[..n]);
        Ok(RxDecoded {
            samples,
            concealed_frames: u32::from(lost),
        })
    }
}
