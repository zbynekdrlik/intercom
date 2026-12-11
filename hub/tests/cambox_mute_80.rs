//! intercom#80: the cutter switches a cameraman's mic OFF from the level page. The hub sends the
//! camera box a VBAN TEXT `mute` (three copies, one id) to the camera's current return address
//! with its return stream name; `/api/levels` says which camera's mic is live.

use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use intercom_hub::cambox_mute::{
    command_id, mic_live, mute_packet, send_mute, Cameras, MuteRefusal, MuteTarget, MIC_LIVE_MS,
    MUTE_COMMAND, MUTE_GAP, MUTE_REPEATS,
};
use intercom_hub::dante_guard::DanteGuard;
use intercom_hub::levels_http::{control_router, ControlState};
use intercom_hub::matrix::Matrix;
use intercom_hub::return_addr::ReturnAddrs;
use intercom_hub::state::{HubState, RuntimeStats};
use intercom_vban::VbanText;

const TOML: &str = r#"
[hub]
bind = "0.0.0.0:8790"
vban_bind = "0.0.0.0:6980"
sample_rate = 48000
block_frames = 4

[[participant]]
name = "cam1"
role = "cambox"
adapter = "vban"
host = "cam1.lan"
in_stream = "cam1"
out_stream = "cam1"
in_channels = 1
out_channels = 1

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
out_stream = "cam2-ret"
in_channels = 1
out_channels = 1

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

fn matrix() -> Matrix {
    Matrix::from_toml(TOML).unwrap()
}

/// The return-address table with cam1 at `cam1` and cam2 unresolved (slots 0 and 1).
fn table(m: &Matrix, cam1: Option<SocketAddr>) -> Arc<Mutex<ReturnAddrs>> {
    Arc::new(Mutex::new(ReturnAddrs::new(
        m.participants.len(),
        vec![
            (m.id_of("cam1").unwrap(), "cam1".to_string(), cam1),
            (m.id_of("cam2").unwrap(), "cam2".to_string(), None),
        ],
    )))
}

/// A stand-in camera box: a UDP socket on its own loopback address.
fn camera_box(last_octet: u8) -> UdpSocket {
    let s = UdpSocket::bind(("127.80.0.".to_string() + &last_octet.to_string(), 0)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s
}

/// What arrived within `wait`: (bytes, arrival).
fn received(s: &UdpSocket, wait: Duration) -> Vec<(Vec<u8>, Instant)> {
    s.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    let deadline = Instant::now() + wait;
    let mut out = Vec::new();
    let mut buf = [0u8; 2048];
    while Instant::now() < deadline {
        if let Ok((n, _)) = s.recv_from(&mut buf) {
            out.push((buf[..n].to_vec(), Instant::now()));
        }
    }
    out
}

#[test]
fn the_cameras_are_the_cambox_return_legs_in_slot_order() {
    let m = matrix();
    let cams = Cameras::from_matrix(&m, table(&m, None));
    let legs: Vec<(&str, usize, &str)> = cams
        .legs()
        .iter()
        .map(|l| (l.name.as_str(), l.slot, l.stream.as_str()))
        .collect();
    assert_eq!(legs, [("cam1", 0, "cam1"), ("cam2", 1, "cam2-ret")]);
}

#[test]
fn both_deployed_strih_hubs_can_mute_every_camera() {
    for toml in [
        include_str!("../../intercom.strih-snv.toml"),
        include_str!("../../intercom.strih-pp.toml"),
    ] {
        let m = Matrix::from_toml(toml).unwrap();
        let cams = Cameras::from_matrix(&m, Default::default());
        let names: Vec<&str> = cams.legs().iter().map(|l| l.name.as_str()).collect();
        assert_eq!(
            names,
            ["cam1", "cam2", "cam3", "cam4", "cam5", "cam6", "cam7"]
        );
        for leg in cams.legs() {
            assert_eq!(leg.stream, leg.name, "a box listens to its own name");
        }
    }
    // The stream boxes have no cambox leg.
    for toml in [
        include_str!("../../intercom.stream-snv.toml"),
        include_str!("../../intercom.stream-pp.toml"),
    ] {
        let m = Matrix::from_toml(toml).unwrap();
        assert!(Cameras::from_matrix(&m, Default::default())
            .legs()
            .is_empty());
    }
}

#[test]
fn the_target_is_the_legs_current_return_address() {
    let m = matrix();
    let at: SocketAddr = "127.80.0.9:6980".parse().unwrap();
    let addrs = table(&m, Some(at));
    let cams = Cameras::from_matrix(&m, Arc::clone(&addrs));
    assert_eq!(
        cams.target("cam1"),
        Ok(MuteTarget {
            name: "cam1".into(),
            stream: "cam1".into(),
            addr: at
        })
    );
    assert_eq!(cams.target("cam2"), Err(MuteRefusal::Unresolved));
    assert_eq!(cams.target("prog"), Err(MuteRefusal::Unknown));
    assert_eq!(cams.target("cam9"), Err(MuteRefusal::Unknown));
    // The camera's stream arrived from a new address: the command follows it, like its audio.
    let cam2 = m.id_of("cam2").unwrap();
    addrs
        .lock()
        .unwrap()
        .learn(cam2, "127.80.0.10".parse().unwrap());
    assert_eq!(
        cams.target("cam2").unwrap().addr,
        "127.80.0.10:6980".parse::<SocketAddr>().unwrap()
    );
}

#[test]
fn a_mic_is_live_only_while_its_stream_arrives() {
    assert!(!mic_live(None), "never sent");
    assert!(mic_live(Some(0)));
    assert!(mic_live(Some(MIC_LIVE_MS - 1)));
    assert!(!mic_live(Some(MIC_LIVE_MS)), "muted: it sends nothing");
    let m = matrix();
    let mut stats = vec![RuntimeStats::default(); m.participants.len()];
    stats[m.id_of("cam1").unwrap()].last_rx_age_ms = Some(3);
    stats[m.id_of("cam2").unwrap()].last_rx_age_ms = Some(60_000);
    let mics =
        Cameras::from_matrix(&m, Default::default()).mics(&HubState::snapshot(&m, "t", &stats));
    let got: Vec<(&str, bool, Option<u64>)> = mics
        .iter()
        .map(|c| (c.name.as_str(), c.mic_live, c.last_rx_age_ms))
        .collect();
    assert_eq!(
        got,
        [("cam1", true, Some(3)), ("cam2", false, Some(60_000))]
    );
}

#[test]
fn the_command_is_a_text_mute_on_the_cameras_stream_with_its_id() {
    let target = MuteTarget {
        name: "cam2".into(),
        stream: "cam2-ret".into(),
        addr: "127.80.0.1:6980".parse().unwrap(),
    };
    let text = VbanText::decode(&mute_packet(&target, 77)).unwrap();
    assert_eq!(text.stream_name_str(), "cam2-ret");
    assert_eq!(text.frame_counter, 77);
    assert_eq!(text.body, MUTE_COMMAND);
    assert_eq!(MUTE_COMMAND, "mute", "the camera box matches it exactly");
    let a = command_id();
    std::thread::sleep(Duration::from_millis(3));
    assert_ne!(command_id(), a, "each click gets its own id");
}

#[tokio::test]
async fn the_command_goes_three_times_with_one_id_a_gap_apart() {
    let cam = camera_box(1);
    let target = MuteTarget {
        name: "cam1".into(),
        stream: "cam1".into(),
        addr: cam.local_addr().unwrap(),
    };
    let start = Instant::now();
    assert_eq!(
        send_mute(&target, 4242, MUTE_REPEATS, MUTE_GAP)
            .await
            .unwrap(),
        3
    );
    assert!(
        start.elapsed() >= MUTE_GAP * 2,
        "two gaps between three copies"
    );
    let got = tokio::task::spawn_blocking(move || received(&cam, Duration::from_millis(300)))
        .await
        .unwrap();
    assert_eq!(got.len(), MUTE_REPEATS);
    for (bytes, _) in &got {
        let text = VbanText::decode(bytes).unwrap();
        assert_eq!((text.frame_counter, text.body.as_str()), (4242, "mute"));
    }
}

struct Control {
    base: String,
}

async fn control(m: &Matrix, addrs: Arc<Mutex<ReturnAddrs>>, stats: &[RuntimeStats]) -> Control {
    // A watch receiver keeps the last value after its sender is gone.
    let (_tx, rx) = tokio::sync::watch::channel(Arc::new(HubState::snapshot(m, "t", stats)));
    let router = control_router(ControlState {
        levels: m.levels.clone(),
        live: rx,
        // Never written: no slider moves here.
        levels_file: std::env::temp_dir().join("intercom-mute-80-unused.toml"),
        cameras: Cameras::from_matrix(m, addrs),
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

#[tokio::test]
async fn the_route_sends_the_command_to_the_camera_and_answers_where_it_went() {
    let m = matrix();
    let cam = camera_box(2);
    let at = cam.local_addr().unwrap();
    let c = control(&m, table(&m, Some(at)), &[]).await;
    let (status, body) = post(&c, "/api/cambox/cam1/mute", "{}").await;
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["camera"], "cam1");
    assert_eq!(v["stream"], "cam1");
    assert_eq!(v["to"], at.to_string());
    assert_eq!(v["sent"], 3);
    let got = tokio::task::spawn_blocking(move || received(&cam, Duration::from_millis(300)))
        .await
        .unwrap();
    assert_eq!(got.len(), 3, "three copies reached the camera");
    let ids: Vec<u32> = got
        .iter()
        .map(|(b, _)| VbanText::decode(b).unwrap().frame_counter)
        .collect();
    assert!(ids.iter().all(|&id| id == ids[0]), "one command: {ids:?}");
    assert!(got
        .iter()
        .all(|(b, _)| VbanText::decode(b).unwrap().body == "mute"));
}

#[tokio::test]
async fn the_route_refuses_an_unknown_camera_an_unknown_address_and_a_bad_body() {
    let m = matrix();
    let cam = camera_box(3);
    let c = control(&m, table(&m, Some(cam.local_addr().unwrap())), &[]).await;
    let (status, body) = post(&c, "/api/cambox/cam9/mute", "{}").await;
    assert_eq!(
        (status, body.as_str()),
        (404, "no camera 'cam9' on this hub")
    );
    let (status, _) = post(&c, "/api/cambox/prog/mute", "{}").await;
    assert_eq!(status, 404, "a program feed is no camera");
    let (status, body) = post(&c, "/api/cambox/cam2/mute", "{}").await;
    assert_eq!(status, 503);
    assert!(body.contains("its address is unknown"), "{body}");
    let (status, _) = post(&c, "/api/cambox/cam1/mute", r#"{"unmute":true}"#).await;
    assert_eq!(status, 400, "only {{}}: there is no unmute");
    let r = reqwest::Client::new()
        .post(format!("{}/api/cambox/cam1/mute", c.base))
        .header("content-type", "text/plain")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 400, "a form-style POST is refused");
    let r = reqwest::Client::new()
        .post(format!("{}/api/cambox/cam1/mute", c.base))
        .header("content-type", "application/json")
        .header("origin", "http://evil.example")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status().as_u16(),
        403,
        "the loopback guard covers the route"
    );
    // None of those reached the camera.
    let got = tokio::task::spawn_blocking(move || received(&cam, Duration::from_millis(200)))
        .await
        .unwrap();
    assert!(got.is_empty(), "{} packets", got.len());
}

#[tokio::test]
async fn the_levels_api_says_which_cameras_mic_is_live() {
    let m = matrix();
    let mut stats = vec![RuntimeStats::default(); m.participants.len()];
    stats[m.id_of("cam2").unwrap()].last_rx_age_ms = Some(2);
    let c = control(&m, table(&m, None), &stats).await;
    let v: serde_json::Value = reqwest::get(format!("{}/api/levels", c.base))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // intercom#53 added each camera's `headset` proof beside the #80 fields (additive): the #80
    // fields stay exactly these; neither camera has reported, so both read `no_proof`.
    let mut cameras = v["cameras"].clone();
    for cam in cameras.as_array_mut().unwrap() {
        let headset = cam.as_object_mut().unwrap().remove("headset").unwrap();
        assert_eq!(headset["state"], "no_proof");
    }
    assert_eq!(
        cameras,
        serde_json::json!([
            {"name": "cam1", "mic_live": false, "last_rx_age_ms": null},
            {"name": "cam2", "mic_live": true, "last_rx_age_ms": 2}
        ])
    );
}

#[tokio::test]
async fn a_hub_with_no_camera_leaves_the_levels_api_as_it_was() {
    let m = matrix();
    let router = control_router(ControlState {
        levels: m.levels.clone(),
        live: tokio::sync::watch::channel(Arc::new(HubState::snapshot(&m, "t", &[]))).1,
        levels_file: std::env::temp_dir().join("intercom-mute-80-unused.toml"),
        cameras: Cameras::default(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(intercom_hub::http_serve::serve(
        listener,
        router,
        DanteGuard::new(None, Vec::new()),
        std::future::pending(),
    ));
    let v: serde_json::Value = reqwest::get(format!("http://{addr}/api/levels"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v.get("cameras").is_none(), "{v}");
    assert!(!v["levels"].as_array().unwrap().is_empty());
}
