//! intercom#69: `GET /api/status` on the av-rig contract (airuleset `rules/av-rig-services.md`).
//! The hub judges its own health from its `/api/state` snapshot; links = one map edge per leg and
//! one per phone; `/api/state` itself stays unchanged.

use std::sync::Arc;
use std::time::{Duration, Instant};

use intercom_hub::http::{router, AppState};
use intercom_hub::matrix::Matrix;
use intercom_hub::state::{HubState, RuntimeStats};
use intercom_hub::status::{
    hub_status, Direction, Health, StatusBoard, StatusWatch, LINK_SILENT_MS, RISE_WINDOW,
};
use intercom_hub::turn::TurnMinter;
use intercom_hub::webrtc_leg::{PhoneFacet, WebrtcShared, WebrtcStateRef};
use serde_json::Value;
use tokio::sync::watch;

const TOML: &str = r#"
[hub]
bind = "0.0.0.0:8790"
vban_bind = "0.0.0.0:6980"
sample_rate = 48000
block_frames = 256

[[participant]]
name = "cam7"
role = "cambox"
adapter = "vban"
host = "cam7.lan"
in_stream = "cam7"
out_stream = "cam7"
in_channels = 2
out_channels = 2

[[participant]]
name = "fohabl"
role = "program_ref"
adapter = "vban"
host = "fohabl.lan"
in_stream = "fohabl-strih"
in_channels = 4
out_channels = 0

[[participant]]
name = "speakers"
role = "speakers"
adapter = "none"
in_channels = 0
out_channels = 2
"#;

/// Every leg live (a packet 1 ms ago), the real-time grant and the memory lock in place.
fn healthy() -> HubState {
    let m = Matrix::from_toml(TOML).unwrap();
    let live = RuntimeStats {
        last_rx_age_ms: Some(1),
        ..Default::default()
    };
    let mut s = HubState::snapshot(&m, "1.9.49", &[live.clone(), live, Default::default()]);
    s.mix_thread_sched = Some("SCHED_FIFO 10".to_string());
    s.memory_locked = Some(true);
    s
}

fn status(s: &HubState) -> intercom_hub::status::HubStatus {
    hub_status(s, "run", &mut StatusWatch::new(), Instant::now())
}

fn link<'a>(st: &'a intercom_hub::status::HubStatus, id: &str) -> &'a intercom_hub::status::Link {
    st.links
        .iter()
        .find(|l| l.id == id)
        .unwrap_or_else(|| panic!("no link {id} in {:?}", st.links))
}

#[test]
fn a_healthy_hub_is_ok_with_one_link_per_connected_leg() {
    let st = status(&healthy());
    assert_eq!(st.app, "intercom-hub");
    assert_eq!(st.version, "1.9.49");
    assert_eq!(st.health, Health::Ok, "{:?}", st.problems);
    assert!(st.problems.is_empty());
    // `speakers` (adapter none) holds no connection: no edge.
    let ids: Vec<&str> = st.links.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(ids, ["cam7", "fohabl"]);
    let cam = link(&st, "cam7");
    assert_eq!(
        (cam.kind.as_str(), cam.direction, cam.to.as_str()),
        ("vban", Direction::Both, "cam7")
    );
    assert_eq!(cam.health, Health::Ok);
    assert!(cam.detail.starts_with("cam7.lan "), "{}", cam.detail);
    let foh = link(&st, "fohabl");
    assert_eq!(
        foh.direction,
        Direction::Up,
        "a source only sends into the hub"
    );
}

#[test]
fn a_refused_realtime_grant_and_an_unlocked_memory_warn_the_hub() {
    let mut s = healthy();
    s.mix_thread_sched = Some("SCHED_OTHER".to_string());
    let st = status(&s);
    assert_eq!(st.health, Health::Warn);
    assert_eq!(st.problems.len(), 1, "{:?}", st.problems);
    assert!(st.problems[0].contains("SCHED_OTHER") && st.problems[0].contains("LimitRTPRIO"));

    let mut s = healthy();
    s.memory_locked = Some(false);
    let st = status(&s);
    assert_eq!(st.health, Health::Warn);
    assert!(st.problems[0].contains("LimitMEMLOCK"), "{:?}", st.problems);
}

#[test]
fn an_idle_leg_reads_ok_and_only_a_stopped_program_feed_warns() {
    // 2026-12-10 (owner, via camera-box): a muted cambox and a leg that never sent are idle, not
    // a fault; the Map shows them green with `idle` in the detail.
    let mut s = healthy();
    s.participants[0].last_rx_age_ms = Some(42_000);
    let st = status(&s);
    assert_eq!(st.health, Health::Ok, "{:?}", st.problems);
    let cam = link(&st, "cam7");
    assert_eq!(cam.health, Health::Ok, "{:?}", cam.problems);
    assert!(cam.problems.is_empty(), "{:?}", cam.problems);
    assert!(
        cam.detail.contains(", idle (mic off 42 s)"),
        "{}",
        cam.detail
    );

    // At the threshold it is live (no idle note), one ms past it idle.
    s.participants[0].last_rx_age_ms = Some(LINK_SILENT_MS);
    assert!(!link(&status(&s), "cam7").detail.contains("idle"));
    s.participants[0].last_rx_age_ms = Some(LINK_SILENT_MS + 1);
    let cam = status(&s);
    assert_eq!(link(&cam, "cam7").health, Health::Ok);
    assert!(link(&cam, "cam7").detail.contains("idle (mic off 5 s)"));
    s.participants[0].last_rx_age_ms = Some(1);

    // Never heard since the start: idle, ok.
    s.participants[1].last_rx_age_ms = None;
    let foh = status(&s);
    let l = link(&foh, "fohabl");
    assert_eq!(l.health, Health::Ok);
    assert!(l.problems.is_empty(), "{:?}", l.problems);
    assert!(l.detail.contains(", idle"), "{}", l.detail);

    // A program feed that stopped after it was flowing is a real fault: warn on its link.
    s.participants[1].last_rx_age_ms = Some(42_000);
    let foh = status(&s);
    let l = link(&foh, "fohabl");
    assert_eq!(l.health, Health::Warn);
    assert_eq!(l.problems, ["no audio from fohabl for 42 s"]);
    assert!(!l.detail.contains("idle"), "{}", l.detail);
    assert_eq!(
        foh.health,
        Health::Ok,
        "a link problem never colours the hub"
    );
}

#[test]
fn lost_ticks_warn_while_rising_and_clear_a_minute_later() {
    let mut w = StatusWatch::new();
    let t0 = Instant::now();
    let mut s = healthy();
    s.lost_ticks = 5; // an old count: the baseline, no warning
    assert_eq!(hub_status(&s, "r", &mut w, t0).health, Health::Ok);
    s.lost_ticks = 8;
    let st = hub_status(&s, "r", &mut w, t0 + Duration::from_secs(2));
    assert_eq!(st.health, Health::Warn);
    assert!(st.problems[0].contains("lost_ticks 8"), "{:?}", st.problems);
    // Flat for more than the window: green again.
    let st = hub_status(&s, "r", &mut w, t0 + Duration::from_secs(63));
    assert_eq!(st.health, Health::Ok, "{:?}", st.problems);
}

#[test]
fn rising_underruns_warn_the_link_and_rates_show_in_the_detail() {
    let mut w = StatusWatch::new();
    let t0 = Instant::now();
    let mut s = healthy();
    s.participants[0].rx_packets = 1000;
    s.participants[0].tx_packets = 500;
    let st = hub_status(&s, "r", &mut w, t0);
    // The agreed detail (dcontroller): the leg's line, then the level it hears (healthy() = 0 dBFS).
    assert_eq!(link(&st, "cam7").detail, "cam7.lan rx ?/s tx ?/s · 0 dBFS");
    s.participants[0].rx_packets = 1375;
    s.participants[0].tx_packets = 687;
    s.participants[0].underruns = 2;
    let st = hub_status(&s, "r", &mut w, t0 + Duration::from_secs(1));
    let cam = link(&st, "cam7");
    assert_eq!(cam.detail, "cam7.lan rx 375/s tx 187/s · 0 dBFS");
    assert_eq!(cam.health, Health::Warn);
    assert_eq!(cam.problems, ["dropouts: underruns rising (2)"]);
    assert_eq!(st.health, Health::Ok);
}

#[test]
fn the_dante_device_down_makes_the_hub_bad() {
    let m = Matrix::from_toml(include_str!("../../../intercom.strih-snv.toml")).unwrap();
    let mut s = HubState::snapshot(&m, "v", &[]);
    s.mix_thread_sched = Some("SCHED_FIFO 10".to_string());
    s.memory_locked = Some(true);
    let st = status(&s);
    // intercom#69 agreement: one link per far-end Dante device; with the device down (no live RX
    // channels) the devices of the declared [[dlink.subscribe]].
    for dev in ["foh-card-snv", "band-snv"] {
        let dante = link(&st, &format!("foh_dante/{dev}"));
        assert_eq!(
            (dante.kind.as_str(), dante.direction, dante.to.as_str()),
            ("dante", Direction::Up, dev)
        );
        assert_eq!(dante.health, Health::Bad);
    }
    assert_eq!(st.health, Health::Bad);
    assert!(
        st.problems
            .iter()
            .any(|p| p == "the hub's Dante device strih-snv-intercom is not running"),
        "{:?}",
        st.problems
    );
    // The deployed matrix: every leg that holds a connection, no `none` leg, the phones only as
    // phones.
    let edges: Vec<(&str, &str, Direction)> = st
        .links
        .iter()
        .map(|l| (l.id.as_str(), l.kind.as_str(), l.direction))
        .collect();
    let mut want: Vec<(&str, &str, Direction)> =
        ["cam1", "cam2", "cam3", "cam4", "cam5", "cam6", "cam7"]
            .iter()
            .map(|c| (*c, "vban", Direction::Both))
            .collect();
    // intercom#69: the dead VBAN fohabl, lv1 and mbc legs are no longer shipped (no dead edge on
    // the Map).
    want.extend([
        ("cutters", "alsa", Direction::Both),
        ("foh_dante/foh-card-snv", "dante", Direction::Up),
        ("foh_dante/band-snv", "dante", Direction::Up),
    ]);
    assert_eq!(edges, want);
    // The card never seen on the box: the card leg is bad.
    let cutters = link(&st, "cutters");
    assert_eq!(cutters.health, Health::Bad, "{:?}", cutters.problems);
}

fn phone(id: &str, display: &str, connected: bool, ice: &'static str) -> PhoneFacet {
    PhoneFacet {
        id: id.to_string(),
        display: display.to_string(),
        slot: 0,
        ice_state: ice,
        connected,
        age_s: 3,
        rx_packets: 0,
        tx_packets: 0,
        rx_lost_frames: 0,
        mic_active: true,
        mic_rate_ppm: 0.0,
        pair: Some("host"),
        picture: None,
    }
}

#[test]
fn every_webrtc_phone_is_its_own_link() {
    let shared = Arc::new(WebrtcShared::new("0.0.0.0:6992".into(), vec![], 16));
    shared.publish_phones(vec![
        phone("a1b2c3d4", "Jozef", true, "completed"),
        phone("e5f60718", "", false, "checking"),
        phone("99887766", "Peter", true, "disconnected"),
    ]);
    let mut s = healthy();
    s.webrtc = Some(WebrtcStateRef(shared.clone()));
    let mut w = StatusWatch::new();
    let st = hub_status(&s, "r", &mut w, Instant::now());
    let jozef = link(&st, "phone-a1b2c3d4");
    assert_eq!(
        (
            jozef.to.as_str(),
            jozef.kind.as_str(),
            jozef.direction,
            jozef.health
        ),
        ("Jozef", "webrtc", Direction::Both, Health::Ok)
    );
    assert!(jozef.detail.starts_with("host rx ?/s"), "{}", jozef.detail);
    let pending = link(&st, "phone-e5f60718");
    assert_eq!(pending.to, "e5f60718", "no name yet: the short id");
    assert_eq!(pending.problems, ["connecting (ICE checking)"]);
    assert_eq!(link(&st, "phone-99887766").health, Health::Warn);
    assert_eq!(st.health, Health::Ok);

    // A phone that left is gone from the links and from the history.
    let keys = w.len();
    shared.publish_phones(vec![phone("a1b2c3d4", "Jozef", true, "completed")]);
    let st = hub_status(&s, "r", &mut w, Instant::now());
    assert_eq!(st.links.iter().filter(|l| l.kind == "webrtc").count(), 1);
    // Two phones x three counters (rx, tx, lost frames).
    assert_eq!(w.len(), keys - 6);
}

#[test]
fn api_state_keeps_exactly_its_fields() {
    let v = serde_json::to_value(healthy()).unwrap();
    // The hub-level and a VBAN participant's keys as camera-box read them before intercom#69.
    let mut hub: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    hub.sort_unstable();
    assert_eq!(
        hub,
        [
            "block_frames",
            "caught_up_ticks",
            "lost_ticks",
            "memory_locked",
            "mix_thread_sched",
            "participants",
            "pip",
            "sample_rate",
            "version"
        ]
    );
    let mut cam: Vec<&str> = v["participants"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    cam.sort_unstable();
    assert_eq!(
        cam,
        [
            "adapter",
            "decode_rejects",
            "host",
            "last_rx_age_ms",
            "level_dbfs",
            "name",
            "overruns",
            "rate_rejects",
            "role",
            "rx_packets",
            "tx_dropped",
            "tx_packets",
            "underruns"
        ]
    );
}

#[test]
fn a_rise_is_only_reported_between_reads_inside_the_window() {
    let mut w = StatusWatch::new();
    let t0 = Instant::now();
    assert!(!w.observe("k", 1, t0).rising, "first sight = baseline");
    let late = t0 + RISE_WINDOW + Duration::from_secs(5);
    let o = w.observe("k", 9, late);
    assert!(
        !o.rising,
        "a rise across a gap longer than the window may be long over"
    );
    assert_eq!(o.per_s, None, "the gap restarts the rate too");
    let o = w.observe("k", 10, late + RISE_WINDOW);
    assert!(o.rising, "rose at the window's edge");
    // A counter that goes back (a reused key) restarts its rate, never underflows.
    let o = w.observe("k", 2, late + RISE_WINDOW + Duration::from_secs(2));
    assert_eq!(o.per_s, None);
    let o = w.observe("k", 12, late + RISE_WINDOW + Duration::from_secs(4));
    assert_eq!(o.per_s, Some(5.0));
}

/// Two reads 2 s apart: the counter `bump` moves between them.
fn rising(mut s: HubState, bump: impl Fn(&mut HubState)) -> intercom_hub::status::HubStatus {
    let mut w = StatusWatch::new();
    let t0 = Instant::now();
    hub_status(&s, "r", &mut w, t0);
    bump(&mut s);
    hub_status(&s, "r", &mut w, t0 + Duration::from_secs(2))
}

/// A link id, the counter that moves, the problem text it must raise.
type Case = (&'static str, fn(&mut HubState), &'static str);

#[test]
fn rising_counters_warn_the_link_they_belong_to() {
    let cases: [Case; 5] = [
        (
            "cam7",
            |s| s.participants[0].tx_dropped += 3,
            "dropped on a backed-up socket",
        ),
        (
            "cam7",
            |s| *s.participants[0].rate_rejects.as_mut().unwrap() += 1,
            "unsupported sample rate",
        ),
        (
            "cam7",
            |s| *s.participants[0].decode_rejects.as_mut().unwrap() += 1,
            "do not decode",
        ),
        (
            "fohabl",
            |s| s.participants[1].underruns += 1,
            "underruns rising",
        ),
        (
            "fohabl",
            |s| s.participants[1].jitter.as_mut().unwrap().resyncs += 1,
            "resynced",
        ),
    ];
    for (id, bump, want) in cases {
        let mut s = healthy();
        s.participants[1].jitter = Some(intercom_hub::state::JitterFacet {
            target_frames: 1792,
            depth_frames: 1792,
            depth_min_frames: 1500,
            rate_ppm: 0.5,
            rate_fit_ppm: Some(0.5),
            asrc_phase_frames: 0.0,
            resyncs: 0,
            stalls: 0,
            primed: true,
        });
        let st = rising(s, bump);
        let l = link(&st, id);
        assert_eq!(l.health, Health::Warn, "{want}: {:?}", l.problems);
        assert!(
            l.problems.iter().any(|p| p.contains(want)),
            "{want}: {:?}",
            l.problems
        );
        assert_eq!(
            st.health,
            Health::Ok,
            "{want}: a link's counter never colours the hub"
        );
    }
}

#[test]
fn dante_refusals_and_a_picture_error_warn_the_hub() {
    let mut s = healthy();
    s.dante_refusals.insert(8790, 1);
    let st = rising(s, |s| *s.dante_refusals.get_mut(&8790).unwrap() += 1);
    assert_eq!(st.health, Health::Warn);
    assert!(st.problems[0].contains("port 8790"), "{:?}", st.problems);

    let mut s = healthy();
    let picture = std::sync::Arc::new(intercom_hub::picture_leg::PictureShared::default());
    s.video = Some(intercom_hub::picture_leg::PictureStateRef(picture.clone()));
    assert_eq!(status(&s).health, Health::Ok, "nothing is known yet: fine");
    picture.down("intercom-picture is not there".to_string());
    let st = status(&s);
    assert_eq!(st.health, Health::Warn);
    assert_eq!(
        st.problems,
        ["no picture for the phones: intercom-picture is not there"]
    );
}

fn without_an_address(mut s: HubState) -> HubState {
    s.attach_return_addrs(vec![(
        0,
        intercom_hub::return_addr::ReturnAddrState {
            addr: None,
            source: intercom_hub::return_addr::ReturnSource::Unresolved,
        },
    )]);
    s
}

#[test]
fn a_camera_at_the_other_venue_is_no_fault() {
    // 2026-12-17 (dcontroller, intercom#69): the cameras at PP have no address on the SNV network,
    // and the healthy strih-snv hub read "4 parts down" on the Map.
    let mut s = healthy();
    s.participants[0].last_rx_age_ms = None;
    let st = status(&without_an_address(s));
    let cam = link(&st, "cam7");
    assert_eq!(cam.health, Health::Ok, "{:?}", cam.problems);
    assert!(cam.problems.is_empty(), "{:?}", cam.problems);
    assert!(
        cam.detail
            .starts_with("cam7.lan has no address here, never heard"),
        "{}",
        cam.detail
    );
}

/// The link `id` as `/api/status` writes it.
fn link_json(s: &HubState, id: &str) -> serde_json::Value {
    let v = serde_json::to_value(status(s)).unwrap();
    let links = v["links"].as_array().unwrap();
    links.iter().find(|l| l["id"] == id).unwrap().clone()
}

/// intercom#125: the contract's `links[].state`. `off` = what the leg reaches is not at this venue.
#[test]
fn only_a_camera_that_is_not_here_is_an_off_link_125() {
    // At the other venue: no address, never heard.
    let mut s = healthy();
    s.participants[0].last_rx_age_ms = None;
    let s = without_an_address(s);
    assert_eq!(link_json(&s, "cam7")["state"], "off");
    assert_eq!(link_json(&s, "fohabl")["state"], "on", "a program feed");

    // It got an address: on again, although its microphone never sent.
    let mut here = s.clone();
    here.attach_return_addrs(vec![(
        0,
        intercom_hub::return_addr::ReturnAddrState {
            addr: Some("10.77.9.67:6980".parse().unwrap()),
            source: intercom_hub::return_addr::ReturnSource::Configured,
        },
    )]);
    assert_eq!(link_json(&here, "cam7")["state"], "on");

    // Heard once and silent for ten minutes, even without an address: on, with its real health.
    let mut silent = healthy();
    silent.participants[0].last_rx_age_ms = Some(600_000);
    let l = link_json(&without_an_address(silent), "cam7");
    assert_eq!(l["state"], "on");
    assert_eq!(l["health"], "warn");

    // Its packets arrive but none is usable: it is here, and broken.
    let mut garbled = s.clone();
    garbled.participants[0].decode_rejects = Some(3);
    let mut other_rate = s.clone();
    other_rate.participants[0].rate_rejects = Some(3);
    for s in [garbled, other_rate] {
        let l = link_json(&s, "cam7");
        assert_eq!(l["state"], "on");
        assert_eq!(l["health"], "warn");
    }

    // Another output without an address is a fault, never off.
    let mut other = s.clone();
    other.participants[0].role = "program_ref".to_string();
    let l = link_json(&other, "cam7");
    assert_eq!(l["state"], "on");
    assert_eq!(l["health"], "warn");
}

#[test]
fn a_heard_camera_without_an_address_warns() {
    // Its packets arrive (an address is learned only from a steady source), so it is here and gets
    // no mix back: a fault.
    assert_eq!(
        link(&status(&without_an_address(healthy())), "cam7").problems,
        ["no address to send cam7's mix to"]
    );
}

#[test]
fn another_vban_output_without_an_address_warns() {
    let mut s = healthy();
    s.participants[0].role = "program_ref".to_string();
    assert_eq!(
        link(&status(&without_an_address(s)), "cam7").problems,
        ["no address to send cam7's mix to"]
    );
}

#[test]
fn a_phone_losing_frames_warns_its_link() {
    let shared = Arc::new(WebrtcShared::new("0.0.0.0:6992".into(), vec![], 16));
    shared.publish_phones(vec![phone("a1b2c3d4", "Jozef", true, "completed")]);
    let mut s = healthy();
    s.webrtc = Some(WebrtcStateRef(shared.clone()));
    let st = rising(s, |_| {
        let mut p = phone("a1b2c3d4", "Jozef", true, "completed");
        p.rx_lost_frames = 4;
        shared.publish_phones(vec![p]);
    });
    let l = link(&st, "phone-a1b2c3d4");
    assert_eq!(l.health, Health::Warn);
    assert!(l.problems[0].contains("frames lost"), "{:?}", l.problems);
}

#[test]
fn the_run_id_is_random_per_board() {
    let a = StatusBoard::new();
    let b = StatusBoard::new();
    assert_eq!(a.run_id().len(), 32);
    assert!(a.run_id().bytes().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(a.run_id(), b.run_id());
}

#[tokio::test]
async fn get_api_status_serves_the_contract() {
    let (_tx, rx) = watch::channel(Arc::new(healthy()));
    let board = Arc::new(StatusBoard::new());
    let run_id = board.run_id().to_string();
    let app = router(AppState {
        live: rx,
        // No key file: TURN off (this test never reads /api/ice).
        turn: Arc::new(TurnMinter::load(
            None,
            std::path::Path::new("/nonexistent/turn.toml"),
            "http://127.0.0.1:9/keys",
        )),
        status: board,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let r = reqwest::get(format!("http://{addr}/api/status"))
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["cache-control"], "no-store");
    let v: Value = r.json().await.unwrap();
    eprintln!("{}", serde_json::to_string_pretty(&v).unwrap());
    assert_eq!(v["app"], "intercom-hub");
    assert_eq!(v["version"], "1.9.49");
    assert_eq!(v["run_id"], run_id.as_str());
    assert_eq!(v["health"], "ok");
    assert_eq!(v["problems"], serde_json::json!([]));
    assert_eq!(v["links"][0]["id"], "cam7");
    assert_eq!(v["links"][0]["direction"], "both");
    assert_eq!(v["links"][0]["health"], "ok");
    assert_eq!(v["links"][1]["direction"], "up");
    // The same run id on the next read; /api/state unchanged beside it.
    let again: Value = reqwest::get(format!("http://{addr}/api/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(again["run_id"], run_id.as_str());
    let state: Value = reqwest::get(format!("http://{addr}/api/state"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(state.get("health").is_none() && state["participants"][0].get("in_channels").is_none());
}

#[test]
fn the_hubs_own_device_ends_are_bad_on_their_link() {
    use intercom_hub::state::{AlsaLegState, AlsaSideState};
    // A card on the box with its capture side down.
    let mut s = healthy();
    s.participants[0].adapter = "alsa".to_string();
    s.participants[0].alsa = Some(AlsaLegState {
        card: "M4".to_string(),
        pcm: "hw:CARD=M4,DEV=0".to_string(),
        present: true,
        playback: Some(AlsaSideState {
            state: "ready",
            format: Some("S32_LE"),
            hw_channels: 4,
            running: true,
            xruns: 0,
            spawns: 1,
        }),
        capture: Some(AlsaSideState {
            state: "card busy",
            format: None,
            hw_channels: 4,
            running: false,
            xruns: 0,
            spawns: 3,
        }),
        alsa_period_frames: 256,
        alsa_buffer_frames: 512,
    });
    let st = status(&s);
    let l = link(&st, "cam7");
    assert_eq!((l.kind.as_str(), l.health), ("alsa", Health::Bad));
    assert_eq!(l.problems, ["capture: card busy"]);
    assert_eq!(l.detail, "card M4 (hw:CARD=M4,DEV=0) · 0 dBFS");

    // A PipeWire sink whose pipe ran dry: a warning, not a broken end.
    let mut s = healthy();
    s.participants[0].adapter = "pipewire".to_string();
    s.participants[0].local_audio = Some(Default::default());
    let st = rising(s, |s| {
        s.participants[0].local_audio.as_mut().unwrap().pipe_refills += 1
    });
    let l = link(&st, "cam7");
    assert_eq!((l.kind.as_str(), l.health), ("pipewire", Health::Warn));
    assert!(l.problems[0].contains("ran dry"), "{:?}", l.problems);
}

// --- intercom#69 line A: the Dante links, map_node, the level / latency / loss detail ---

fn rx_row(
    rx: usize,
    name: &str,
    tx_channel: &str,
    tx_device: &str,
    state: &'static str,
) -> intercom_hub::dlink_leg::DlinkRxFacet {
    intercom_hub::dlink_leg::DlinkRxFacet {
        rx,
        name: name.to_string(),
        tx_channel: Some(tx_channel.to_string()),
        tx_device: Some(tx_device.to_string()),
        status: Some(if state == "connected" {
            "Receiving"
        } else {
            "Tx fail"
        }),
        state: Some(state),
        flow: Some(1),
        packets: 10,
        written: 10,
    }
}

/// strih-snv's matrix with the Dante device up and Dante Controller's live subscriptions.
fn snv_running(rows: Vec<intercom_hub::dlink_leg::DlinkRxFacet>) -> HubState {
    let m = Matrix::from_toml(include_str!("../../../intercom.strih-snv.toml")).unwrap();
    let mut s = HubState::snapshot(&m, "v", &[]);
    s.mix_thread_sched = Some("SCHED_FIFO 10".to_string());
    s.memory_locked = Some(true);
    let p = s
        .participants
        .iter_mut()
        .find(|p| p.adapter == "dlink")
        .unwrap();
    let d = p.dlink.as_mut().unwrap();
    d.facet.running = true;
    d.facet.rx = rows;
    p.level_dbfs = -18.4;
    s
}

#[test]
fn the_dante_leg_is_one_link_per_far_end_device_named_as_dante_shows_it() {
    // The live subscriptions win over the TOML's: Dante Controller moved GUIDE to another device.
    let s = snv_running(vec![
        rx_row(
            1,
            "REPRO L",
            "Repro 0db L",
            "master-asio-dante",
            "connected",
        ),
        rx_row(
            2,
            "REPRO R",
            "Repro 0db R",
            "master-asio-dante",
            "connected",
        ),
        rx_row(3, "CLICK 3doba", "Click 3doba", "band-snv", "connected"),
        rx_row(4, "GUIDE", "Guide", "foh-card-snv", "error"),
    ]);
    let st = status(&s);
    let dante: Vec<(&str, &str)> = st
        .links
        .iter()
        .filter(|l| l.kind == "dante")
        .map(|l| (l.id.as_str(), l.to.as_str()))
        .collect();
    assert_eq!(
        dante,
        [
            ("foh_dante/master-asio-dante", "master-asio-dante"),
            ("foh_dante/band-snv", "band-snv"),
            ("foh_dante/foh-card-snv", "foh-card-snv"),
        ],
        "never the participant name"
    );
    assert_eq!(st.health, Health::Ok, "{:?}", st.problems);
    let master = link(&st, "foh_dante/master-asio-dante");
    assert_eq!(master.health, Health::Ok);
    // Several devices feed one participant: its one level is no single device's, so no dBFS;
    // the latency (the Dante latency the device plays out at) is `latency_ms` (intercom#73).
    assert_eq!(
        master.detail,
        "REPRO L, REPRO R -> device strih-snv-intercom on enp7s0.70"
    );
    assert!(master.latency_ms.is_some());
    let guide = link(&st, "foh_dante/foh-card-snv");
    assert_eq!(guide.health, Health::Warn);
    assert_eq!(guide.problems, ["rx 4 (GUIDE) from Guide: Tx fail"]);
}

#[test]
fn one_far_end_device_carries_the_legs_level_and_dante_latency() {
    let s = snv_running(vec![rx_row(
        1,
        "REPRO L",
        "Repro 0db L",
        "master-asio-dante",
        "connected",
    )]);
    let latency_ms = s
        .participants
        .iter()
        .find(|p| p.adapter == "dlink")
        .and_then(|p| p.dlink.as_ref())
        .and_then(|d| d.latency)
        .unwrap()
        .latency_ns as f64
        / 1e6;
    let st = status(&s);
    let l = link(&st, "foh_dante/master-asio-dante");
    assert_eq!(
        l.detail,
        "REPRO L -> device strih-snv-intercom on enp7s0.70 · -18 dBFS"
    );
    // intercom#73: the latency is the number, not text in `detail`.
    assert_eq!(l.latency_ms, Some((latency_ms * 100.0).round() / 100.0));
}

#[test]
fn a_dante_device_with_no_subscription_keeps_one_link_on_its_map_node() {
    let toml = include_str!("../../../intercom.strih-snv.toml");
    // No declared subscription and no live one: the participant link stays, `to` = map_node.
    let mut cut = String::new();
    let mut skip = false;
    for line in toml.lines() {
        if line.starts_with("[[dlink.subscribe]]") {
            skip = true;
            continue;
        }
        if skip && line.starts_with('[') {
            skip = false;
        }
        if skip {
            continue;
        }
        cut.push_str(line);
        cut.push('\n');
        if line == r#"adapter = "dlink""# {
            cut.push_str("map_node = \"strih-snv-intercom\"\n");
        }
    }
    let m = Matrix::from_toml(&cut).unwrap();
    let s = HubState::snapshot(&m, "v", &[]);
    let st = status(&s);
    let l = link(&st, "foh_dante");
    assert_eq!(
        (l.kind.as_str(), l.to.as_str()),
        ("dante", "strih-snv-intercom")
    );
}

#[test]
fn map_node_sets_the_links_to_and_defaults_to_the_name() {
    let toml = TOML.replace(
        "host = \"fohabl.lan\"",
        "host = \"fohabl.lan\"\nmap_node = \"MAP-NODE-X\"",
    );
    let m = Matrix::from_toml(&toml).unwrap();
    let live = RuntimeStats {
        last_rx_age_ms: Some(1),
        ..Default::default()
    };
    let s = HubState::snapshot(&m, "v", &[live.clone(), live, Default::default()]);
    let st = status(&s);
    assert_eq!(link(&st, "fohabl").to, "MAP-NODE-X");
    assert_eq!(
        link(&st, "fohabl").id,
        "fohabl",
        "the id stays the participant"
    );
    assert_eq!(link(&st, "cam7").to, "cam7");
    // /api/state does not carry it (camera-box reads that unchanged).
    let v = serde_json::to_value(&s).unwrap();
    assert!(v["participants"][1].get("map_node").is_none());
}

#[test]
fn a_blank_or_padded_map_node_fails_the_load() {
    for bad in ["\"\"", "\"  \"", "\" cam7\"", "\"cam7 \""] {
        let toml = TOML.replace(
            "host = \"fohabl.lan\"",
            &format!("host = \"fohabl.lan\"\nmap_node = {bad}"),
        );
        let e = Matrix::from_toml(&toml).unwrap_err().to_string();
        assert!(e.contains("fohabl") && e.contains("map_node"), "{bad}: {e}");
    }
}

#[test]
fn the_detail_carries_level_dbfs_and_a_phones_loss_and_the_latency_is_a_number() {
    use intercom_hub::state::JitterFacet;
    let mut s = healthy();
    s.participants[0].level_dbfs = -18.2;
    s.participants[0].jitter = Some(JitterFacet {
        target_frames: 768,
        depth_frames: 0,
        depth_min_frames: 0,
        rate_ppm: 0.0,
        rate_fit_ppm: None,
        asrc_phase_frames: 0.0,
        resyncs: 0,
        stalls: 0,
        primed: true,
    });
    let st = status(&s);
    assert_eq!(
        link(&st, "cam7").detail,
        "cam7.lan rx ?/s tx ?/s · -18 dBFS"
    );
    // intercom#73: the buffer latency is the number `latency_ms`.
    assert_eq!(link(&st, "cam7").latency_ms, Some(16.0));
    // An output-only leg shows what the hub sends it; nothing measured = nothing shown.
    let mut s = healthy();
    s.participants[0].in_channels = 0;
    s.participants[0].out_level_dbfs = Some(-24.0);
    assert_eq!(
        status(&s).links[0].detail,
        "cam7.lan rx ?/s tx ?/s · -24 dBFS"
    );
    s.participants[0].out_level_dbfs = None;
    assert_eq!(status(&s).links[0].detail, "cam7.lan rx ?/s tx ?/s");

    // A phone: its lost frames over its session.
    let shared = Arc::new(WebrtcShared::new("0.0.0.0:6992".into(), vec![], 16));
    let mut p = phone("aaaaaaaa", "Jozef", true, "connected");
    p.rx_packets = 995;
    p.rx_lost_frames = 5;
    shared.publish_phones(vec![p]);
    let mut s = healthy();
    s.webrtc = Some(WebrtcStateRef(shared));
    let st = status(&s);
    assert!(
        link(&st, "phone-aaaaaaaa").detail.ends_with(" · loss 0.5%"),
        "{}",
        link(&st, "phone-aaaaaaaa").detail
    );
}
