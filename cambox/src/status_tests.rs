//! The status snapshot's tests (moved out of `status.rs` with intercom#53 to keep it under the
//! ~1000-line budget).
use super::*;
use crate::config::HubTarget;
use crate::gate::{MicAudio, PayloadKind};
use crate::hub::HubLink;
use crate::wire::return_packet;
use std::net::Ipv4Addr;

const A: Ipv4Addr = Ipv4Addr::new(127, 58, 0, 1);
const SECOND: Ipv4Addr = Ipv4Addr::new(127, 58, 0, 2);

struct Fixture {
    shared: Shared,
    button: ButtonShared,
    builder: StatusBuilder,
}

impl Fixture {
    fn with(hub: HubLink) -> Self {
        let text = "stream_name = \"cam7\"\nhub = \"a\"\nstatus_bind = \"127.0.0.1:1\"";
        Fixture {
            shared: Shared::new(hub),
            button: ButtonShared::new(false),
            builder: StatusBuilder::new(&Config::parse(text).unwrap()),
        }
    }

    fn new() -> Self {
        Self::with(HubLink::literal("cam7", A))
    }

    fn config(&self) -> Config {
        Config::parse("stream_name = \"cam7\"\nhub = \"a\"\nstatus_bind = \"127.0.0.1:1\"").unwrap()
    }

    fn build(&mut self, now: Instant) -> Status {
        self.builder.build(&self.shared, &self.button, now)
    }

    fn receive(&self, from: Ipv4Addr, counters: std::ops::Range<u32>, now: Instant) {
        for n in counters {
            lock(&self.shared.hub).receive(from, &return_packet("cam7", n, 1), now);
        }
    }

    /// The reasons' codes, without their details.
    fn codes(&mut self, now: Instant) -> (bool, Vec<String>) {
        let status = self.build(now);
        let codes = status
            .reasons
            .iter()
            .map(|r| r.split(" -- ").next().unwrap().to_string())
            .collect();
        (status.healthy, codes)
    }
}

#[test]
fn what_was_not_measured_is_null_with_a_reason() {
    let named = HubLink::new("cam7", "Strih.lan.", &HubTarget::Name("strih.lan".into()));
    let mut f = Fixture::with(named);
    let status = serde_json::to_value(f.build(Instant::now())).unwrap();
    let hub = &status["hub"];
    for value in [
        &status["card"]["capture_rate_hz"],
        &status["card"]["playback_rate_hz"],
        &status["card"]["playback_queue_frames"],
        &status["card"]["output_level_dbfs"],
        &hub["address"],
        &hub["tx_packets_per_s"],
        &hub["rx_packets_per_s"],
        &hub["last_packet_age_ms"],
        &hub["last_valid_packet_age_ms"],
        &hub["queue_depth_frames"],
        &hub["clock_ppm"],
        &status["audio_thread_sched"],
    ] {
        assert!(value["value"].is_null(), "{value}");
        let reason = value["reason"].as_str();
        assert!(reason.is_some_and(|r| !r.is_empty()), "{value}");
    }
    assert_eq!(status["healthy"], false);
    assert_eq!(hub["hub"], "Strih.lan.", "the entry as written");
    let reasons = status["reasons"].to_string();
    assert!(reasons.contains("card -- ") && reasons.contains("hub:unresolved -- "));
    assert_eq!(status["mute_reason"], "start");
    assert_eq!(status["schema_version"], 1);
    assert_eq!(status["mute"]["muted"], true);
    assert_eq!(status["return_target_ms"], 16.0);
    assert_eq!(status["version"], env!("CARGO_PKG_VERSION"));
    assert!(!status["commit"].as_str().unwrap().is_empty());
}

/// intercom#55: the lead target is the configured one, the audio thread's class is what it
/// read back.
#[test]
fn the_lead_target_and_the_audio_threads_class_are_shown() {
    let mut f = Fixture::new();
    assert_eq!(
        f.build(Instant::now()).card.playback_lead_target_frames,
        256
    );
    f.shared.audio_sched.set("SCHED_FIFO 10".into()).unwrap();
    let status = serde_json::to_value(f.build(Instant::now())).unwrap();
    assert_eq!(status["audio_thread_sched"]["value"], "SCHED_FIFO 10");
    assert!(status["audio_thread_sched"]["reason"].is_null());
    let text = "stream_name = \"cam7\"\nhub = \"a\"\nstatus_bind = \"127.0.0.1:1\"\n\
                playback_lead_frames = 384";
    let mut builder = StatusBuilder::new(&Config::parse(text).unwrap());
    let status = builder.build(&f.shared, &f.button, Instant::now());
    assert_eq!(status.card.playback_lead_target_frames, 384);
}

#[test]
fn rates_and_the_level_are_measured_between_two_snapshots() {
    let t0 = Instant::now();
    let mut f = Fixture::new();
    f.build(t0);
    f.receive(A, 0..188, t0);
    let audio = &f.shared.audio;
    audio.captured_frames.fetch_add(96_000, Ordering::Relaxed);
    audio.written_frames.fetch_add(1, Ordering::Relaxed);
    audio.output_peak.store(16_384, Ordering::Relaxed);
    let status = f.build(t0 + Duration::from_secs(2));
    assert_eq!(status.hub.rx_packets_per_s.value, Some(94.0));
    assert_eq!(status.hub.last_packet_age_ms.value, Some(2000));
    assert_eq!(status.card.output_level_dbfs.value, Some(-6.0));
    assert_eq!(
        status.card.capture_rate_hz.value, None,
        "the card is not open"
    );
    // Silence was written: that is measured. Nothing written is not.
    f.shared
        .audio
        .written_frames
        .fetch_add(1, Ordering::Relaxed);
    let t3 = t0 + Duration::from_secs(3);
    assert_eq!(
        f.build(t3).card.output_level_dbfs.value,
        Some(levels::FLOOR_DBFS)
    );
    let t4 = t0 + Duration::from_secs(4);
    assert_eq!(f.build(t4).card.output_level_dbfs.value, None);
}

#[test]
fn mic_tx_says_what_the_mic_does() {
    let now = Instant::now();
    let named = HubLink::new("cam7", "strih", &HubTarget::Name("strih".into()));
    let mut f = Fixture::with(named);
    let state = |f: &mut Fixture| f.build(now).hub.mic_tx;
    assert_eq!(state(&mut f), "muted");
    f.shared.mute.press(0);
    assert_eq!(state(&mut f), "unresolved");
    lock(&f.shared.hub).lookup_done(Ok(vec![A]));
    assert_eq!(state(&mut f), "closed_no_return");
    f.receive(A, 0..7, now);
    assert_eq!(state(&mut f), "closed_too_few");
    f.receive(A, 7..8, now);
    assert_eq!(state(&mut f), "open");
    lock(&f.shared.hub).sent(PayloadKind::Audio, Err(libc::EAGAIN));
    assert_eq!(state(&mut f), "send_error");
    lock(&f.shared.hub).sent(PayloadKind::Audio, Ok(()));
    lock(&f.shared.hub).lookup_done(Ok(vec![SECOND]));
    assert_eq!(state(&mut f), "closed_address_changed");
    f.shared.mute.fault("test", "test");
    let hub = f.build(now).hub;
    assert_eq!((hub.mic_tx, hub.gate), ("muted", "closed_address_changed"));
}

#[test]
fn healthy_needs_the_open_gate_and_every_hub_fault_has_its_code() {
    let now = Instant::now();
    let mut f = Fixture::new();
    f.shared.set_running_for_tests();
    assert_eq!(
        f.codes(now),
        (false, vec!["hub:closed_no_return".to_string()])
    );
    f.receive(A, 0..7, now);
    assert_eq!(
        f.codes(now),
        (false, vec!["hub:closed_too_few".to_string()])
    );
    f.receive(A, 7..8, now);
    assert_eq!(f.codes(now), (true, vec![]));
    lock(&f.shared.hub).sent(PayloadKind::Zeros, Err(libc::EHOSTUNREACH));
    assert_eq!(f.codes(now), (false, vec!["hub:send_error".to_string()]));
    lock(&f.shared.hub).sent(PayloadKind::Zeros, Ok(()));
    assert_eq!(f.codes(now), (true, vec![]));
    let closed = f.codes(now + Duration::from_secs(2));
    assert_eq!(closed, (false, vec!["hub:closed_no_return".to_string()]));
}

/// camera-box's case: the hub's packets come from its second, unconfigured address.
#[test]
fn a_hub_on_its_second_address_shows_as_an_unconfigured_source() {
    let t0 = Instant::now();
    let mut f = Fixture::new();
    f.shared.set_running_for_tests();
    f.shared.mute.press(0);
    f.receive(A, 0..8, t0);
    assert_eq!(f.build(t0).hub.mic_tx, "open");
    // It switches to its second address in the middle of the run.
    f.receive(SECOND, 8..108, t0);
    let t1 = t0 + Duration::from_millis(1999);
    let status = f.build(t1);
    assert_eq!(status.hub.mic_tx, "open");
    let source = &status.unconfigured_sources[0];
    assert_eq!((source.ip.as_str(), source.packets), ("127.58.0.2", 100));
    assert_eq!((source.last_packet_age_ms, source.active), (1999, true));
    let code = "unconfigured_source:127.58.0.2".to_string();
    assert_eq!(f.codes(t1), (false, vec![code.clone()]));

    let t2 = t0 + Duration::from_secs(2);
    let status = f.build(t2);
    assert_eq!(status.hub.mic_tx, "closed_no_return");
    assert_eq!(
        status.hub.rx_packets, 8,
        "nothing from the second address counts"
    );
    let both = vec!["hub:closed_no_return".to_string(), code.clone()];
    assert_eq!(f.codes(t2), (false, both));
    let mic = MicAudio::new(&[i16::MAX; 128]);
    let packet = lock(&f.shared.hub).mic_packet(&mic, t2).unwrap();
    assert_eq!((packet.to, packet.kind), (A, PayloadKind::Zeros));
    assert!(packet.bytes[28..].iter().all(|&b| b == 0));

    let t10 = t0 + Duration::from_secs(10);
    assert!(!f.codes(t10).1.contains(&code), "it stopped 10 s ago");
    assert!(!f.build(t10).unconfigured_sources[0].active);
}

/// A mute the cameraman chose is healthy; one a fault forced on an open mic is not.
#[test]
fn a_fault_mute_is_unhealthy_with_its_code_and_a_user_mute_is_not() {
    let now = Instant::now();
    let mut f = Fixture::new();
    f.shared.set_running_for_tests();
    f.receive(A, 0..8, now);
    let state = |f: &mut Fixture| {
        let (healthy, codes) = f.codes(now);
        (healthy, f.build(now).mute_reason, codes)
    };
    assert_eq!(state(&mut f), (true, "start", vec![]));
    for code in [
        "card_error",
        "audio_restart",
        "playback_reopened",
        "button_unreadable",
        "no_clock_monotonic",
        "button_lost",
        "button_device_changed",
    ] {
        f.shared.mute.press(f.shared.mute.epoch());
        assert_eq!(state(&mut f), (true, "user", vec![]), "unmuted");
        f.shared.mute.fault(code, "a fault");
        let (healthy, reason, codes) = state(&mut f);
        assert_eq!((healthy, reason), (false, code));
        assert_eq!(codes, [format!("mute_fault:{code}")]);
    }
    // A stuck reader's mute is unhealthy too, and ends with it.
    f.shared.mute.press(f.shared.mute.epoch());
    f.shared.mute.stuck(1);
    let codes = vec!["mute_fault:button_stuck".to_string()];
    assert_eq!(state(&mut f), (false, "button_stuck", codes));
    f.shared.mute.runs_again(2);
    assert_eq!(state(&mut f), (true, "user", vec![]));
    f.shared.mute.fault("card_error", "a fault");
    // The cameraman unmutes and mutes himself: healthy.
    f.shared.mute.press(f.shared.mute.epoch());
    f.shared.mute.press(f.shared.mute.epoch());
    assert_eq!(state(&mut f), (true, "user", vec![]));
    // A fault on a muted mic changes nothing he hears.
    f.shared.mute.fault("card_error", "a fault");
    assert_eq!(state(&mut f), (true, "user", vec![]));
}

/// Every field name, nested, of a JSON value (list items merged).
fn keys(value: &serde_json::Value, path: &str, out: &mut std::collections::BTreeSet<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, value) in map {
                let path = format!("{path}.{key}");
                out.insert(path.clone());
                keys(value, &path, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                keys(item, &format!("{path}[]"), out);
            }
        }
        _ => {}
    }
}

/// The shipped example has exactly the fields this code writes.
#[test]
fn the_shipped_sample_has_the_schema_of_this_code() {
    let now = Instant::now();
    let mut f = Fixture::new();
    f.receive(A, 0..8, now);
    f.receive(Ipv4Addr::new(127, 58, 0, 9), 0..1, now);
    lock(&f.shared.hub).receive(A, &[0; 3], now);
    // A whole 10 s window, so `levels.last_10s` has its fields.
    for _ in 1..levels::WINDOW_SECONDS {
        f.build(now);
    }
    // The rig contract's machine (intercom#86) from a mediabox file, so `machine` is present.
    let dir = tempfile::tempdir().unwrap();
    let machine = dir.path().join("machine.json");
    std::fs::write(
        &machine,
        r#"{"name":"linux-cam7","addresses":["10.77.9.67"]}"#,
    )
    .unwrap();
    let fresh = StatusBuilder::new(&f.config());
    f.builder = std::mem::replace(&mut f.builder, fresh).with_mediabox_file(&machine);
    let built = serde_json::to_value(f.build(now)).unwrap();
    let sample: serde_json::Value =
        serde_json::from_str(include_str!("../status-sample.json")).unwrap();
    let (mut want, mut got) = Default::default();
    keys(&built, "", &mut want);
    keys(&sample, "", &mut got);
    // A map of counters may have other keys.
    let fixed = |k: &String| !k.contains(".rejected_packets.");
    let want: std::collections::BTreeSet<_> = want.into_iter().filter(fixed).collect();
    let got: std::collections::BTreeSet<_> = got.into_iter().filter(fixed).collect();
    assert_eq!(want, got);
    assert_eq!(sample["schema_version"], SCHEMA_VERSION);
}

/// intercom#59 + #53 through the real builder: the levels, the path and the starved flag, with
/// one log line per change and one per 10 s.
#[test]
fn the_levels_the_headset_path_and_starved_come_from_each_second() {
    let t0 = Instant::now();
    let mut f = Fixture::new();
    f.shared.set_running_for_tests();
    let second = |f: &mut Fixture, n: u64, written_peak: u32, consumed: u64| {
        let at = t0 + Duration::from_secs(n);
        let first = (n * 200) as u32;
        for n in first..first + 188 {
            lock(&f.shared.hub).receive(A, &return_packet("cam7", n, 1000), at);
        }
        let audio = &f.shared.audio;
        audio.written_frames.fetch_add(48_000, Ordering::Relaxed);
        audio.output_peak.store(written_peak, Ordering::Relaxed);
        audio.played_frames.fetch_add(consumed, Ordering::Relaxed);
        audio.played_ns.fetch_add(1_000_000_000, Ordering::Relaxed);
        f.build(at)
    };
    f.build(t0);
    let status = second(&mut f, 1, 16_384, 48_000);
    assert_eq!(status.levels.received_peak_dbfs.value, Some(-30.3));
    assert_eq!(status.levels.written_peak_dbfs.value, Some(-6.0));
    assert_eq!(
        (status.headset_path, status.playback_starved),
        ("ok", false)
    );
    assert!(status.levels.last_10s.value.is_none());
    assert_eq!(f.builder.take_log(), []);
    // The hub keeps sending, the card is written silence.
    for n in 2..=4 {
        assert_eq!(second(&mut f, n, 0, 48_000).headset_path, "ok");
    }
    let status = second(&mut f, 5, 0, 48_000);
    assert_eq!(status.headset_path, "silent_while_fed");
    let log = f.builder.take_log();
    assert_eq!(log.len(), 1);
    assert!(
        log[0].warn && log[0].text.contains("silent while fed"),
        "{log:?}"
    );
    let status = second(&mut f, 6, 16_384, 47_000);
    assert_eq!((status.headset_path, status.playback_starved), ("ok", true));
    let log = f.builder.take_log();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(!log[0].warn && log[0].text.contains("plays again"));
    assert!(log[1].warn && log[1].text.contains("47000.0 of 48000"));
    for n in 7..=9 {
        second(&mut f, n, 16_384, 48_000);
    }
    // The tenth snapshot (the first one at t0 counts) ends the window.
    let log = f.builder.take_log();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(!log[0].warn && log[0].text.contains("no longer starved"));
    assert!(!log[1].warn && log[1].text.starts_with("levels 10 s: "));
    let status = second(&mut f, 10, 16_384, 48_000);
    let window = status.levels.last_10s.value.unwrap();
    assert_eq!(window.seconds, 10);
    assert_eq!(window.silent_while_fed_seconds, 1);
    assert_eq!(window.starved_seconds, 1);
    assert_eq!(window.consumed_frames_per_s.min, Some(47_000.0));
    assert_eq!(f.builder.take_log(), []);
    // No packet in a second: the received level is not measured.
    let status = f.build(t0 + Duration::from_secs(11));
    assert_eq!(status.levels.received_peak_dbfs.value, None);
    assert!(status.levels.received_peak_dbfs.reason.is_some());
}

/// intercom#53: every snapshot carries the hub's headset report: the hub's address, what
/// was written and received, the box's verdict, muted or not; none without an address.
#[test]
fn each_second_carries_the_headset_report_for_the_hub_53() {
    use intercom_vban::BoxPath;
    let t0 = Instant::now();
    let mut f = Fixture::new();
    f.shared.set_running_for_tests();
    f.build(t0);
    let second = |f: &mut Fixture, n: u64, written_peak: u32| {
        let at = t0 + Duration::from_secs(n);
        let first = (n * 200) as u32;
        for n in first..first + 188 {
            lock(&f.shared.hub).receive(A, &return_packet("cam7", n, 1000), at);
        }
        let audio = &f.shared.audio;
        audio.written_frames.fetch_add(48_000, Ordering::Relaxed);
        audio.output_peak.store(written_peak, Ordering::Relaxed);
        audio.played_frames.fetch_add(48_000, Ordering::Relaxed);
        audio.played_ns.fetch_add(1_000_000_000, Ordering::Relaxed);
        f.build(at);
        f.builder.report().expect("the hub has an address")
    };
    let (to, report) = second(&mut f, 1, 16_384);
    assert_eq!(to, A);
    assert_eq!(f.builder.stream_name(), "cam7");
    assert_eq!(report.written_dbfs, Some(-6.0));
    assert_eq!(report.received_dbfs, Some(-30.3));
    assert_eq!(report.path, BoxPath::Ok);
    assert!(
        report.muted,
        "the box starts muted, and the report still goes"
    );
    assert!(report.card_running);
    assert!(!report.starved);
    for n in 2..=4 {
        second(&mut f, n, 0);
    }
    let (_, report) = second(&mut f, 5, 0);
    assert_eq!(report.written_dbfs, Some(-120.0));
    assert_eq!(report.path, BoxPath::SilentWhileFed);
    // No address: no report.
    let mut unresolved = Fixture::with(HubLink::new(
        "cam7",
        "hub.example",
        &HubTarget::Name("hub.example".into()),
    ));
    unresolved.build(t0);
    assert!(unresolved.builder.report().is_none());
}

#[test]
fn an_old_snapshot_is_not_healthy() {
    let now = Instant::now();
    let board = Board::default();
    assert!(board.read(now).is_none());
    let mut status = Fixture::new().build(now);
    status.healthy = true;
    status.reasons.clear();
    board.publish(status, now);
    let fresh = board.read(now + SNAPSHOT_OLD).unwrap();
    assert_eq!((fresh.healthy, fresh.snapshot_age_ms), (true, 5000));
    let old = board.read(now + Duration::from_millis(5001)).unwrap();
    assert_eq!((old.healthy, old.reasons.len()), (false, 1));
}
