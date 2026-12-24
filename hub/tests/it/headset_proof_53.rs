//! intercom#53: the per-camera headset proof. Each `intercom-cambox` reports once a second what it
//! really played (a VBAN TEXT packet on its mic stream); the hub takes it only from the camera's
//! own address, judges red / green / grey against its own mix, shows it on the level page and
//! `/api/status`, and plays a test tone into one cameraman's headset on request.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use intercom_hub::cambox_mute::Cameras;
use intercom_hub::dante_guard::DanteGuard;
use intercom_hub::engine::{Engine, InputBlock};
use intercom_hub::headset_proof::{
    tone_blocks, Latest, ProofState, ProofWatch, Proofs, TestTone, TextOutcome, ToneRefusal,
    ToneWave, FED_WINDOW_S, GONE_AFTER_S, RED_SILENT_S, TONE_HEARD_DBFS, TONE_LEVEL_DBFS,
};
use intercom_hub::levels_http::{control_router, ControlState};
use intercom_hub::matrix::Matrix;
use intercom_hub::return_addr::ReturnAddrs;
use intercom_hub::state::HubState;
use intercom_hub::status::{apply_headset, StatusBoard};
use intercom_vban::{BoxPath, HeadsetReport, VbanHeader, VbanText};

const TOML: &str = r#"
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
in_channels = 1
out_channels = 2

[[participant]]
name = "prog"
role = "program_ref"
adapter = "vban"
in_stream = "prog"
in_channels = 2
out_channels = 0

[[participant]]
name = "cam2"
role = "cambox"
adapter = "vban"
host = "cam2.lan"
in_stream = "cam2"
out_stream = "cam2"
in_channels = 1
out_channels = 2

[[participant]]
name = "cutters"
role = "cutters"
adapter = "none"
in_channels = 0
out_channels = 2

[[point]]
src = "prog"
in_ch = 1
dst = "cutters"
out_ch = 1

[[point]]
src = "cam1"
in_ch = 1
dst = "cutters"
out_ch = 1

[[point]]
src = "cam2"
in_ch = 1
dst = "cutters"
out_ch = 2

[[point]]
src = "prog"
in_ch = 1
dst = "cam1"
out_ch = 1

[[point]]
src = "prog"
in_ch = 1
dst = "cam2"
out_ch = 1

[[point]]
src = "cam1"
in_ch = 1
dst = "cam2"
out_ch = 2

[[level]]
name = "kamera1"
label = "Kamera 1"
dst = "cutters"
sources = ["cam1"]

[[level]]
name = "kamera2"
label = "Kamera 2"
dst = "cutters"
sources = ["cam2"]
"#;

const CAM1: Ipv4Addr = Ipv4Addr::new(10, 77, 9, 61);
const CAM2: Ipv4Addr = Ipv4Addr::new(10, 77, 9, 62);

fn matrix() -> Matrix {
    Matrix::from_toml(TOML).unwrap()
}

fn table(m: &Matrix) -> Arc<Mutex<ReturnAddrs>> {
    Arc::new(Mutex::new(ReturnAddrs::new(
        m.participants.len(),
        vec![
            (
                m.id_of("cam1").unwrap(),
                "cam1".to_string(),
                Some(SocketAddr::from((CAM1, 6980))),
            ),
            (
                m.id_of("cam2").unwrap(),
                "cam2".to_string(),
                Some(SocketAddr::from((CAM2, 6980))),
            ),
        ],
    )))
}

fn report(written: Option<f32>) -> HeadsetReport {
    HeadsetReport {
        written_dbfs: written,
        received_dbfs: Some(-30.0),
        path: BoxPath::Ok,
        muted: true,
        starved: false,
        card_running: true,
    }
}

fn packet(stream: &str, seq: u32, r: &HeadsetReport) -> Vec<u8> {
    VbanText::encode(stream, seq, &r.to_body())
}

fn from(ip: Ipv4Addr) -> SocketAddr {
    SocketAddr::from((ip, 40000))
}

/// Make `cam` report at `at` (one report + the 1 s tick), as a service camera does before a test.
fn reporting(p: &Proofs, m: &Matrix, cam: &str, ip: Ipv4Addr, written: f32, at: Instant) {
    p.take_text(from(ip), &packet(cam, 0, &report(Some(written))), at);
    p.tick(&HubState::snapshot(m, "t", &[]), at);
}

/// One second of the watch: a new report (when `written` is Some(..)) and our mix's level.
struct Clock {
    t0: Instant,
    n: u64,
    seq: u64,
    latest: Option<Latest>,
}

impl Clock {
    fn new() -> Self {
        Clock {
            t0: Instant::now(),
            n: 0,
            seq: 0,
            latest: None,
        }
    }

    fn now(&self) -> Instant {
        self.t0 + Duration::from_secs(self.n)
    }

    /// Advance one second; `report` = Some(written) sends a report at that second.
    fn second(
        &mut self,
        w: &mut ProofWatch,
        report_written: Option<Option<f32>>,
        hub_out: Option<f32>,
    ) -> Option<intercom_hub::headset_proof::Transition> {
        self.n += 1;
        if let Some(written) = report_written {
            self.seq += 1;
            self.latest = Some(Latest {
                report: report(written),
                at: self.now(),
                seq: self.seq,
            });
        }
        w.tick("cam5", self.now(), self.latest.as_ref(), hub_out)
    }
}

/// camera-box point 2: a camera that never reported (an in-program one) is grey "no proof" and
/// never red, whatever the hub sends it, for as long as it stays silent.
#[test]
fn a_camera_that_never_reports_is_grey_never_red_53() {
    let mut w = ProofWatch::default();
    let mut c = Clock::new();
    for _ in 0..3600 {
        assert_eq!(c.second(&mut w, None, Some(-6.0)), None);
        assert_eq!(w.state(), ProofState::NoProof);
    }
    assert_eq!(ProofState::NoProof.color(), "grey");
}

/// A box that plays: green. A healthy idle box (only the pip every 10 s, silence in between) is
/// never red: its pip second resets the silent run below the red threshold.
#[test]
fn a_playing_box_and_an_idle_box_with_the_pip_are_green_53() {
    let mut w = ProofWatch::default();
    let mut c = Clock::new();
    assert_eq!(c.second(&mut w, Some(Some(-12.0)), Some(-12.0)), None);
    assert_eq!(w.state(), ProofState::Ok);
    assert_eq!(w.state().color(), "green");
    for s in 0..3600u32 {
        let pip = s % 10 == 0;
        // The box writes the pip in the same second or the next (~25 ms later).
        let written = if s % 10 == 1 {
            Some(-31.0)
        } else {
            Some(-120.0)
        };
        let hub = if pip { Some(-30.0) } else { Some(-120.0) };
        assert_eq!(c.second(&mut w, Some(written), hub), None, "second {s}");
        assert_eq!(w.state(), ProofState::Ok, "second {s}");
        assert!(w.silent_s() <= 10);
    }
}

/// The 29.11 shape: the hub feeds it, the box writes silence -> red after more than 15 reported
/// seconds, one WARN line; back to green on the first played second, one info line.
#[test]
fn silence_while_the_hub_feeds_turns_red_once_and_back_53() {
    let mut w = ProofWatch::default();
    let mut c = Clock::new();
    let mut lines = Vec::new();
    for _ in 0..RED_SILENT_S {
        lines.extend(c.second(&mut w, Some(Some(-120.0)), Some(-20.0)));
        assert_eq!(w.state(), ProofState::Ok);
    }
    lines.extend(c.second(&mut w, Some(None), Some(-20.0)));
    assert_eq!(w.state(), ProofState::SilentWhileFed);
    assert!(w.state().is_red());
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].warn);
    assert!(
        lines[0].text.contains("cam5 RED (silent_while_fed)"),
        "{}",
        lines[0].text
    );
    for _ in 0..30 {
        assert_eq!(c.second(&mut w, Some(Some(-120.0)), Some(-20.0)), None);
    }
    let back = c.second(&mut w, Some(Some(-25.0)), Some(-20.0)).unwrap();
    assert!(!back.warn);
    assert!(back
        .text
        .contains("no longer red (was silent_while_fed, now ok)"));
    assert_eq!(w.state(), ProofState::Ok);
}

/// Our own mix must be non-silent: a silent box whose mix was silent for longer than the fed
/// window is not red (nothing to play), and the run starts over.
#[test]
fn silence_while_the_mix_is_silent_is_not_red_53() {
    let mut w = ProofWatch::default();
    let mut c = Clock::new();
    c.second(&mut w, Some(Some(-120.0)), Some(-20.0));
    for _ in 0..600 {
        assert_eq!(c.second(&mut w, Some(Some(-120.0)), Some(-120.0)), None);
    }
    assert_eq!(w.state(), ProofState::Ok);
    assert!(w.silent_s() < FED_WINDOW_S);
    // No snapshot level at all (a hub that publishes none) is not fed either.
    let mut w = ProofWatch::default();
    let mut c = Clock::new();
    for _ in 0..100 {
        c.second(&mut w, Some(None), None);
    }
    assert_eq!(w.state(), ProofState::Ok);
}

/// A seconds without a new report never count twice: only a new report moves the silent run.
#[test]
fn only_a_new_report_counts_a_silent_second_53() {
    let mut w = ProofWatch::default();
    let mut c = Clock::new();
    c.second(&mut w, Some(Some(-120.0)), Some(-20.0));
    // Three ticks within the 5 s stop limit with no new report: the run stays at 1.
    let mut ticks = 0;
    while ticks < 3 {
        c.second(&mut w, None, Some(-20.0));
        ticks += 1;
    }
    assert_eq!(w.silent_s(), 1);
}

/// Reports that stop after the camera had reported: red after 5 s (one WARN), grey `gone` after
/// 10 min (one info), never red again until it reports.
#[test]
fn stopped_reports_are_red_then_gone_53() {
    let mut w = ProofWatch::default();
    let mut c = Clock::new();
    c.second(&mut w, Some(Some(-12.0)), Some(-12.0));
    let mut lines = Vec::new();
    for _ in 0..4 {
        lines.extend(c.second(&mut w, None, Some(-12.0)));
    }
    assert_eq!(w.state(), ProofState::Ok);
    lines.extend(c.second(&mut w, None, Some(-12.0)));
    assert_eq!(w.state(), ProofState::ReportsStopped);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].warn && lines[0].text.contains("RED (reports_stopped)"));
    for _ in 6..GONE_AFTER_S {
        assert_eq!(c.second(&mut w, None, Some(-12.0)), None);
    }
    let gone = c.second(&mut w, None, Some(-12.0)).unwrap();
    assert!(!gone.warn && gone.text.contains("now gone"));
    assert_eq!(w.state(), ProofState::Gone);
    assert_eq!(w.state().color(), "grey");
    // It comes back: green at once.
    assert!(c.second(&mut w, Some(Some(-12.0)), Some(-12.0)).is_none());
    assert_eq!(w.state(), ProofState::Ok);
}

/// The receive side: a report is taken only from the camera's own return address and with its
/// own stream name; anything else is refused (logged once per new source) or not ours.
#[test]
fn a_report_is_taken_only_from_the_cameras_address_53() {
    let m = matrix();
    let p = Proofs::from_matrix(&m, table(&m));
    let now = Instant::now();
    let good = packet("cam1", 1, &report(Some(-20.0)));
    assert_eq!(p.take_text(from(CAM1), &good, now), TextOutcome::Accepted);
    // An IPv4-mapped source (a dual-stack bind) is the same camera.
    let mapped = SocketAddr::new(IpAddr::V6(CAM1.to_ipv6_mapped()), 5);
    assert_eq!(p.take_text(mapped, &good, now), TextOutcome::Accepted);
    // cam1's name from cam2's address: refused, logged once, then counted silently.
    let TextOutcome::Rejected(Some(line)) = p.take_text(from(CAM2), &good, now) else {
        panic!("not refused with a line");
    };
    assert!(
        line.contains("headset report for cam1 from 10.77.9.62 refused"),
        "{line}"
    );
    assert!(line.contains("10.77.9.61"), "{line}");
    assert_eq!(
        p.take_text(from(CAM2), &good, now),
        TextOutcome::Rejected(None)
    );
    // A body that is not a report, from the right address: refused; logged once the 10 s floor
    // since the last refusal line passed (a forger alternating sources cannot flood the journal).
    let mute = VbanText::encode("cam1", 9, "mute");
    assert_eq!(
        p.take_text(from(CAM1), &mute, now + Duration::from_secs(5)),
        TextOutcome::Rejected(None)
    );
    let TextOutcome::Rejected(Some(line)) =
        p.take_text(from(CAM2), &mute, now + Duration::from_secs(11))
    else {
        panic!("not logged after the floor");
    };
    assert!(line.contains("4 refused so far"), "{line}");
    // A lasting fault the floor held back is still named once: cam2's address keeps sending
    // non-reports after the line above; the first refusal after the floor logs it.
    assert_eq!(
        p.take_text(from(CAM1), &mute, now + Duration::from_secs(12)),
        TextOutcome::Rejected(None),
        "a new problem inside the floor waits"
    );
    assert!(matches!(
        p.take_text(from(CAM1), &mute, now + Duration::from_secs(22)),
        TextOutcome::Rejected(Some(_))
    ));
    assert_eq!(
        p.take_text(from(CAM1), &mute, now + Duration::from_secs(40)),
        TextOutcome::Rejected(None),
        "the same refusal again is only counted"
    );
    // An accepted report clears it: the same fault later is news again.
    assert_eq!(
        p.take_text(from(CAM1), &good, now + Duration::from_secs(41)),
        TextOutcome::Accepted
    );
    assert!(matches!(
        p.take_text(from(CAM1), &mute, now + Duration::from_secs(52)),
        TextOutcome::Rejected(Some(_))
    ));
    // A TEXT packet of a stream no camera sends goes on to the audio demux as before (a known
    // program stream's decode_rejects, issue 1467); so does an audio packet.
    assert_eq!(
        p.take_text(from(CAM1), &packet("prog", 1, &report(None)), now),
        TextOutcome::NotText
    );
    let audio = VbanHeader::new("cam1", 48000, 1, intercom_vban::VbanCodec::Pcm16)
        .unwrap()
        .encode(1);
    assert_eq!(p.take_text(from(CAM1), &audio, now), TextOutcome::NotText);
    let v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 5);
    assert!(matches!(
        p.take_text(v6, &good, now),
        TextOutcome::Rejected(_)
    ));
    let views = p.views(now);
    let (name, v) = &views[0];
    assert_eq!(name, "cam1");
    assert_eq!(v.reports, 3);
    assert_eq!(v.rejected, 9);
    assert_eq!(v.played_db, Some(-20.0));
    assert_eq!(v.muted, Some(true));
    assert_eq!(v.box_path, Some("ok"));
    // cam2 never reported.
    assert!(!views[1].1.reported);
    assert_eq!(views[1].1.state, "no_proof");
}

/// The 1 s evaluation reads our mix from the snapshot's `out_level_dbfs` of that camera.
#[test]
fn the_tick_judges_each_camera_from_its_own_mix_53() {
    let m = matrix();
    let p = Proofs::from_matrix(&m, table(&m));
    let mut snap = HubState::snapshot(&m, "t", &[]);
    let cam1 = snap
        .participants
        .iter()
        .position(|x| x.name == "cam1")
        .unwrap();
    snap.participants[cam1].out_level_dbfs = Some(-20.0);
    let t0 = Instant::now();
    let mut lines = Vec::new();
    for s in 0..=(RED_SILENT_S as u64 + 1) {
        let at = t0 + Duration::from_secs(s);
        p.take_text(
            from(CAM1),
            &packet("cam1", s as u32, &report(Some(-120.0))),
            at,
        );
        p.take_text(
            from(CAM2),
            &packet("cam2", s as u32, &report(Some(-120.0))),
            at,
        );
        lines.extend(p.tick(&snap, at));
    }
    // cam1 was fed: red; cam2's mix was silent (no level): green.
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].text.contains("cam1 RED"));
    assert_eq!(p.state_of("cam1").unwrap().0, ProofState::SilentWhileFed);
    assert_eq!(p.state_of("cam2").unwrap().0, ProofState::Ok);
    // /api/status: cam1's link warns with the headset problem, cam2's names its state only.
    let board = StatusBoard::with_run_id("r".into()).with_headset(p.clone());
    let status = board.status(&snap, t0);
    let link = |id: &str| status.links.iter().find(|l| l.id == id).unwrap().clone();
    let l1 = link("cam1");
    assert_eq!(format!("{:?}", l1.health), "Warn");
    assert!(l1
        .problems
        .iter()
        .any(|x| x.starts_with("headset silent while fed")));
    assert!(
        l1.detail.ends_with(" · headset silent_while_fed"),
        "{}",
        l1.detail
    );
    let l2 = link("cam2");
    assert!(l2.problems.iter().all(|x| !x.starts_with("headset")));
    assert!(l2.detail.ends_with(" · headset ok"), "{}", l2.detail);

    // cam1's reports stop: red -> red is an info line, never a second warning; the link no
    // longer warns (a camera switched off after an event is no fault) but names the state.
    let mut later = Vec::new();
    for s in 1..=5u64 {
        let at = t0 + Duration::from_secs(RED_SILENT_S as u64 + 1 + s);
        p.take_text(
            from(CAM2),
            &packet("cam2", 100 + s as u32, &report(Some(-6.0))),
            at,
        );
        later.extend(p.tick(&snap, at));
    }
    assert_eq!(p.state_of("cam1").unwrap().0, ProofState::ReportsStopped);
    assert_eq!(later.len(), 1, "{later:?}");
    assert!(!later[0].warn && later[0].text.contains("cam1 RED (reports_stopped)"));
    let status = board.status(&snap, t0);
    let l1 = status.links.iter().find(|l| l.id == "cam1").unwrap();
    assert!(l1.problems.iter().all(|x| !x.starts_with("headset")));
    assert!(
        l1.detail.ends_with(" · headset reports_stopped"),
        "{}",
        l1.detail
    );
}

/// intercom#125: a camera whose name does not resolve and whose microphone is muted is never
/// heard, and its headset reports are refused (no address to check them against). They still prove
/// that it is here and gets no mix: its link is `on` with that fault, the silent camera's `off`.
#[test]
fn a_camera_that_reports_is_never_an_off_link_125() {
    let m = matrix();
    let addrs = Arc::new(Mutex::new(ReturnAddrs::from_matrix(&m, |_| None)));
    let p = Proofs::from_matrix(&m, addrs.clone());
    let mut snap = HubState::snapshot(&m, "t", &[]);
    snap.attach_return_addrs(addrs.lock().unwrap().states());
    let t0 = Instant::now();
    let board = StatusBoard::with_run_id("r".into()).with_headset(p.clone());
    let link = |id: &str| {
        let v = serde_json::to_value(board.status(&snap, t0)).unwrap();
        let links = v["links"].as_array().unwrap();
        links.iter().find(|l| l["id"] == id).unwrap().clone()
    };
    assert_eq!(link("cam1")["state"], "off", "nothing came yet");

    let packet = packet("cam1", 0, &report(Some(-120.0)));
    let taken = p.take_text(from(CAM1), &packet, t0);
    assert!(matches!(taken, TextOutcome::Rejected(_)), "{taken:?}");
    let cam1 = link("cam1");
    assert_eq!(cam1["state"], "on");
    assert_eq!(cam1["health"], "warn");
    assert_eq!(
        cam1["problems"],
        serde_json::json!(["no address to send cam1's mix to"])
    );
    let detail = cam1["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("cam1.lan has no address here, it has sent reports"),
        "{detail}"
    );
    let cam2 = link("cam2");
    assert_eq!(cam2["state"], "off");
    assert_eq!(cam2["health"], "ok");
}

/// A grey camera changes nothing on its link (camera-box point 2: never an alarm).
#[test]
fn a_grey_camera_leaves_its_link_alone_53() {
    let m = matrix();
    let p = Proofs::from_matrix(&m, table(&m));
    let snap = HubState::snapshot(&m, "t", &[]);
    let plain = StatusBoard::with_run_id("r".into()).status(&snap, Instant::now());
    let mut links = plain.links.clone();
    apply_headset(&mut links, &p);
    assert_eq!(links, plain.links);
}

/// The tone's slot: one tone at a time, exactly `tone_blocks` blocks, then free again.
#[test]
fn the_tone_slot_runs_one_tone_for_its_blocks_53() {
    let t = TestTone::default();
    assert_eq!(t.take_block(), None);
    t.start(3, 4).unwrap();
    assert!(t.is_playing());
    assert!(t.start(5, 4).is_err());
    let blocks: Vec<_> = std::iter::from_fn(|| t.take_block()).collect();
    assert_eq!(blocks, vec![(3, 4), (3, 3), (3, 2), (3, 1)]);
    assert!(!t.is_playing());
    assert_eq!(tone_blocks(48000, 256), 375);
}

/// camera-box point 3: the tone goes into the ONE camera's return leg only. Every other output
/// (the program side, the cutters, the other camera) is bit-identical to the plain mix; the tone
/// is -20 dBFS, faded, two seconds long, then the leg is plain again.
#[test]
fn the_tone_reaches_only_that_cameras_headset_53() {
    let m = matrix();
    m.levels.set_pip(false);
    let e = Engine::new(m.clone());
    let p = Proofs::from_matrix(&m, table(&m));
    let cam1 = m.id_of("cam1").unwrap();
    let cam2 = m.id_of("cam2").unwrap();
    let cutters = m.id_of("cutters").unwrap();
    let prog = m.id_of("prog").unwrap();
    let mut input = InputBlock::silent(e.participant_count());
    input.set(prog, vec![vec![1000; 256], vec![1000; 256]]);
    input.set(cam1, vec![vec![-500; 256]]);
    let plain = e.mix_block(&input, 256);
    let now = Instant::now();
    assert_eq!(p.start_tone("nope", now), Err(ToneRefusal::Unknown));
    // Only a camera that reports now: an in-program one proves nothing.
    assert_eq!(p.start_tone("cam2", now), Err(ToneRefusal::NotReporting));
    assert!(!m.levels.test_tone().is_playing());
    reporting(&p, &m, "cam1", CAM1, -40.0, now);
    reporting(&p, &m, "cam2", CAM2, -40.0, now);
    p.start_tone("cam2", now).unwrap();
    assert_eq!(p.start_tone("cam1", now), Err(ToneRefusal::Busy));
    let mut peak = 0i32;
    for tick in 0..375u64 {
        let out = e.mix_tick(&input, 256, 1000 + tick);
        for id in [cam1, cutters] {
            assert_eq!(
                out.interleaved(id, 256),
                plain.interleaved(id, 256),
                "tick {tick}"
            );
        }
        let diff: i32 = out
            .channel(cam2, 1)
            .unwrap()
            .iter()
            .zip(plain.channel(cam2, 1).unwrap())
            .map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs())
            .max()
            .unwrap();
        peak = peak.max(diff);
        if tick == 0 {
            // 256 of the 960 fade-in samples: at most ~17 % of the 3277 peak.
            assert!(diff < 600, "the fade-in starts quiet: {diff}");
        }
    }
    let expect = 32768.0 * 10f32.powf(TONE_LEVEL_DBFS / 20.0);
    assert!(
        (peak as f32 - expect).abs() < 40.0,
        "peak {peak} vs {expect}"
    );
    let after = e.mix_tick(&input, 256, 2000);
    for id in [cam1, cam2, cutters] {
        assert_eq!(after.interleaved(id, 256), plain.interleaved(id, 256));
    }
    // The program participant has no output at all: nothing can carry the tone there.
    assert!(plain.channel(prog, 1).is_none());
    // The wave itself: 2 s, faded at both ends.
    let wave = ToneWave::new(48000, 256);
    assert_eq!(wave.samples().len(), 96000);
    assert!(wave.samples()[0].abs() < 1.0 && wave.samples()[95999].abs() < 50.0);
}

/// The tone's result from the reports that cover it: heard, not heard, no report.
#[test]
fn the_tone_result_comes_from_the_covering_reports_53() {
    let m = matrix();
    let base = Instant::now();
    let t0 = base + Duration::from_secs(1);
    let run_from = |before: f32, written: Option<Option<f32>>| {
        let p = Proofs::from_matrix(&m, table(&m));
        reporting(&p, &m, "cam1", CAM1, before, base);
        p.start_tone("cam1", t0).unwrap();
        // Drain the slot as the engine would.
        while m.levels.test_tone().take_block().is_some() {}
        if let Some(w) = written {
            for s in 1..=3u64 {
                let at = t0 + Duration::from_secs(s);
                p.take_text(from(CAM1), &packet("cam1", s as u32, &report(w)), at);
            }
        }
        let tone = |at| p.views(at)[0].1.tone.clone().unwrap();
        assert_eq!(tone(t0 + Duration::from_secs(1)).result, "playing");
        tone(t0 + Duration::from_secs(5))
    };
    let run = |written| run_from(-120.0, written);
    let heard = run(Some(Some(-21.0)));
    assert_eq!((heard.result, heard.best_db), ("heard", Some(-21.0)));
    const { assert!(TONE_HEARD_DBFS < -21.0) };
    assert_eq!(run(Some(Some(-70.0))).result, "not_heard");
    assert_eq!(run(Some(None)).result, "not_heard");
    assert_eq!(run(None).result, "no_report");
    // Something already as loud as the tone (the cameraman talking, a cutter): heard only as a
    // clear rise over it, else inconclusive, never a false "heard".
    assert_eq!(run_from(-10.0, Some(Some(-12.0))).result, "inconclusive");
    assert_eq!(run_from(-10.0, Some(Some(-3.0))).result, "heard");
    // Loud before, silence during the tone: nothing played it, a clear not_heard.
    assert_eq!(run_from(-10.0, Some(Some(-120.0))).result, "not_heard");
    assert_eq!(run_from(-10.0, Some(None)).result, "not_heard");
    // The pip's -30 dBFS second before the start: the -20 dBFS tone is a clear rise.
    assert_eq!(run_from(-31.0, Some(Some(-21.0))).result, "heard");
    // A report before the tone started (sent the instant it was asked) does not count.
    let p = Proofs::from_matrix(&m, table(&m));
    reporting(&p, &m, "cam2", CAM2, -120.0, base);
    p.start_tone("cam2", t0).unwrap();
    while m.levels.test_tone().take_block().is_some() {}
    p.take_text(from(CAM2), &packet("cam2", 1, &report(Some(-6.0))), t0);
    assert_eq!(
        p.views(t0 + Duration::from_secs(5))[1]
            .1
            .tone
            .clone()
            .unwrap()
            .result,
        "no_report"
    );
}

struct Control {
    base: String,
}

async fn control(m: &Matrix, p: &Proofs) -> Control {
    let (_tx, rx) = tokio::sync::watch::channel(Arc::new(HubState::snapshot(m, "t", &[])));
    let router = control_router(ControlState {
        levels: m.levels.clone(),
        live: rx,
        levels_file: std::env::temp_dir().join("intercom-headset-53-unused.toml"),
        cameras: Cameras::from_matrix(m, table(m)).with_proofs(p.clone()),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(intercom_hub::http_serve::serve(
        listener,
        router,
        DanteGuard::new(None, Vec::new()),
        std::future::pending(),
    ));
    Control {
        base: format!("http://{addr}"),
    }
}

async fn post(c: &Control, path: &str, body: &str) -> (u16, String) {
    let r = reqwest::Client::new()
        .post(format!("{}{path}", c.base))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

/// The loopback routes: `/api/levels` carries each camera's headset, the tone route starts the
/// tone (200), refuses a second one (409), an unknown camera (404), a body other than `{}` (400),
/// and a request not addressed to the loopback (403).
#[tokio::test]
async fn the_level_routes_show_the_headset_and_start_the_tone_53() {
    let m = matrix();
    let p = Proofs::from_matrix(&m, table(&m));
    reporting(&p, &m, "cam1", CAM1, -18.5, Instant::now());
    let c = control(&m, &p).await;
    let body: serde_json::Value = reqwest::get(format!("{}/api/levels", c.base))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cams = body["cameras"].as_array().unwrap();
    assert_eq!(cams[0]["name"], "cam1");
    let h = &cams[0]["headset"];
    assert_eq!(h["reported"], true);
    assert_eq!(h["played_db"], -18.5);
    assert_eq!(h["box_path"], "ok");
    assert!(h["tone"].is_null());
    assert_eq!(cams[1]["headset"]["state"], "no_proof");
    assert_eq!(cams[1]["headset"]["color"], "grey");

    assert_eq!(post(&c, "/api/cambox/cam9/tone", "{}").await.0, 404);
    // cam2 never reported (an in-program camera): no tone.
    let (status, body) = post(&c, "/api/cambox/cam2/tone", "{}").await;
    assert_eq!(status, 409);
    assert!(body.contains("sends no headset report"), "{body}");
    assert!(!m.levels.test_tone().is_playing());
    reporting(&p, &m, "cam2", CAM2, -18.5, Instant::now());
    assert_eq!(post(&c, "/api/cambox/cam1/tone", "{\"x\":1}").await.0, 400);
    let (status, body) = post(&c, "/api/cambox/cam1/tone", "{}").await;
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (v["camera"].as_str(), v["seconds"].as_u64()),
        (Some("cam1"), Some(2))
    );
    assert_eq!(post(&c, "/api/cambox/cam2/tone", "{}").await.0, 409);
    assert!(m.levels.test_tone().is_playing());
    let body: serde_json::Value = reqwest::get(format!("{}/api/levels", c.base))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["cameras"][0]["headset"]["tone"]["result"], "playing");
    let refused = reqwest::Client::new()
        .post(format!("{}/api/cambox/cam1/tone", c.base))
        .header("content-type", "application/json")
        .header("host", "evil.example")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status().as_u16(), 403);
}

/// The hub's wiring: the receive task hands TEXT packets to the proofs BEFORE the audio demux, the
/// evaluator runs on the published snapshots, the level page and `/api/status` share the same
/// proofs.
#[test]
fn main_wires_the_proofs_53() {
    let main = include_str!("../../src/main.rs");
    let text = main
        .find("proofs.take_text(from, &buf[..len], Instant::now())")
        .unwrap();
    let demux = main
        .find("match classify_packet(&input_streams, &buf[..len])")
        .unwrap();
    assert!(text < demux);
    assert!(main.contains("headset_proof::spawn_evaluator(&proofs, live_rx.clone());"));
    assert!(main.contains(".with_proofs(proofs.clone())"));
    assert!(main.contains("StatusBoard::new().with_headset(proofs)"));
}
