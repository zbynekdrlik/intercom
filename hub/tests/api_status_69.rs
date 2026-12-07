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
fn a_silent_cambox_warns_its_link_never_the_hub() {
    let mut s = healthy();
    s.participants[0].last_rx_age_ms = Some(42_000);
    let st = status(&s);
    assert_eq!(
        st.health,
        Health::Ok,
        "a muted cambox is normal: {:?}",
        st.problems
    );
    let cam = link(&st, "cam7");
    assert_eq!(cam.health, Health::Warn);
    assert_eq!(cam.problems, ["no audio from cam7 for 42 s"]);

    // At the threshold it is live, one ms past it silent.
    s.participants[0].last_rx_age_ms = Some(LINK_SILENT_MS);
    assert_eq!(link(&status(&s), "cam7").health, Health::Ok);
    s.participants[0].last_rx_age_ms = Some(LINK_SILENT_MS + 1);
    assert_eq!(link(&status(&s), "cam7").health, Health::Warn);
    s.participants[0].last_rx_age_ms = Some(1);

    // Never heard since the start.
    s.participants[1].last_rx_age_ms = None;
    let foh = status(&s);
    assert_eq!(
        link(&foh, "fohabl").problems,
        ["no audio from fohabl since the hub started"]
    );
    assert_eq!(foh.health, Health::Ok);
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
    assert_eq!(link(&st, "cam7").detail, "cam7.lan rx ?/s tx ?/s");
    s.participants[0].rx_packets = 1375;
    s.participants[0].tx_packets = 687;
    s.participants[0].underruns = 2;
    let st = hub_status(&s, "r", &mut w, t0 + Duration::from_secs(1));
    let cam = link(&st, "cam7");
    assert_eq!(cam.detail, "cam7.lan rx 375/s tx 187/s");
    assert_eq!(cam.health, Health::Warn);
    assert_eq!(cam.problems, ["dropouts: underruns rising (2)"]);
    assert_eq!(st.health, Health::Ok);
}

#[test]
fn the_dante_device_down_makes_the_hub_bad() {
    let m = Matrix::from_toml(include_str!("../../intercom.strih-snv.toml")).unwrap();
    let mut s = HubState::snapshot(&m, "v", &[]);
    s.mix_thread_sched = Some("SCHED_FIFO 10".to_string());
    s.memory_locked = Some(true);
    let st = status(&s);
    let dante = link(&st, "foh_dante");
    assert_eq!(
        (dante.kind.as_str(), dante.direction),
        ("dante", Direction::Up)
    );
    assert_eq!(dante.health, Health::Bad);
    assert_eq!(st.health, Health::Bad);
    assert!(
        st.problems
            .iter()
            .any(|p| p == "the hub's Dante device strih-snv-intercom is not running"),
        "{:?}",
        st.problems
    );
    // The deployed matrix: every leg that holds a connection, no unrouted `mbc`, no `none` leg,
    // the phones only as phones.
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
    want.extend([
        ("fohabl", "vban", Direction::Up),
        ("lv1", "vban", Direction::Up),
        ("cutters", "alsa", Direction::Both),
        ("foh_dante", "dante", Direction::Up),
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
    s.video = Some(intercom_hub::ndi_video::VideoStats {
        source: "STRIH-SNV (interkom)".to_string(),
        connected: false,
        fps_actual: 0.0,
        last_frame_age_ms: None,
        frames: 0,
        last_error: None,
    });
    assert_eq!(
        status(&s).health,
        Health::Ok,
        "between two connects, no error: fine"
    );
    s.video.as_mut().unwrap().last_error = Some("source not found".to_string());
    let st = status(&s);
    assert_eq!(st.health, Health::Warn);
    assert_eq!(
        st.problems,
        ["picture from STRIH-SNV (interkom): source not found"]
    );
}

#[test]
fn a_vban_output_without_an_address_warns() {
    let mut s = healthy();
    s.attach_return_addrs(vec![(
        0,
        intercom_hub::return_addr::ReturnAddrState {
            addr: None,
            source: intercom_hub::return_addr::ReturnSource::Unresolved,
        },
    )]);
    let cam = status(&s);
    assert_eq!(
        link(&cam, "cam7").problems,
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
        video: None,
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
    use intercom_hub::state::{AlsaLegState, AlsaSideState, HdmiLegState};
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
    assert_eq!(l.detail, "card M4 (hw:CARD=M4,DEV=0)");

    // An HDMI connector that does not resolve.
    let mut s = healthy();
    s.participants[0].adapter = "alsa_hdmi".to_string();
    s.participants[0].hdmi = Some(HdmiLegState {
        connector: "HDMI-A-1".to_string(),
        resolved: false,
        hw: None,
        reason: "no HDMI PCM matched",
        running: false,
        resolves: 1,
        xruns: 0,
        alsa_buffer_frames: 256,
        alsa_period_frames: 256,
    });
    let l = status(&s).links.remove(0);
    assert_eq!((l.kind.as_str(), l.health), ("hdmi", Health::Bad));
    assert_eq!(l.problems, ["HDMI HDMI-A-1: no HDMI PCM matched"]);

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
