//! Issue 1401, live 4.10.2026 (design comment 5979128757): the two hub EGRESS faults behind the
//! "extreme" choppy audio after the production.
//!
//! - **The pw-cat playback pipes ran empty.** pw-cat `fread`s a whole 1024-frame graph quantum from
//!   its stdin pipe in every process callback. The hub wrote exactly one block per tick, at exactly
//!   the consumer's rate, so the pipe only ever held its start-up backlog, and every block the hub
//!   did not write drained it for good. Below one quantum every cycle blocked and xrunned (~50/s on
//!   the strih program sink and on the cutters' MiniFuse cans) until a hub restart. Each pipe is
//!   now measured before every write (`FIONREAD` on the write end) and kept at a fill target.
//! - **One blocking UDP socket sent every cambox's VBAN.** Packets to a cambox that is off wait in
//!   its unresolved ARP neighbour queue, charged to the socket; the queues of several off camboxes
//!   together filled it and `send_to` blocked the block loop (16929 missed ticks = blocks lost on
//!   every output). Every destination now gets its own non-blocking socket, which one neighbour's
//!   capped queue cannot fill; a socket that does back up drops and counts that one packet.

use std::io::{Read, Write};
use std::path::PathBuf;

use intercom_hub::asrc::ASRC_LOOKAHEAD;
use intercom_hub::local_audio::{
    pipe_fill_bytes, pipe_fill_plan, LocalAudioStats, PipeFillPlan, PipeFillWriter,
    PipeWriteReport, PIPE_HIGH_FRAMES, PIPE_TARGET_FRAMES, PW_GRAPH_BURST_FRAMES,
};
use intercom_hub::matrix::Matrix;
use intercom_hub::state::{HubState, RuntimeStats};
use intercom_hub::vban_io::{classify_send, SendOutcome};

/// The hub block (`[hub].block_frames` on strih-snv).
const BLOCK: usize = 256;
/// The hub's (and the pw-cat pipes') sample rate.
const RATE: u32 = 48_000;

fn top_up(silence_frames: usize) -> PipeFillPlan {
    PipeFillPlan::TopUp { silence_frames }
}

#[test]
fn the_pipe_target_is_two_graph_quanta_and_the_trim_mark_two_more() {
    assert_eq!(PIPE_TARGET_FRAMES, 2 * PW_GRAPH_BURST_FRAMES);
    assert_eq!(PIPE_TARGET_FRAMES, 2048, "42.7 ms at 48 kHz");
    assert_eq!(
        PIPE_HIGH_FRAMES,
        PIPE_TARGET_FRAMES + 2 * PW_GRAPH_BURST_FRAMES
    );
}

#[test]
fn the_pipe_fill_plan_tops_up_a_drained_pipe_writes_a_healthy_one_and_drops_above_the_mark() {
    // Empty and starved (a fresh pw-cat, or a pipe a hub stall drained): silence up to the target,
    // then the block.
    assert_eq!(pipe_fill_plan(0, BLOCK, true), top_up(2048));
    // Below one hub block: the same top-up, by exactly the missing frames.
    assert_eq!(pipe_fill_plan(1, BLOCK, true), top_up(2047));
    assert_eq!(pipe_fill_plan(BLOCK - 1, BLOCK, true), top_up(2048 - 255));
    // Low but not starved (design 5981457044: one reading, or a low shorter than a hub period):
    // the block is written as it is.
    for fill in [0, 1, BLOCK - 1] {
        assert_eq!(
            pipe_fill_plan(fill, BLOCK, false),
            PipeFillPlan::Write,
            "{fill}"
        );
    }
    // One block and above is enough for the next graph cycle: write the block as it is.
    for starved in [true, false] {
        assert_eq!(pipe_fill_plan(BLOCK, BLOCK, starved), PipeFillPlan::Write);
        // The healthy steady state rides 1024..2048 and never triggers either guard.
        for fill in (1024..=2048).step_by(BLOCK) {
            assert_eq!(
                pipe_fill_plan(fill, BLOCK, starved),
                PipeFillPlan::Write,
                "{fill}"
            );
        }
        // Up to and including the trim mark the block is still written.
        assert_eq!(pipe_fill_plan(3000, BLOCK, starved), PipeFillPlan::Write);
        assert_eq!(
            pipe_fill_plan(PIPE_HIGH_FRAMES, BLOCK, starved),
            PipeFillPlan::Write
        );
        // Above the target + 2 quanta: drop the block, on any reading.
        assert_eq!(
            pipe_fill_plan(PIPE_HIGH_FRAMES + 1, BLOCK, starved),
            PipeFillPlan::Drop
        );
        assert_eq!(pipe_fill_plan(16_384, BLOCK, starved), PipeFillPlan::Drop);
    }
    // "One hub block" is the block being written, not a fixed 256.
    assert_eq!(pipe_fill_plan(500, 512, true), top_up(2048 - 500));
    assert_eq!(pipe_fill_plan(512, 512, true), PipeFillPlan::Write);
}

#[test]
fn fionread_reports_exactly_the_bytes_in_the_pipe_from_either_end() {
    let (mut reader, mut writer) = std::io::pipe().expect("pipe");
    assert_eq!(pipe_fill_bytes(&writer).unwrap(), 0);
    writer.write_all(&[7u8; 1000]).unwrap();
    assert_eq!(pipe_fill_bytes(&writer).unwrap(), 1000, "the write end");
    assert_eq!(pipe_fill_bytes(&reader).unwrap(), 1000, "the read end");
    let mut taken = [0u8; 400];
    reader.read_exact(&mut taken).unwrap();
    assert_eq!(pipe_fill_bytes(&writer).unwrap(), 600);
}

/// A stereo block whose samples are all non-zero, so the silence in front of it is visible.
fn stereo_block() -> Vec<i16> {
    (0..BLOCK * 2).map(|i| i as i16 + 1).collect()
}

fn le_bytes(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

#[test]
fn a_sink_writer_tops_an_empty_pipe_up_to_the_target_and_then_writes_the_block() {
    let (mut reader, writer) = std::io::pipe().expect("pipe");
    let probe = writer.try_clone().expect("clone the write end");
    let mut sink = PipeFillWriter::new(writer, 2, RATE);
    let block = stereo_block();

    // The first write after a spawn primes the pipe to the target, then writes the block. Since
    // issue 1461 the block goes through the resampler, whose 16-frame look-ahead the first
    // rendered block falls short of a block: the top-up's silence covers it, and the audio (at
    // ratio 1 the resampler is the identity) follows the silence.
    let report = sink.write_block(&block).unwrap();
    assert_eq!(report.fill_frames, 0);
    assert!(report.first);
    assert_eq!(report.plan, top_up(PIPE_TARGET_FRAMES + ASRC_LOOKAHEAD));
    assert_eq!(report.render.frames, BLOCK - ASRC_LOOKAHEAD);
    // Bytes per frame = channels x 2 (s16).
    assert_eq!(
        pipe_fill_bytes(&probe).unwrap(),
        (PIPE_TARGET_FRAMES + BLOCK) * 2 * 2
    );
    let mut silence = vec![0xffu8; (PIPE_TARGET_FRAMES + ASRC_LOOKAHEAD) * 4];
    reader.read_exact(&mut silence).unwrap();
    assert!(silence.iter().all(|&b| b == 0), "the top-up is silence");
    let mut audio = vec![0u8; (BLOCK - ASRC_LOOKAHEAD) * 4];
    reader.read_exact(&mut audio).unwrap();
    assert_eq!(
        audio,
        le_bytes(&block[..(BLOCK - ASRC_LOOKAHEAD) * 2]),
        "the block follows the silence"
    );

    // pw-cat took everything and the pipe stays empty for a whole hub period (a 1 ms reading now,
    // the pre-write reading 6 ms later): the next write is a REFILL (not the first write any more).
    sink.sample_fill().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(6));
    let report = sink.write_block(&block).unwrap();
    assert_eq!(report.fill_frames, 0);
    assert_eq!(report.plan, top_up(PIPE_TARGET_FRAMES));
    assert!(!report.first);

    // A refill re-primes (issue 1461): the start hold again until pw-cat's next read.
    let report = sink.write_block(&block).unwrap();
    assert_eq!(report.fill_frames, PIPE_TARGET_FRAMES + BLOCK);
    assert_eq!(report.plan, PipeFillPlan::StartHold);
    // pw-cat reads a quantum: a healthy pipe takes the block as it is.
    let mut quantum = vec![0u8; PW_GRAPH_BURST_FRAMES * 4];
    reader.read_exact(&mut quantum).unwrap();
    sink.sample_fill().unwrap();
    let report = sink.write_block(&block).unwrap();
    let after_read = PIPE_TARGET_FRAMES + BLOCK - PW_GRAPH_BURST_FRAMES;
    assert_eq!(report.fill_frames, after_read);
    assert_eq!(report.plan, PipeFillPlan::Write);
    assert_eq!(pipe_fill_bytes(&probe).unwrap(), (after_read + BLOCK) * 4);

    // Above the trim mark the block is dropped and nothing is written.
    let extra = PIPE_HIGH_FRAMES * 4;
    (&probe).write_all(&vec![0u8; extra]).unwrap();
    let before = pipe_fill_bytes(&probe).unwrap();
    let report = sink.write_block(&block).unwrap();
    assert_eq!(report.fill_frames, before / 4);
    assert_eq!(report.plan, PipeFillPlan::Drop);
    assert_eq!(pipe_fill_bytes(&probe).unwrap(), before, "a dropped block");
}

#[test]
fn a_four_channel_sink_measures_its_fill_in_four_channel_frames() {
    // The cutters' MiniFuse cans: 4 channels, 8 bytes per frame.
    let (_reader, writer) = std::io::pipe().expect("pipe");
    let probe = writer.try_clone().expect("clone the write end");
    let mut sink = PipeFillWriter::new(writer, 4, RATE);
    let block: Vec<i16> = vec![1; BLOCK * 4];
    let report = sink.write_block(&block).unwrap();
    assert_eq!(report.plan, top_up(PIPE_TARGET_FRAMES + ASRC_LOOKAHEAD));
    assert_eq!(
        pipe_fill_bytes(&probe).unwrap(),
        (PIPE_TARGET_FRAMES + BLOCK) * 8
    );
    let report = sink.write_block(&block).unwrap();
    assert_eq!(report.fill_frames, PIPE_TARGET_FRAMES + BLOCK);
    // Nothing read the pipe since the prime: the start hold drops the block (egress step 2,
    // ROZHODNUTÉ 5979509439; the hold itself is pinned in egress_servo_1401.rs).
    assert_eq!(report.plan, PipeFillPlan::StartHold);
}

#[test]
fn an_aplay_pipe_names_aplay_when_its_reader_is_gone() {
    // Issue 1461 lane 2: the card leg (and the HDMI leg until intercom#85) shares this writer, and
    // their respawn line read `reason=pw-cat closed its stdin pipe (aplay: ...)` for an aplay child
    // (strih-snv, 24.10.2026).
    let (reader, writer) = std::io::pipe().expect("pipe");
    let mut sink = PipeFillWriter::new(writer, 2, RATE).with_reader("aplay");
    drop(reader);
    let e = sink.sample_fill().expect_err("a dead reader is noticed");
    assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe);
    let msg = e.to_string();
    assert!(msg.contains("aplay closed its stdin pipe"), "{msg}");
    assert!(!msg.contains("pw-cat"), "{msg}");
    // A pw-cat pipe keeps its own name.
    let (reader, writer) = std::io::pipe().expect("pipe");
    let mut sink = PipeFillWriter::new(writer, 2, RATE);
    drop(reader);
    let msg = sink.sample_fill().expect_err("a dead pw-cat").to_string();
    assert!(msg.contains("pw-cat closed its stdin pipe"), "{msg}");
    // The aplay leg names its own binary: AplaySink spawns the card's aplay.
    let src =
        std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/alsa_leg.rs"))
            .expect("read alsa_leg.rs");
    assert!(src.contains(".with_reader("), "AplaySink names its reader");
}

#[test]
fn the_local_audio_facet_counts_refills_trims_and_the_last_fill_but_not_the_prime() {
    let stats = LocalAudioStats::default();
    // The prime after a spawn is not a refill: `pipe_refills` stays 0 in a healthy run.
    stats.record_write(&PipeWriteReport {
        fill_frames: 0,
        plan: top_up(2048),
        first: true,
        ..Default::default()
    });
    let f = stats.snapshot();
    assert_eq!(
        (f.tx_blocks, f.pipe_refills, f.pipe_refill_frames),
        (1, 0, 0)
    );
    // A drained pipe under a running pw-cat is a refill.
    stats.record_write(&PipeWriteReport {
        fill_frames: 100,
        plan: top_up(1948),
        ..Default::default()
    });
    stats.record_write(&PipeWriteReport {
        fill_frames: 1500,
        plan: PipeFillPlan::Write,
        ..Default::default()
    });
    stats.record_write(&PipeWriteReport {
        fill_frames: 5000,
        plan: PipeFillPlan::Drop,
        ..Default::default()
    });
    let f = stats.snapshot();
    assert_eq!(f.tx_blocks, 3, "a dropped block is not written");
    assert_eq!(f.pipe_refills, 1);
    assert_eq!(f.pipe_refill_frames, 1948);
    assert_eq!(f.pipe_trims, 1);
    assert_eq!(f.pipe_fill_frames, 5000, "the last measured fill");
    let v = serde_json::to_value(f).unwrap();
    for key in [
        "pipe_refills",
        "pipe_refill_frames",
        "pipe_trims",
        "pipe_fill_frames",
    ] {
        assert!(v.get(key).is_some(), "{key} in {v}");
    }
}

#[test]
fn a_full_send_buffer_is_a_dropped_packet_and_any_other_error_stays_an_error() {
    assert_eq!(classify_send(Ok(1072)).unwrap(), SendOutcome::Sent);
    let full = std::io::Error::from(std::io::ErrorKind::WouldBlock);
    assert_eq!(classify_send(Err(full)).unwrap(), SendOutcome::Dropped);
    let other = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    let err = classify_send(Err(other)).expect_err("not a drop");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
}

fn two_camboxes() -> Matrix {
    Matrix::from_toml(
        r#"
[hub]
bind = "0.0.0.0:8790"
vban_bind = "0.0.0.0:6980"
sample_rate = 48000
block_frames = 256

[[participant]]
name = "cam1"
role = "cambox"
adapter = "vban"
host = "cam1.lan"
in_stream = "cam1"
out_stream = "cam1"
in_channels = 2
out_channels = 2

[[participant]]
name = "cam2"
role = "cambox"
adapter = "vban"
host = "cam2.lan"
in_stream = "cam2"
out_stream = "cam2"
in_channels = 2
out_channels = 2
"#,
    )
    .unwrap()
}

#[test]
fn dropped_vban_packets_show_per_participant_and_on_the_status_line_only_when_there_are_any() {
    let quiet = HubState::snapshot(
        &two_camboxes(),
        "v",
        &[RuntimeStats::default(), RuntimeStats::default()],
    );
    let line = quiet.status_line();
    assert!(!line.contains("tx_dropped"), "got: {line}");
    assert!(
        line.starts_with("intercom-hub: status participants=2 underruns=0 overruns=0"),
        "the leading shape a parser reads: {line}"
    );

    // cam2's own socket backed up (a NIC or queue stall) and dropped packets; cam1 sends as
    // before. (A cambox that is off does not land here: the kernel discards its packets.)
    let stats = vec![
        RuntimeStats {
            tx_packets: 187,
            ..Default::default()
        },
        RuntimeStats {
            tx_dropped: 160,
            tx_packets: 27,
            ..Default::default()
        },
    ];
    let hs = HubState::snapshot(&two_camboxes(), "v", &stats);
    let line = hs.status_line();
    assert!(line.contains("tx_dropped=160(cam2)"), "got: {line}");
    assert!(
        line.starts_with("intercom-hub: status participants=2 underruns=0 overruns=0"),
        "got: {line}"
    );
    let v = serde_json::to_value(&hs).unwrap();
    assert_eq!(v["participants"][0]["tx_dropped"], 0);
    assert_eq!(v["participants"][1]["tx_dropped"], 160);
    assert_eq!(v["participants"][1]["tx_packets"], 27);
}

#[test]
fn the_block_loop_sends_every_output_through_its_own_sender_and_counts_the_drops() {
    // The daemon's tokio loop is not unit-testable; anchor the wiring of the pieces tested above.
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/main.rs");
    let src = std::fs::read_to_string(&p).expect("read main.rs");
    assert_eq!(
        src.matches("VbanSender::bind_ephemeral()").count(),
        1,
        "one bind site"
    );
    let senders = src
        .find("let senders: Vec<VbanSender> = outputs")
        .expect("one sender per output slot");
    let bind = src.find("VbanSender::bind_ephemeral()").unwrap();
    assert!(
        bind > senders && bind - senders < 200,
        "the bind is inside the per-output map"
    );
    assert!(
        src.contains("outputs.iter().zip(&senders).enumerate()"),
        "each slot sends through its own socket"
    );
    assert!(src.contains("sender.send_block(addr, &block)"));
    assert!(src.contains("Ok(SendOutcome::Dropped) => tx_dropped[*id]"));
    assert!(
        src.contains("s.tx_dropped = tx_dropped[id]"),
        "the drops reach /api/state"
    );
}

#[test]
fn the_sink_thread_counts_and_logs_every_guarded_write() {
    // The pw-cat sink thread is not unit-testable (it spawns pw-cat); anchor that the counters the
    // facet test above checks are the ones the thread feeds, and that a broken pipe still respawns.
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/local_audio.rs");
    let src = std::fs::read_to_string(&p).expect("read local_audio.rs");
    let sink_loop = src.find("fn local_sink_loop(").expect("the sink thread");
    let source_loop = src
        .find("fn local_source_loop(")
        .expect("the capture thread");
    let body = &src[sink_loop..source_loop];
    let write = body
        .find("sink.write_block(&block)")
        .expect("every block goes through the guarded write");
    let record = body
        .find("stats.record_write(&report)")
        .expect("the write's report reaches the local_audio facet");
    assert!(write < record);
    assert!(body.contains("log_pipe_write(label, &target, &report)"));
    assert!(
        body.contains("Err(e) => break e"),
        "a failed write respawns"
    );
}
