//! VBAN protocol implementation — the shared codec (issue 1345 M1).
//!
//! VBAN (VB-Audio Network) is a simple UDP-based audio streaming protocol.
//! Default port: 6980.
//!
//! This crate is the ONE source of truth for the VBAN wire format across the repo: the
//! camera-box appliance re-exports it verbatim (`src/vban.rs` is now `pub use intercom_vban::*;`,
//! so `src/intercom.rs` and its tests are behaviourally untouched) and the strih-snv intercom hub
//! (`hub`) speaks the identical bytes to the 7 camboxes. Moved out of `src/vban.rs`
//! unchanged (the codec + its unit tests), so the cambox contract stays byte-identical.

use anyhow::{anyhow, Result};

pub mod headset;
pub use headset::{BoxPath, HeadsetReport, HEADSET_FLOOR_DBFS, HEADSET_REPORT_TAG};

/// VBAN magic header bytes
pub const VBAN_MAGIC: &[u8; 4] = b"VBAN";

/// Default VBAN UDP port
pub const VBAN_PORT: u16 = 6980;

/// VBAN header size in bytes
pub const VBAN_HEADER_SIZE: usize = 28;

/// Maximum stream name length (including null terminator)
pub const VBAN_STREAM_NAME_SIZE: usize = 16;

/// VBAN protocol types
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq)]
#[allow(dead_code)]
pub enum VbanProtocol {
    Audio = 0x00,
    Serial = 0x20,
    Text = 0x40,
    Service = 0x60,
}

/// VBAN sample rates (index -> Hz)
pub const SAMPLE_RATES: &[u32] = &[
    6000, 12000, 24000, 48000, 96000, 192000, 384000, // 0-6
    8000, 16000, 32000, 64000, 128000, 256000, 512000, // 7-13
    11025, 22050, 44100, 88200, 176400, 352800, // 14-19
];

/// VBAN audio codec formats
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq)]
#[allow(dead_code)]
pub enum VbanCodec {
    Pcm8 = 0x00,
    Pcm16 = 0x01,
    Pcm24 = 0x02,
    Pcm32 = 0x03,
    Float32 = 0x04,
    Float64 = 0x05,
}

#[allow(dead_code)]
impl VbanCodec {
    /// Get bytes per sample for this codec
    pub fn bytes_per_sample(&self) -> usize {
        match self {
            VbanCodec::Pcm8 => 1,
            VbanCodec::Pcm16 => 2,
            VbanCodec::Pcm24 => 3,
            VbanCodec::Pcm32 => 4,
            VbanCodec::Float32 => 4,
            VbanCodec::Float64 => 8,
        }
    }
}

/// VBAN packet header
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct VbanHeader {
    /// Sample rate index (0-19)
    pub sample_rate_index: u8,
    /// Number of samples per frame (1-256, stored as n-1)
    pub samples_per_frame: u8,
    /// Number of channels (1-256, stored as n-1)
    pub channels: u8,
    /// Data format/codec
    pub codec: u8,
    /// Stream name (up to 16 bytes, null-terminated)
    pub stream_name: [u8; VBAN_STREAM_NAME_SIZE],
    /// Frame counter
    pub frame_counter: u32,
}

#[allow(dead_code)]
impl VbanHeader {
    /// Create a new VBAN header
    pub fn new(
        stream_name: &str,
        sample_rate: u32,
        channels: u8,
        codec: VbanCodec,
    ) -> Result<Self> {
        let sample_rate_index = sample_rate_to_index(sample_rate)
            .ok_or_else(|| anyhow!("Unsupported sample rate: {}", sample_rate))?;

        let mut name_bytes = [0u8; VBAN_STREAM_NAME_SIZE];
        let name_len = stream_name.len().min(VBAN_STREAM_NAME_SIZE - 1);
        name_bytes[..name_len].copy_from_slice(&stream_name.as_bytes()[..name_len]);

        Ok(Self {
            sample_rate_index,
            samples_per_frame: 0, // Will be set per packet
            channels: channels.saturating_sub(1),
            codec: codec as u8,
            stream_name: name_bytes,
            frame_counter: 0,
        })
    }

    /// Get the actual sample rate in Hz
    #[allow(dead_code)]
    pub fn sample_rate(&self) -> u32 {
        let idx = (self.sample_rate_index & 0x1F) as usize;
        if idx < SAMPLE_RATES.len() {
            SAMPLE_RATES[idx]
        } else {
            48000 // Default fallback
        }
    }

    /// The sample rate in Hz, or `None` for a reserved rate index (20..=31). Unlike
    /// [`VbanHeader::sample_rate`] there is no 48 kHz fallback, so a receiver that must honour the
    /// rate (the strih intercom hub, issue 1345) can reject an unknown one instead of mis-playing it.
    pub fn sample_rate_checked(&self) -> Option<u32> {
        SAMPLE_RATES
            .get((self.sample_rate_index & 0x1F) as usize)
            .copied()
    }

    /// Get the actual number of channels
    #[allow(dead_code)]
    pub fn num_channels(&self) -> u8 {
        self.channels.saturating_add(1)
    }

    /// Get the actual samples per frame
    #[allow(dead_code)]
    pub fn num_samples(&self) -> usize {
        (self.samples_per_frame as usize).saturating_add(1)
    }

    /// Encode header to bytes
    pub fn encode(&self, samples_per_frame: usize) -> [u8; VBAN_HEADER_SIZE] {
        let mut buf = [0u8; VBAN_HEADER_SIZE];

        // Magic "VBAN"
        buf[0..4].copy_from_slice(VBAN_MAGIC);

        // Sample rate index (lower 5 bits) + protocol (upper 3 bits)
        buf[4] = self.sample_rate_index & 0x1F; // Audio protocol = 0x00

        // Samples per frame - 1
        buf[5] = (samples_per_frame.saturating_sub(1) & 0xFF) as u8;

        // Channels - 1
        buf[6] = self.channels;

        // Codec/format
        buf[7] = self.codec;

        // Stream name
        buf[8..24].copy_from_slice(&self.stream_name);

        // Frame counter (little-endian)
        buf[24..28].copy_from_slice(&self.frame_counter.to_le_bytes());

        buf
    }

    /// Decode header from bytes
    pub fn decode(data: &[u8]) -> Result<Self> {
        if data.len() < VBAN_HEADER_SIZE {
            return Err(anyhow!("VBAN packet too short: {} bytes", data.len()));
        }

        // Check magic
        if &data[0..4] != VBAN_MAGIC {
            return Err(anyhow!("Invalid VBAN magic"));
        }

        // Check protocol type (upper 3 bits of byte 4)
        let protocol = data[4] & 0xE0;
        if protocol != VbanProtocol::Audio as u8 {
            return Err(anyhow!("Not a VBAN audio packet"));
        }

        let mut stream_name = [0u8; VBAN_STREAM_NAME_SIZE];
        stream_name.copy_from_slice(&data[8..24]);

        Ok(Self {
            sample_rate_index: data[4] & 0x1F,
            samples_per_frame: data[5],
            channels: data[6],
            codec: data[7],
            stream_name,
            frame_counter: u32::from_le_bytes([data[24], data[25], data[26], data[27]]),
        })
    }

    /// Get stream name as string
    pub fn stream_name_str(&self) -> &str {
        name_str(&self.stream_name)
    }
}

/// Convert sample rate to VBAN index
#[allow(dead_code)]
pub fn sample_rate_to_index(rate: u32) -> Option<u8> {
    SAMPLE_RATES
        .iter()
        .position(|&r| r == rate)
        .map(|i| i as u8)
}

/// The format byte of a VBAN TEXT packet whose body is UTF-8 text (the VBAN spec's
/// `VBAN_DATATYPE_BYTE8` + `VBAN_TXT_UTF8`).
pub const VBAN_TEXT_UTF8: u8 = 0x10;

/// The body of the hub's mute command to a camera box (intercom#80). Both sides use this one.
pub const VBAN_TEXT_MUTE: &str = "mute";

/// Whether `data` is a VBAN TEXT packet, judged by its magic and sub-protocol only: a check that
/// never allocates, for a receiver that sees mostly audio packets.
pub fn is_text_packet(data: &[u8]) -> bool {
    data.len() >= VBAN_HEADER_SIZE
        && &data[0..4] == VBAN_MAGIC
        && data[4] & 0xE0 == VbanProtocol::Text as u8
}

/// A header's stream name as a string (up to its first NUL; empty when not UTF-8).
fn name_str(name: &[u8; VBAN_STREAM_NAME_SIZE]) -> &str {
    let end = name
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(VBAN_STREAM_NAME_SIZE);
    std::str::from_utf8(&name[..end]).unwrap_or("")
}

/// The longest TEXT body [`VbanText::decode`] accepts. The intercom's commands are one word
/// (intercom#80: `mute`); anything longer is not ours.
pub const VBAN_TEXT_MAX_BODY: usize = 64;

/// A VBAN TEXT packet (sub-protocol 0x40, intercom#80): the hub's command to a camera box on the
/// camera's own return stream, e.g. body `mute`. The frame counter carries the command id, so the
/// repeats of one command are told from a new one. [`VbanHeader::decode`] still rejects it (not
/// audio), so no audio receiver ever plays it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VbanText {
    pub stream_name: [u8; VBAN_STREAM_NAME_SIZE],
    pub frame_counter: u32,
    pub body: String,
}

impl VbanText {
    /// The packet bytes: the 28-byte header (TEXT protocol, rate index 0, 0 samples, 0 channels,
    /// UTF-8 format, the stream name like [`VbanHeader::new`] truncates it, the counter) + `body`.
    pub fn encode(stream_name: &str, frame_counter: u32, body: &str) -> Vec<u8> {
        let mut packet = Vec::with_capacity(VBAN_HEADER_SIZE + body.len());
        packet.extend_from_slice(VBAN_MAGIC);
        packet.push(VbanProtocol::Text as u8);
        packet.push(0);
        packet.push(0);
        packet.push(VBAN_TEXT_UTF8);
        let mut name = [0u8; VBAN_STREAM_NAME_SIZE];
        let len = stream_name.len().min(VBAN_STREAM_NAME_SIZE - 1);
        name[..len].copy_from_slice(&stream_name.as_bytes()[..len]);
        packet.extend_from_slice(&name);
        packet.extend_from_slice(&frame_counter.to_le_bytes());
        packet.extend_from_slice(body.as_bytes());
        packet
    }

    /// Read a TEXT packet. Refused: too short, not VBAN, another sub-protocol, a format that is not
    /// UTF-8 text, an empty or too long body, a body that is not UTF-8.
    pub fn decode(data: &[u8]) -> Result<Self> {
        if data.len() < VBAN_HEADER_SIZE {
            return Err(anyhow!("VBAN packet too short: {} bytes", data.len()));
        }
        if &data[0..4] != VBAN_MAGIC {
            return Err(anyhow!("Invalid VBAN magic"));
        }
        if data[4] & 0xE0 != VbanProtocol::Text as u8 {
            return Err(anyhow!("Not a VBAN text packet"));
        }
        if data[7] != VBAN_TEXT_UTF8 {
            return Err(anyhow!("VBAN text format 0x{:02x} is not UTF-8", data[7]));
        }
        let body = &data[VBAN_HEADER_SIZE..];
        if body.is_empty() || body.len() > VBAN_TEXT_MAX_BODY {
            return Err(anyhow!("VBAN text body of {} bytes", body.len()));
        }
        let body = std::str::from_utf8(body)
            .map_err(|_| anyhow!("VBAN text body is not UTF-8"))?
            .to_string();
        let mut stream_name = [0u8; VBAN_STREAM_NAME_SIZE];
        stream_name.copy_from_slice(&data[8..24]);
        Ok(VbanText {
            stream_name,
            frame_counter: u32::from_le_bytes([data[24], data[25], data[26], data[27]]),
            body,
        })
    }

    /// The stream name as a string (up to its first NUL).
    pub fn stream_name_str(&self) -> &str {
        name_str(&self.stream_name)
    }
}

/// Maximum VBAN packet size (header + 256 samples * 8 channels * 4 bytes)
pub const MAX_VBAN_PACKET_SIZE: usize = VBAN_HEADER_SIZE + 256 * 8 * 4;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_header_encode_decode() {
        let header = VbanHeader::new("test", 48000, 2, VbanCodec::Pcm16).unwrap();
        let encoded = header.encode(256);
        let decoded = VbanHeader::decode(&encoded).unwrap();

        assert_eq!(decoded.sample_rate(), 48000);
        assert_eq!(decoded.num_channels(), 2);
        assert_eq!(decoded.stream_name_str(), "test");
    }

    #[test]
    fn sample_rate_checked_is_none_for_a_reserved_index() {
        let header = VbanHeader::new("t", 96000, 2, VbanCodec::Pcm16).unwrap();
        let mut enc = header.encode(64);
        assert_eq!(
            VbanHeader::decode(&enc).unwrap().sample_rate_checked(),
            Some(96000)
        );
        enc[4] = 20; // rate indices 20..=31 are reserved
        let decoded = VbanHeader::decode(&enc).unwrap();
        assert_eq!(decoded.sample_rate_checked(), None);
        // The lenient accessor the appliance uses keeps its 48 kHz fallback.
        assert_eq!(decoded.sample_rate(), 48000);
    }

    #[test]
    fn test_sample_rate_index() {
        assert_eq!(sample_rate_to_index(48000), Some(3));
        assert_eq!(sample_rate_to_index(44100), Some(16));
        assert_eq!(sample_rate_to_index(12345), None);
    }

    #[test]
    fn test_codec_bytes_per_sample_all_variants() {
        assert_eq!(VbanCodec::Pcm8.bytes_per_sample(), 1);
        assert_eq!(VbanCodec::Pcm16.bytes_per_sample(), 2);
        assert_eq!(VbanCodec::Pcm24.bytes_per_sample(), 3);
        assert_eq!(VbanCodec::Pcm32.bytes_per_sample(), 4);
        assert_eq!(VbanCodec::Float32.bytes_per_sample(), 4);
        assert_eq!(VbanCodec::Float64.bytes_per_sample(), 8);
    }

    #[test]
    fn test_header_new_invalid_sample_rate() {
        let result = VbanHeader::new("test", 12345, 2, VbanCodec::Pcm16);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Unsupported sample rate"));
    }

    #[test]
    fn test_header_decode_too_short() {
        let short_data = [0u8; 20]; // Less than VBAN_HEADER_SIZE (28)
        let result = VbanHeader::decode(&short_data);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("too short"));
    }

    #[test]
    fn test_header_decode_invalid_magic() {
        let mut data = [0u8; VBAN_HEADER_SIZE];
        data[0..4].copy_from_slice(b"XXXX"); // Wrong magic
        let result = VbanHeader::decode(&data);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Invalid VBAN magic"));
    }

    #[test]
    fn test_header_decode_non_audio_protocol() {
        let mut data = [0u8; VBAN_HEADER_SIZE];
        data[0..4].copy_from_slice(VBAN_MAGIC);
        data[4] = 0x20; // Serial protocol, not Audio
        let result = VbanHeader::decode(&data);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Not a VBAN audio packet"));
    }

    #[test]
    fn test_stream_name_truncation() {
        // Name longer than 15 chars should be truncated
        let long_name = "this_is_a_very_long_stream_name";
        let header = VbanHeader::new(long_name, 48000, 2, VbanCodec::Pcm16).unwrap();
        let name = header.stream_name_str();
        assert_eq!(name.len(), 15); // Max 15 chars (16 - null terminator)
        assert_eq!(name, "this_is_a_very_");
    }

    #[test]
    fn test_stream_name_exactly_max_length() {
        let exact_name = "exactly15chars!"; // 15 chars
        let header = VbanHeader::new(exact_name, 48000, 2, VbanCodec::Pcm16).unwrap();
        assert_eq!(header.stream_name_str(), exact_name);
    }

    #[test]
    fn test_sample_rate_index_all_rates() {
        // Test all 20 valid sample rates
        let expected_rates = [
            (6000, 0),
            (12000, 1),
            (24000, 2),
            (48000, 3),
            (96000, 4),
            (192000, 5),
            (384000, 6),
            (8000, 7),
            (16000, 8),
            (32000, 9),
            (64000, 10),
            (128000, 11),
            (256000, 12),
            (512000, 13),
            (11025, 14),
            (22050, 15),
            (44100, 16),
            (88200, 17),
            (176400, 18),
            (352800, 19),
        ];
        for (rate, expected_index) in expected_rates {
            assert_eq!(
                sample_rate_to_index(rate),
                Some(expected_index),
                "Failed for rate {}",
                rate
            );
        }
    }

    #[test]
    fn test_header_encode_decode_roundtrip_all_sample_rates() {
        for &rate in SAMPLE_RATES {
            let header = VbanHeader::new("test", rate, 2, VbanCodec::Pcm16).unwrap();
            let encoded = header.encode(128);
            let decoded = VbanHeader::decode(&encoded).unwrap();
            assert_eq!(
                decoded.sample_rate(),
                rate,
                "Round-trip failed for rate {}",
                rate
            );
        }
    }

    #[test]
    fn test_header_channels() {
        // Test channel count encoding (stored as n-1)
        for channels in 1..=8 {
            let header = VbanHeader::new("test", 48000, channels, VbanCodec::Pcm16).unwrap();
            let encoded = header.encode(256);
            let decoded = VbanHeader::decode(&encoded).unwrap();
            assert_eq!(
                decoded.num_channels(),
                channels,
                "Failed for {} channels",
                channels
            );
        }
    }

    #[test]
    fn test_header_samples_per_frame() {
        let header = VbanHeader::new("test", 48000, 2, VbanCodec::Pcm16).unwrap();
        for samples in [1, 64, 128, 256] {
            let encoded = header.encode(samples);
            let decoded = VbanHeader::decode(&encoded).unwrap();
            assert_eq!(
                decoded.num_samples(),
                samples,
                "Failed for {} samples",
                samples
            );
        }
    }

    #[test]
    fn test_header_frame_counter() {
        let mut header = VbanHeader::new("test", 48000, 2, VbanCodec::Pcm16).unwrap();
        header.frame_counter = 0x12345678;
        let encoded = header.encode(256);
        let decoded = VbanHeader::decode(&encoded).unwrap();
        assert_eq!(decoded.frame_counter, 0x12345678);
    }

    #[test]
    fn test_protocol_enum_values() {
        assert_eq!(VbanProtocol::Audio as u8, 0x00);
        assert_eq!(VbanProtocol::Serial as u8, 0x20);
        assert_eq!(VbanProtocol::Text as u8, 0x40);
        assert_eq!(VbanProtocol::Service as u8, 0x60);
    }

    #[test]
    fn test_constants() {
        assert_eq!(VBAN_PORT, 6980);
        assert_eq!(VBAN_HEADER_SIZE, 28);
        assert_eq!(VBAN_STREAM_NAME_SIZE, 16);
        assert_eq!(VBAN_MAGIC, b"VBAN");
    }

    /// issue 1345 M1: a full PACKET round-trip (header + PCM16 payload) — the exact wire path the
    /// strih-snv hub's `vban_io` sender/receiver walk. Build a `camN`-named stereo PCM16 packet the
    /// way the cambox does (header::encode + little-endian i16 samples), then decode it back and
    /// recover the stream name, channel count, sample count and every sample byte-exactly. This is
    /// the byte-compatibility proof the extracted crate must uphold for the 7 camboxes.
    #[test]
    fn test_full_packet_roundtrip_pcm16() {
        let stream = "cam3";
        let header = VbanHeader::new(stream, 48000, 2, VbanCodec::Pcm16).unwrap();
        // Interleaved stereo samples (L,R per frame), 128 frames.
        let frames = 128usize;
        let samples: Vec<i16> = (0..frames * 2)
            .map(|i| (i as i32 * 137 - 9000) as i16)
            .collect();

        // Encode: header for `frames` frames, then the interleaved PCM16 payload (little-endian).
        let mut packet = header.encode(frames).to_vec();
        for &s in &samples {
            packet.extend_from_slice(&s.to_le_bytes());
        }
        assert_eq!(packet.len(), VBAN_HEADER_SIZE + samples.len() * 2);

        // Decode the header back.
        let decoded = VbanHeader::decode(&packet).unwrap();
        assert_eq!(decoded.stream_name_str(), stream);
        assert_eq!(decoded.sample_rate(), 48000);
        assert_eq!(decoded.num_channels(), 2);
        assert_eq!(decoded.num_samples(), frames);
        assert_eq!(decoded.codec, VbanCodec::Pcm16 as u8);

        // Recover every sample from the payload byte-for-byte.
        let payload = &packet[VBAN_HEADER_SIZE..];
        let recovered: Vec<i16> = payload
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c))
            .collect();
        assert_eq!(recovered, samples);
    }

    /// intercom#80: the hub's TEXT command round-trips, and the audio decode still refuses it.
    #[test]
    fn a_text_command_round_trips_and_is_never_audio_80() {
        let packet = VbanText::encode("cam5", 0xDEAD_BEEF, "mute");
        assert_eq!(packet.len(), VBAN_HEADER_SIZE + 4);
        assert_eq!(&packet[0..4], VBAN_MAGIC);
        assert_eq!(packet[4], 0x40, "TEXT sub-protocol, rate index 0");
        assert_eq!(packet[7], VBAN_TEXT_UTF8);
        let text = VbanText::decode(&packet).unwrap();
        assert_eq!(text.stream_name_str(), "cam5");
        assert_eq!(text.frame_counter, 0xDEAD_BEEF);
        assert_eq!(text.body, "mute");
        let audio = VbanHeader::decode(&packet).unwrap_err().to_string();
        assert!(audio.contains("Not a VBAN audio packet"), "{audio}");
        assert!(is_text_packet(&packet));
        assert_eq!(VBAN_TEXT_MUTE, "mute");
    }

    #[test]
    fn the_cheap_text_check_reads_only_the_magic_and_the_sub_protocol_80() {
        let audio = VbanHeader::new("cam1", 48000, 2, VbanCodec::Pcm16)
            .unwrap()
            .encode(256);
        assert!(!is_text_packet(&audio));
        let text = VbanText::encode("cam1", 1, "x");
        assert!(
            is_text_packet(&text[..VBAN_HEADER_SIZE]),
            "a header is enough"
        );
        assert!(!is_text_packet(&text[..VBAN_HEADER_SIZE - 1]));
        let mut serial = text.clone();
        serial[4] = 0x20;
        assert!(!is_text_packet(&serial));
        let mut magic = text;
        magic[1] = b'X';
        assert!(!is_text_packet(&magic));
    }

    #[test]
    fn a_text_name_is_truncated_like_an_audio_one_80() {
        let text = VbanText::decode(&VbanText::encode("this_is_a_very_long_name", 1, "x")).unwrap();
        assert_eq!(text.stream_name_str(), "this_is_a_very_");
    }

    #[test]
    fn the_text_decode_refuses_what_is_not_a_command_80() {
        let good = VbanText::encode("cam1", 7, "mute");
        // An audio packet.
        let audio = VbanHeader::new("cam1", 48000, 2, VbanCodec::Pcm16)
            .unwrap()
            .encode(256);
        assert!(VbanText::decode(&audio).is_err());
        // Too short, wrong magic, the serial protocol, a non-UTF-8 format.
        assert!(VbanText::decode(&good[..20]).is_err());
        let mut bad = good.clone();
        bad[0] = b'X';
        assert!(VbanText::decode(&bad).is_err());
        let mut serial = good.clone();
        serial[4] = 0x20;
        assert!(VbanText::decode(&serial).is_err());
        let mut format = good.clone();
        format[7] = 0x00;
        assert!(VbanText::decode(&format).is_err());
        // An empty body, a too long one, invalid UTF-8.
        assert!(VbanText::decode(&good[..VBAN_HEADER_SIZE]).is_err());
        let long = VbanText::encode("cam1", 7, &"m".repeat(VBAN_TEXT_MAX_BODY + 1));
        assert!(VbanText::decode(&long).is_err());
        let longest = VbanText::encode("cam1", 7, &"m".repeat(VBAN_TEXT_MAX_BODY));
        assert!(VbanText::decode(&longest).is_ok());
        let mut utf = good[..VBAN_HEADER_SIZE].to_vec();
        utf.extend_from_slice(&[0xFF, 0xFE]);
        assert!(VbanText::decode(&utf).is_err());
    }
}
