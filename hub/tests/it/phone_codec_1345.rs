//! The phones' codec (issue 1345, 25.9.2026; the in-hub WebRTC leg since intercom#42): Opus 48 kHz
//! mono 20 ms with in-band FEC (PCMU went with the Janus leg in 1.9.43). The encoder takes exactly
//! one 20 ms frame from the paced ring;
//! the decoder turns each received packet back into 48 kHz mono and conceals a short loss (FEC for
//! the frame right before a packet, PLC for earlier ones). libopus is built from the bundled source
//! (`opusic-sys`), so these first run at CI (Tier-0, issue 557).

use intercom_hub::phone_codec::{RxDecoder, TxEncoder};
use intercom_hub::phone_pacing::FRAME_48K;

/// A 1 kHz tone at 48 kHz, `frames` 20 ms frames long, amplitude 8000.
fn tone(frames: usize) -> Vec<i16> {
    (0..frames * FRAME_48K)
        .map(|i| {
            let t = i as f64 / 48_000.0;
            (8000.0 * (2.0 * std::f64::consts::PI * 1000.0 * t).sin()) as i16
        })
        .collect()
}

fn rms(x: &[i16]) -> f64 {
    (x.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>() / x.len().max(1) as f64).sqrt()
}

#[test]
fn opus_roundtrip_keeps_a_tone_at_its_level() {
    let input = tone(25);
    let mut enc = TxEncoder::new().expect("opus encoder");
    let mut dec = RxDecoder::new().expect("opus decoder");
    let mut out = Vec::new();
    for (seq, frame) in input.chunks(FRAME_48K).enumerate() {
        let pkt = enc.encode(frame).expect("encode one 20 ms frame");
        assert!(
            !pkt.is_empty() && pkt.len() <= 1275,
            "an Opus packet, got {}",
            pkt.len()
        );
        let d = dec.decode(seq as u16, &pkt).expect("decode");
        assert_eq!(
            d.samples.len(),
            FRAME_48K,
            "one packet decodes to one 20 ms frame"
        );
        assert_eq!(d.concealed_frames, 0);
        out.extend(d.samples);
    }
    // Skip the codec's start-up: from frame 5 on, the level is within 3 dB of the input.
    let a = rms(&input[5 * FRAME_48K..]);
    let b = rms(&out[5 * FRAME_48K..]);
    let db = 20.0 * (b / a).log10();
    assert!(db.abs() < 3.0, "tone level changed by {db:.2} dB");
}

#[test]
fn opus_conceals_a_lost_packet_so_the_timeline_stays_whole() {
    let input = tone(10);
    let mut enc = TxEncoder::new().unwrap();
    let pkts: Vec<Vec<u8>> = input
        .chunks(FRAME_48K)
        .map(|f| enc.encode(f).unwrap())
        .collect();
    let mut dec = RxDecoder::new().unwrap();
    let mut total = 0;
    let mut concealed = 0;
    for (seq, pkt) in pkts.iter().enumerate() {
        if seq == 5 {
            continue; // lost on the wire
        }
        let d = dec.decode(seq as u16, pkt).unwrap();
        total += d.samples.len();
        concealed += d.concealed_frames;
    }
    assert_eq!(concealed, 1, "the one lost frame is concealed (FEC or PLC)");
    assert_eq!(total, 10 * FRAME_48K, "no hole in the decoded timeline");
}

/// intercom#149: a phone's browser also sends packets with no audio in them (padding, about 0.6 a
/// second from a real iPhone). They use up a sequence number but are no lost frame.
#[test]
fn an_empty_packet_is_not_a_lost_frame() {
    let input = tone(10);
    let mut enc = TxEncoder::new().unwrap();
    let mut dec = RxDecoder::new().unwrap();
    let (mut seq, mut total, mut concealed) = (65_530u16, 0, 0);
    for (n, frame) in input.chunks(FRAME_48K).enumerate() {
        let pkt = enc.encode(frame).unwrap();
        let d = dec.decode(seq, &pkt).unwrap();
        total += d.samples.len();
        concealed += d.concealed_frames;
        seq = seq.wrapping_add(1);
        if n % 3 == 2 {
            let d = dec.decode(seq, &[]).expect("an empty packet is no error");
            assert!(d.samples.is_empty(), "it carries no audio");
            assert_eq!(d.concealed_frames, 0);
            seq = seq.wrapping_add(1);
        }
    }
    assert_eq!(concealed, 0, "nothing was lost");
    assert_eq!(total, 10 * FRAME_48K, "no audio that was never sent");
}

/// intercom#149: a frame really lost right before an empty packet is still concealed, once.
#[test]
fn a_loss_before_an_empty_packet_is_still_concealed() {
    let input = tone(3);
    let mut enc = TxEncoder::new().unwrap();
    let pkts: Vec<Vec<u8>> = input
        .chunks(FRAME_48K)
        .map(|f| enc.encode(f).unwrap())
        .collect();
    let mut dec = RxDecoder::new().unwrap();
    let first = dec.decode(1, &pkts[0]).unwrap();
    // Sequence 2 (pkts[1]) is lost on the wire, 3 is empty, 4 carries audio.
    let empty = dec.decode(3, &[]).expect("an empty packet is no error");
    let last = dec.decode(4, &pkts[2]).unwrap();
    assert_eq!(empty.concealed_frames + last.concealed_frames, 1);
    let total = first.samples.len() + empty.samples.len() + last.samples.len();
    assert_eq!(total, 3 * FRAME_48K, "no hole and nothing made up");
}

/// Two frames lost in a row: both concealed, before a packet with audio and before an empty one.
#[test]
fn two_frames_lost_in_a_row_are_both_concealed() {
    let mut enc = TxEncoder::new().unwrap();
    let pkt = enc.encode(&tone(1)).unwrap();
    for (next, own) in [(&pkt[..], 1), (&[][..], 0)] {
        let mut dec = RxDecoder::new().unwrap();
        dec.decode(1, &pkt).unwrap();
        let d = dec.decode(4, next).unwrap();
        assert_eq!(d.concealed_frames, 2);
        assert_eq!(d.samples.len(), (2 + own) * FRAME_48K);
    }
}

/// intercom#149: an empty packet first, twice in a row, or after a long gap makes up no audio.
#[test]
fn empty_packets_anywhere_make_up_no_audio() {
    let mut enc = TxEncoder::new().unwrap();
    let pkt = enc.encode(&tone(1)).unwrap();
    let mut dec = RxDecoder::new().unwrap();
    let steps: [(u16, &[u8]); 7] = [
        (99, &[]),
        (100, &pkt),
        (101, &[]),
        (102, &[]),
        (103, &pkt),
        (5000, &[]),
        (5001, &pkt),
    ];
    for (seq, payload) in steps {
        let d = dec.decode(seq, payload).unwrap();
        assert_eq!(d.concealed_frames, 0, "sequence {seq}");
        let own = usize::from(!payload.is_empty());
        assert_eq!(d.samples.len(), own * FRAME_48K, "sequence {seq}");
    }
}

#[test]
fn opus_decoder_drops_duplicates_and_resyncs_after_a_long_gap() {
    let input = tone(3);
    let mut enc = TxEncoder::new().unwrap();
    let pkts: Vec<Vec<u8>> = input
        .chunks(FRAME_48K)
        .map(|f| enc.encode(f).unwrap())
        .collect();
    let mut dec = RxDecoder::new().unwrap();
    assert_eq!(dec.decode(100, &pkts[0]).unwrap().samples.len(), FRAME_48K);
    let dup = dec.decode(100, &pkts[0]).unwrap();
    assert!(dup.samples.is_empty(), "a duplicate is dropped");
    // A gap far longer than the concealment window: decode as a fresh start, conceal nothing.
    let far = dec.decode(5000, &pkts[1]).unwrap();
    assert_eq!(far.samples.len(), FRAME_48K);
    assert_eq!(far.concealed_frames, 0);
}

/// Review round 1: a new sender (a new SSRC) starts a fresh sequence, so a stream whose numbers are
/// far BEHIND the last accepted packet must not be dropped as late.
#[test]
fn a_new_ssrc_restarts_the_sequence_plan() {
    let input = tone(2);
    let mut enc = TxEncoder::new().unwrap();
    let pkts: Vec<Vec<u8>> = input
        .chunks(FRAME_48K)
        .map(|f| enc.encode(f).unwrap())
        .collect();
    let mut dec = RxDecoder::new().unwrap();
    dec.observe_ssrc(0xAAAA);
    assert_eq!(
        dec.decode(40_000, &pkts[0]).unwrap().samples.len(),
        FRAME_48K
    );
    dec.observe_ssrc(0xBBBB);
    let fresh = dec.decode(39_990, &pkts[1]).unwrap();
    assert_eq!(
        fresh.samples.len(),
        FRAME_48K,
        "not dropped as a late packet"
    );
    assert_eq!(fresh.concealed_frames, 0);
    // The same SSRC again changes nothing.
    dec.observe_ssrc(0xBBBB);
    assert!(
        dec.decode(39_990, &pkts[1]).unwrap().samples.is_empty(),
        "a duplicate"
    );
}

#[test]
fn encoder_takes_exactly_one_20ms_frame() {
    let mut enc = TxEncoder::new().unwrap();
    assert!(
        enc.encode(&[0i16; 100]).is_err(),
        "a short frame is refused"
    );
    assert!(
        enc.encode(&[0i16; FRAME_48K + 1]).is_err(),
        "a long frame is refused"
    );
    let mut buf = [0u8; 1275];
    assert!(enc.encode_into(&[0i16; FRAME_48K - 1], &mut buf).is_err());
    let n = enc.encode_into(&[0i16; FRAME_48K], &mut buf).unwrap();
    assert!(
        n > 0 && n <= 1275,
        "one Opus packet into the fixed buffer: {n}"
    );
}
