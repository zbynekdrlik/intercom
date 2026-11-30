//! The privacy gate (intercom#55, design amendment 3): real mic audio goes to a hub ONLY while that
//! hub proves itself with a steady, valid return stream for this camera.
//!
//! One [`ReturnGate`] per configured hub, pure (the caller passes the time):
//! - it opens at [`OPEN_PACKETS`] valid return packets within [`OPEN_WINDOW`];
//! - it closes when [`CLOSE_AFTER`] pass without one, when the hub's address changes and when an
//!   audio run starts. Then it has to open from zero again.
//!
//! **Why closed means no audio, by construction.** Mic samples enter this module in a [`MicAudio`]
//! and its samples are private here. The only way out is [`ReturnGate::payload`], which hands out a
//! [`Payload`]. With the gate closed, that payload holds a frame count and no reference to any mic
//! buffer, so its zeros are written from nothing. The sender builds packets from a `Payload` only:
//!
//! ```compile_fail,E0616
//! let mic = intercom_cambox::gate::MicAudio::new(&[1, 2, 3]);
//! let _leak = mic.samples; // private: only an open gate reads it
//! ```
//!
//! The zero packets keep a camera reachable: a hub sends a camera's return stream to the address it
//! last heard that camera from. After an address change it has to hear the camera first. The zeros
//! teach it the new address without carrying any speech.
//!
//! **This is not authentication.** A device that has the hub's address AND sends a valid VBAN
//! stream with this camera's name passes the gate.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Valid return packets that open the gate (about 43 ms of a hub's 187.5 packets/s).
pub const OPEN_PACKETS: usize = 8;
/// They must all have arrived within this time.
pub const OPEN_WINDOW: Duration = Duration::from_secs(1);
/// The gate closes when this long passes without a valid packet.
pub const CLOSE_AFTER: Duration = Duration::from_secs(2);

/// The most frames one mic packet holds.
pub const MIC_PACKET_FRAMES: usize = 128;

/// The limiter's look-ahead: the first frames it puts out are older than the block that went in.
/// After the gate opened they are sent as zeros, so nothing captured for an earlier block leaves.
pub const STALE_HEAD_FRAMES: usize = crate::limiter::LOOKAHEAD_FRAMES_48K;

/// The arrival times kept at most. A hub sends 187.5 packets/s; only a flood reaches this.
const MAX_RECENT: usize = 1024;

/// One mic packet's samples (mono), readable only through an open gate. Deliberately not `Debug`
/// or `Clone`.
pub struct MicAudio {
    samples: [i16; MIC_PACKET_FRAMES],
    frames: usize,
}

impl MicAudio {
    /// Take at most [`MIC_PACKET_FRAMES`] samples.
    pub fn new(samples: &[i16]) -> Self {
        let frames = samples.len().min(MIC_PACKET_FRAMES);
        let mut own = [0i16; MIC_PACKET_FRAMES];
        own[..frames].copy_from_slice(&samples[..frames]);
        MicAudio {
            samples: own,
            frames,
        }
    }
}

/// What a mic packet carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadKind {
    Audio,
    Zeros,
}

enum Content<'a> {
    /// Mic samples, the first `silent_head` of them sent as zeros.
    Audio {
        samples: &'a [i16],
        silent_head: usize,
    },
    /// No samples at all: only how many zero frames to write.
    Zeros { frames: usize },
}

/// The one thing a mic packet can be built from, made by [`ReturnGate::payload`] only.
pub struct Payload<'a>(Content<'a>);

impl Payload<'_> {
    pub fn kind(&self) -> PayloadKind {
        match self.0 {
            Content::Audio { .. } => PayloadKind::Audio,
            Content::Zeros { .. } => PayloadKind::Zeros,
        }
    }

    pub fn frames(&self) -> usize {
        match self.0 {
            Content::Audio { samples, .. } => samples.len(),
            Content::Zeros { frames } => frames,
        }
    }

    /// Append the payload as little-endian PCM16, every mono sample in both channels.
    pub fn write_stereo(&self, packet: &mut Vec<u8>) {
        match self.0 {
            Content::Audio {
                samples,
                silent_head,
            } => {
                for (i, &sample) in samples.iter().enumerate() {
                    let sample = if i < silent_head { 0 } else { sample };
                    let [lo, hi] = sample.to_le_bytes();
                    packet.extend_from_slice(&[lo, hi, lo, hi]);
                }
            }
            Content::Zeros { frames } => packet.resize(packet.len() + frames * 4, 0),
        }
    }
}

/// Whether the gate lets real audio through, and why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateState {
    Open,
    /// No valid return packet in the last second.
    ClosedNoReturn,
    /// Valid packets arrive, but not yet enough of them.
    ClosedTooFew,
    /// The hub's address changed, and no valid packet came from the new one yet.
    ClosedAddressChanged,
}

/// A packet whose frame counter repeats or goes back: it never counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CounterNotForward;

/// One hub's gate.
#[derive(Debug, Default)]
pub struct ReturnGate {
    /// When the valid packets of the last [`OPEN_WINDOW`] arrived, the oldest first.
    recent: VecDeque<Instant>,
    last_valid: Option<Instant>,
    /// The last valid packet's frame counter, forgotten after [`CLOSE_AFTER`] without one.
    last_counter: Option<u32>,
    open: bool,
    /// Frames still to be sent as zeros since the gate opened ([`STALE_HEAD_FRAMES`]).
    stale_head: usize,
    address_changed: bool,
}

impl ReturnGate {
    /// Close the gate and forget every packet (an audio run starts).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// The hub has another address now: close, and say so until it proves itself there.
    pub fn address_changed(&mut self) {
        self.reset();
        self.address_changed = true;
    }

    /// A return packet with the right source, name and format arrived. `Ok` = it counts; the value
    /// is how many packets its counter skipped.
    pub fn valid_packet(&mut self, counter: u32, now: Instant) -> Result<u32, CounterNotForward> {
        self.advance(now);
        let skipped = match self.last_counter {
            Some(last) => {
                let step = counter.wrapping_sub(last);
                if step == 0 || step > u32::MAX / 2 {
                    return Err(CounterNotForward);
                }
                step - 1
            }
            None => 0,
        };
        self.last_counter = Some(counter);
        self.last_valid = Some(now);
        self.address_changed = false;
        if self.recent.len() == MAX_RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(now);
        if !self.open && self.recent.len() >= OPEN_PACKETS {
            self.open = true;
            self.stale_head = STALE_HEAD_FRAMES;
        }
        Ok(skipped)
    }

    /// What may be sent to this hub for `mic` now: its audio through an open gate, else as many
    /// zero frames.
    pub fn payload<'a>(&mut self, mic: &'a MicAudio, now: Instant) -> Payload<'a> {
        self.advance(now);
        if !self.open {
            return Payload(Content::Zeros { frames: mic.frames });
        }
        let silent_head = self.stale_head.min(mic.frames);
        self.stale_head -= silent_head;
        Payload(Content::Audio {
            samples: &mic.samples[..mic.frames],
            silent_head,
        })
    }

    pub fn state(&mut self, now: Instant) -> GateState {
        self.advance(now);
        if self.open {
            GateState::Open
        } else if !self.recent.is_empty() {
            GateState::ClosedTooFew
        } else if self.address_changed {
            GateState::ClosedAddressChanged
        } else {
            GateState::ClosedNoReturn
        }
    }

    /// The valid packets of the last second.
    pub fn valid_last_second(&mut self, now: Instant) -> usize {
        self.advance(now);
        self.recent.len()
    }

    /// How long ago the last valid packet arrived.
    pub fn last_valid_age(&self, now: Instant) -> Option<Duration> {
        self.last_valid.map(|t| now.saturating_duration_since(t))
    }

    /// Let time pass: drop what left the window, and close at the [`CLOSE_AFTER`] edge.
    fn advance(&mut self, now: Instant) {
        let left = |t: &Instant| now.saturating_duration_since(*t) > OPEN_WINDOW;
        while self.recent.front().is_some_and(left) {
            self.recent.pop_front();
        }
        if self
            .last_valid_age(now)
            .is_some_and(|age| age >= CLOSE_AFTER)
        {
            self.open = false;
            self.last_counter = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOUD: [i16; MIC_PACKET_FRAMES] = [i16::MAX; MIC_PACKET_FRAMES];

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The bytes the gate lets out for a loud mic packet at `now`.
    fn bytes(gate: &mut ReturnGate, now: Instant) -> (PayloadKind, Vec<u8>) {
        let mic = MicAudio::new(&LOUD);
        let payload = gate.payload(&mic, now);
        assert_eq!(payload.frames(), MIC_PACKET_FRAMES);
        let mut out = Vec::new();
        payload.write_stereo(&mut out);
        assert_eq!(out.len(), MIC_PACKET_FRAMES * 4);
        (payload.kind(), out)
    }

    fn assert_zeros(gate: &mut ReturnGate, now: Instant) {
        let (kind, out) = bytes(gate, now);
        assert_eq!(kind, PayloadKind::Zeros);
        assert!(
            out.iter().all(|&b| b == 0),
            "a closed gate sends zeros only"
        );
    }

    /// A gate opened by the packets 0..8 at `t0`, 5 ms apart: the last one at `t0 + 35 ms`.
    fn opened(t0: Instant) -> (ReturnGate, Instant) {
        let mut gate = ReturnGate::default();
        for n in 0..8 {
            assert_eq!(gate.valid_packet(n, t0 + ms(5 * u64::from(n))), Ok(0));
        }
        let last = t0 + ms(35);
        assert_eq!(gate.state(last), GateState::Open);
        (gate, last)
    }

    #[test]
    fn without_return_audio_a_loud_mic_gives_zeros_only() {
        let t0 = Instant::now();
        let mut gate = ReturnGate::default();
        for n in 0..1000 {
            assert_zeros(&mut gate, t0 + ms(3 * n));
        }
        assert_eq!(gate.state(t0 + ms(3000)), GateState::ClosedNoReturn);
    }

    #[test]
    fn the_seventh_packet_does_not_open_and_the_eighth_does() {
        let t0 = Instant::now();
        let mut gate = ReturnGate::default();
        for n in 0..7 {
            gate.valid_packet(n, t0).unwrap();
            assert_eq!(gate.state(t0), GateState::ClosedTooFew);
            assert_zeros(&mut gate, t0);
        }
        gate.valid_packet(7, t0).unwrap();
        assert_eq!(gate.state(t0), GateState::Open);
        let (kind, out) = bytes(&mut gate, t0);
        assert_eq!(kind, PayloadKind::Audio);
        // What the limiter held from before the gate opened goes out as zeros, once.
        let head = STALE_HEAD_FRAMES * 4;
        assert!(out[..head].iter().all(|&b| b == 0));
        assert!(out[head..].chunks(2).all(|s| s == i16::MAX.to_le_bytes()));
        let (_, next) = bytes(&mut gate, t0);
        assert!(next.chunks(2).all(|s| s == i16::MAX.to_le_bytes()));
    }

    #[test]
    fn eight_packets_open_it_at_exactly_one_second_and_not_later() {
        for (last, state) in [
            (ms(1000), GateState::Open),
            (ms(1000) + Duration::from_micros(1), GateState::ClosedTooFew),
        ] {
            let t0 = Instant::now();
            let mut gate = ReturnGate::default();
            for n in 0..7 {
                gate.valid_packet(n, t0).unwrap();
            }
            gate.valid_packet(7, t0 + last).unwrap();
            assert_eq!(gate.state(t0 + last), state);
        }
    }

    #[test]
    fn packets_too_slow_for_the_threshold_never_open_it() {
        let t0 = Instant::now();
        let mut gate = ReturnGate::default();
        for n in 0..100 {
            let now = t0 + ms(150 * u64::from(n));
            gate.valid_packet(n, now).unwrap();
            assert_eq!(gate.state(now), GateState::ClosedTooFew);
            assert_zeros(&mut gate, now);
        }
    }

    #[test]
    fn it_closes_exactly_two_seconds_after_the_last_valid_packet() {
        let (mut gate, last) = opened(Instant::now());
        let edge = last + CLOSE_AFTER;
        assert_eq!(
            bytes(&mut gate, edge - Duration::from_micros(1)).0,
            PayloadKind::Audio
        );
        assert_zeros(&mut gate, edge);
        assert_eq!(gate.state(edge), GateState::ClosedNoReturn);
        // It opens from zero again.
        for n in 100..107 {
            gate.valid_packet(n, edge).unwrap();
            assert_zeros(&mut gate, edge);
        }
        gate.valid_packet(107, edge).unwrap();
        assert_eq!(bytes(&mut gate, edge).0, PayloadKind::Audio);
    }

    #[test]
    fn a_changed_address_closes_it_at_once() {
        let (mut gate, now) = opened(Instant::now());
        gate.address_changed();
        assert_eq!(gate.state(now), GateState::ClosedAddressChanged);
        assert_zeros(&mut gate, now);
        // Any counter is fine from the new address, but it takes all eight packets.
        for n in 0..7 {
            gate.valid_packet(n, now).unwrap();
            assert_eq!(gate.state(now), GateState::ClosedTooFew);
        }
        gate.valid_packet(7, now).unwrap();
        assert_eq!(gate.state(now), GateState::Open);
    }

    #[test]
    fn a_repeated_or_backward_counter_neither_opens_it_nor_keeps_it_open() {
        let t0 = Instant::now();
        let mut gate = ReturnGate::default();
        gate.valid_packet(10, t0).unwrap();
        for counter in [10, 9, 0, 10u32.wrapping_sub(1000)] {
            for _ in 0..20 {
                assert_eq!(gate.valid_packet(counter, t0), Err(CounterNotForward));
            }
        }
        assert_eq!(gate.state(t0), GateState::ClosedTooFew);

        let (mut gate, last) = opened(t0);
        assert!(gate.valid_packet(7, last + ms(1999)).is_err());
        assert_zeros(&mut gate, last + CLOSE_AFTER);
    }

    #[test]
    fn the_counter_may_wrap_and_skip_and_any_value_starts_a_new_run_after_two_seconds() {
        let t0 = Instant::now();
        let mut gate = ReturnGate::default();
        assert_eq!(gate.valid_packet(u32::MAX, t0), Ok(0));
        assert_eq!(gate.valid_packet(0, t0), Ok(0), "wrapped");
        assert_eq!(gate.valid_packet(5, t0), Ok(4), "four were lost");
        // A restarted hub counts from 0: refused until 2 s passed without a valid packet.
        let edge = t0 + CLOSE_AFTER;
        assert!(gate
            .valid_packet(0, edge - Duration::from_micros(1))
            .is_err());
        assert_eq!(gate.valid_packet(0, edge), Ok(0));
    }

    #[test]
    fn nothing_from_before_the_gate_opened_is_ever_sent() {
        let t0 = Instant::now();
        let mut gate = ReturnGate::default();
        // A different value before and after the opening.
        let before = MicAudio::new(&[111; MIC_PACKET_FRAMES]);
        for _ in 0..50 {
            assert_eq!(gate.payload(&before, t0).kind(), PayloadKind::Zeros);
        }
        for n in 0..8 {
            gate.valid_packet(n, t0).unwrap();
        }
        let after = MicAudio::new(&[222; MIC_PACKET_FRAMES]);
        let mut out = Vec::new();
        gate.payload(&after, t0).write_stereo(&mut out);
        let values: Vec<i16> = out
            .chunks(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        assert!(values.iter().all(|&v| v == 0 || v == 222), "{values:?}");
    }

    #[test]
    fn short_and_long_mic_blocks_keep_their_size_up_to_one_packet() {
        let t0 = Instant::now();
        let mut gate = ReturnGate::default();
        for (given, frames) in [(0, 0), (10, 10), (128, 128), (300, 128)] {
            let mic = MicAudio::new(&vec![1; given]);
            assert_eq!(gate.payload(&mic, t0).frames(), frames);
        }
        // Short packets share the silent head between them.
        let (mut gate, now) = opened(t0);
        let mic = MicAudio::new(&[5; 16]);
        let sent: Vec<u8> = (0..2)
            .flat_map(|_| {
                let mut out = Vec::new();
                gate.payload(&mic, now).write_stereo(&mut out);
                out
            })
            .collect();
        let zeros = sent.chunks(4).filter(|frame| frame == &[0; 4]).count();
        assert_eq!(zeros, STALE_HEAD_FRAMES);
    }

    #[test]
    fn a_flood_of_valid_packets_stays_bounded() {
        let t0 = Instant::now();
        let mut gate = ReturnGate::default();
        for n in 0..10_000 {
            gate.valid_packet(n, t0).unwrap();
        }
        assert_eq!(gate.valid_last_second(t0), MAX_RECENT);
        assert_eq!(gate.valid_last_second(t0 + ms(1001)), 0);
    }
}
