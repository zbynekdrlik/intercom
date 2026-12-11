//! The two packet formats, both unchanged on the wire: the mic packet camera-box's in-program
//! intercom builds (`src/intercom.rs`, MIT, dev `d15f3275e5`) and the hub's return packet.

use intercom_vban::{
    is_text_packet, VbanCodec, VbanHeader, VbanText, VBAN_HEADER_SIZE, VBAN_MAGIC,
    VBAN_STREAM_NAME_SIZE, VBAN_TEXT_MUTE,
};

use crate::gate::Payload;

pub const SAMPLE_RATE: u32 = 48_000;

/// Frames in one return packet: the hub's block.
pub const RETURN_FRAMES: usize = 256;
/// A return packet's samples, interleaved stereo.
pub const RETURN_SAMPLES: usize = RETURN_FRAMES * 2;
const RETURN_LEN: usize = VBAN_HEADER_SIZE + RETURN_SAMPLES * 2;

/// [`SAMPLE_RATE`]'s index in the VBAN header.
const RATE_INDEX_48K: u8 = 3;

/// A stream name as the header carries it, padded with NULs.
pub type NameField = [u8; VBAN_STREAM_NAME_SIZE];

pub fn name_field(name: &str) -> NameField {
    let mut field = [0u8; VBAN_STREAM_NAME_SIZE];
    let len = name.len().min(VBAN_STREAM_NAME_SIZE - 1);
    field[..len].copy_from_slice(&name.as_bytes()[..len]);
    field
}

/// Build one mic packet: 48 kHz, stereo, PCM16. It takes only a [`Payload`], which just the gate
/// makes.
pub fn mic_packet(name: &NameField, counter: u32, payload: &Payload<'_>) -> Vec<u8> {
    let header = VbanHeader {
        sample_rate_index: RATE_INDEX_48K,
        samples_per_frame: 0, // `encode` writes the packet's own
        channels: 1,          // stereo, stored as n - 1
        codec: VbanCodec::Pcm16 as u8,
        stream_name: *name,
        frame_counter: counter,
    };
    let mut packet = Vec::with_capacity(VBAN_HEADER_SIZE + payload.frames() * 4);
    packet.extend_from_slice(&header.encode(payload.frames()));
    payload.write_stereo(&mut packet);
    packet
}

/// The command id of the hub's mute command (intercom#80: a VBAN TEXT `mute`) for the stream
/// `name` (its frame counter), else `None`: not a TEXT packet, another stream name or another
/// body. The sender's address is the caller's check. Every return audio packet passes here on the
/// real-time `vban-rx` thread inside the `HubLink` lock, so an audio packet is turned away by
/// two header bytes, never by a decode that allocates its error.
pub fn mute_command(data: &[u8], name: &NameField) -> Option<u32> {
    if !is_text_packet(data) {
        return None;
    }
    let text = VbanText::decode(data).ok()?;
    (text.stream_name == *name && text.body == VBAN_TEXT_MUTE).then_some(text.frame_counter)
}

/// Why a packet is not a return packet of this camera's stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reject {
    NotVban,
    NotAudio,
    StreamName,
    SampleRate,
    Codec,
    Channels,
    Frames,
    Length,
    /// A repeated or backward frame counter (the gate's rule; the format itself is fine).
    Counter,
}

impl Reject {
    pub fn key(self) -> &'static str {
        match self {
            Reject::NotVban => "not_vban",
            Reject::NotAudio => "not_audio",
            Reject::StreamName => "stream_name",
            Reject::SampleRate => "sample_rate",
            Reject::Codec => "codec",
            Reject::Channels => "channels",
            Reject::Frames => "frames",
            Reject::Length => "length",
            Reject::Counter => "counter",
        }
    }
}

/// A return packet in exactly the hub's format.
#[derive(Debug, PartialEq, Eq)]
pub struct ReturnPacket {
    pub counter: u32,
    pub samples: [i16; RETURN_SAMPLES],
}

/// Whether the datagram carries this stream name, whatever else is wrong with it.
pub fn has_name(data: &[u8], name: &NameField) -> bool {
    data.len() >= VBAN_HEADER_SIZE && data[..4] == *VBAN_MAGIC && data[8..24] == name[..]
}

/// Read a datagram as a return packet of the stream `name`.
pub fn parse_return(data: &[u8], name: &NameField) -> Result<ReturnPacket, Reject> {
    if data.len() < VBAN_HEADER_SIZE || data[..4] != *VBAN_MAGIC {
        return Err(Reject::NotVban);
    }
    let header = VbanHeader::decode(data).map_err(|_| Reject::NotAudio)?;
    if header.stream_name != *name {
        return Err(Reject::StreamName);
    }
    if header.sample_rate_index != RATE_INDEX_48K {
        return Err(Reject::SampleRate);
    }
    if header.codec != VbanCodec::Pcm16 as u8 {
        return Err(Reject::Codec);
    }
    if header.num_channels() != 2 {
        return Err(Reject::Channels);
    }
    if header.num_samples() != RETURN_FRAMES {
        return Err(Reject::Frames);
    }
    if data.len() != RETURN_LEN {
        return Err(Reject::Length);
    }
    let mut samples = [0i16; RETURN_SAMPLES];
    let (pairs, _) = data[VBAN_HEADER_SIZE..].as_chunks::<2>();
    for (sample, pair) in samples.iter_mut().zip(pairs) {
        *sample = i16::from_le_bytes(*pair);
    }
    Ok(ReturnPacket {
        counter: header.frame_counter,
        samples,
    })
}

/// A hub's return packet, for tests and the fake service: every sample has the value `sample`.
pub fn return_packet(name: &str, counter: u32, sample: i16) -> Vec<u8> {
    return_packet_of(name, counter, &[sample; RETURN_SAMPLES])
}

/// [`return_packet`] with its own interleaved stereo samples.
pub fn return_packet_of(name: &str, counter: u32, samples: &[i16; RETURN_SAMPLES]) -> Vec<u8> {
    let header = VbanHeader {
        sample_rate_index: RATE_INDEX_48K,
        samples_per_frame: 0,
        channels: 1,
        codec: VbanCodec::Pcm16 as u8,
        stream_name: name_field(name),
        frame_counter: counter,
    };
    let mut packet = header.encode(RETURN_FRAMES).to_vec();
    packet.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    packet
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::{MicAudio, PayloadKind, ReturnGate, STALE_HEAD_FRAMES};
    use std::time::Instant;

    /// The packet builder of camera-box `src/intercom.rs`, copied literally.
    fn in_program_packet(stream_name: &str, frame_counter: u32, chunk: &[i16]) -> Vec<u8> {
        let stream_name_bytes: [u8; 16] = {
            let mut buf = [0u8; 16];
            let name = stream_name.as_bytes();
            let len = name.len().min(16);
            buf[..len].copy_from_slice(&name[..len]);
            buf
        };
        let stereo_data: Vec<i16> = chunk.iter().flat_map(|&s| [s, s]).collect();
        let samples_per_frame = chunk.len();
        let mut packet = vec![0u8; VBAN_HEADER_SIZE + stereo_data.len() * 2];

        packet[0..4].copy_from_slice(b"VBAN");
        packet[4] = 3; // 48kHz
        packet[5] = (samples_per_frame.saturating_sub(1) & 0xFF) as u8;
        packet[6] = 1; // 2 channels - 1
        packet[7] = 0x01; // PCM16
        packet[8..24].copy_from_slice(&stream_name_bytes);
        packet[24..28].copy_from_slice(&frame_counter.to_le_bytes());

        for (i, &sample) in stereo_data.iter().enumerate() {
            let bytes = sample.to_le_bytes();
            packet[VBAN_HEADER_SIZE + i * 2] = bytes[0];
            packet[VBAN_HEADER_SIZE + i * 2 + 1] = bytes[1];
        }
        packet
    }

    /// A gate that is open and past its silent head.
    fn open_gate(now: Instant) -> ReturnGate {
        let mut gate = ReturnGate::default();
        for n in 0..8 {
            gate.valid_packet(n, now).unwrap();
        }
        gate.payload(&MicAudio::new(&[0; STALE_HEAD_FRAMES]), now);
        gate
    }

    #[test]
    fn the_mic_packet_is_byte_identical_to_the_in_program_one() {
        let now = Instant::now();
        let mut gate = open_gate(now);
        let full: Vec<i16> = (0..128).map(|i| (i * 517 - 32_768) as i16).collect();
        for (name, counter, chunk) in [
            ("cam1", 0, &full[..]),
            ("cam7", 0xDEAD_BEEF, &full[..]),
            ("fifteen-chars-x", u32::MAX, &full[..]),
            ("cam5", 7, &full[..33]),
        ] {
            let mic = MicAudio::new(chunk);
            let payload = gate.payload(&mic, now);
            assert_eq!(payload.kind(), PayloadKind::Audio);
            assert_eq!(
                mic_packet(&name_field(name), counter, &payload),
                in_program_packet(name, counter, chunk)
            );
        }
    }

    #[test]
    fn the_mic_packet_matches_its_golden_bytes() {
        let now = Instant::now();
        let mut gate = open_gate(now);
        let mut samples = [0i16; 128];
        samples[..3].copy_from_slice(&[1, -2, 0x1234]);
        let mic = MicAudio::new(&samples);
        let packet = mic_packet(&name_field("cam7"), 0x0403_0201, &gate.payload(&mic, now));
        let golden: [u8; 40] = [
            b'V', b'B', b'A', b'N', 3, 127, 1, 1, // 48 kHz, 128 frames, stereo, PCM16
            b'c', b'a', b'm', b'7', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // name
            1, 2, 3, 4, // counter
            1, 0, 1, 0, 0xFE, 0xFF, 0xFE, 0xFF, 0x34, 0x12, 0x34, 0x12, // three frames
        ];
        assert_eq!(packet[..40], golden);
        assert_eq!(packet.len(), 28 + 512);
        assert!(packet[40..].iter().all(|&b| b == 0));
    }

    #[test]
    fn a_closed_gates_packet_differs_only_in_its_samples() {
        let now = Instant::now();
        let mic = MicAudio::new(&[i16::MIN; 128]);
        let zeros = mic_packet(
            &name_field("cam7"),
            9,
            &ReturnGate::default().payload(&mic, now),
        );
        assert_eq!(zeros, in_program_packet("cam7", 9, &[0; 128]));
        assert!(zeros[VBAN_HEADER_SIZE..].iter().all(|&b| b == 0));
    }

    #[test]
    fn a_hubs_return_packet_is_read() {
        let mut samples = [0i16; RETURN_SAMPLES];
        samples[..4].copy_from_slice(&[1, -2, i16::MAX, i16::MIN]);
        let data = return_packet_of("cam7", 42, &samples);
        assert_eq!(data.len(), 1052, "as seen on the wire on 30.11.2026");
        let packet = parse_return(&data, &name_field("cam7")).unwrap();
        assert_eq!((packet.counter, packet.samples), (42, samples));
    }

    #[test]
    fn every_other_format_is_rejected_with_its_reason() {
        let change = |at: usize, value: u8| {
            let mut data = return_packet("cam7", 1, 5);
            data[at] = value;
            data
        };
        let good = return_packet("cam7", 1, 5);
        let longer: Vec<u8> = good.iter().copied().chain([0]).collect();
        for (data, reason) in [
            (good[..27].to_vec(), Reject::NotVban),
            (change(0, b'X'), Reject::NotVban),
            (change(4, 0x20 | 3), Reject::NotAudio),
            (return_packet("cam6", 1, 5), Reject::StreamName),
            (return_packet("cam77", 1, 5), Reject::StreamName),
            (change(23, 1), Reject::StreamName), // hidden behind the name's NUL
            (change(4, 4), Reject::SampleRate),
            (change(7, 4), Reject::Codec),
            (change(6, 0), Reject::Channels),
            (change(5, 127), Reject::Frames),
            (good[..1051].to_vec(), Reject::Length),
            (longer, Reject::Length),
        ] {
            assert_eq!(parse_return(&data, &name_field("cam7")), Err(reason));
        }
    }

    /// intercom#80: only the hub's TEXT `mute` on our own name is a command; an audio packet, a
    /// short datagram, another name or body never is.
    #[test]
    fn only_a_text_mute_on_our_name_is_a_mute_command_80() {
        let ours = name_field("cam7");
        let mute = |name: &str, body: &str| VbanText::encode(name, 9, body);
        assert_eq!(mute_command(&mute("cam7", "mute"), &ours), Some(9));
        assert_eq!(mute_command(&return_packet("cam7", 9, 1), &ours), None);
        assert_eq!(mute_command(&mute("cam7", "mute")[..20], &ours), None);
        assert_eq!(mute_command(&mute("cam3", "mute"), &ours), None);
        assert_eq!(mute_command(&mute("cam7", "unmute"), &ours), None);
    }
}
