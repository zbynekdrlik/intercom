//! intercom#121: the program `intercom-phone` against a real hub with a picture. A test binary of its
//! own, for the reason in `picture_103.rs`.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use intercom_hub::phone_access::{now_s, Access, DeviceKey, PhoneAccess};
use intercom_hub::picture_leg::start_picture;
use intercom_hub::webrtc_signal::RateLimiter;

#[path = "it/picture_source/mod.rs"]
mod picture_source;
#[path = "it/webrtc_phone/mod.rs"]
mod webrtc_phone;
use picture_source::{until, Source};
use webrtc_phone::{start_hub_picture, Hub};

/// One test at a time: each one is a hub, a picture and the program in a debug build, and side by side
/// they wait for a core, which the hub takes for a weak line and sends the small picture.
static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn hub(socket: &Path, access: Option<PhoneAccess>) -> Hub {
    // three calls, and no more: a call again must take the place of the one before
    let rate = RateLimiter::new(3.0, 0.0);
    start_hub_picture(
        4,
        Some(rate),
        access,
        Some(start_picture(socket.to_path_buf())),
    )
    .await
}

/// `intercom-phone` as the rig's test starts it (intercom#121).
struct Program {
    child: std::process::Child,
    started: Instant,
}

impl Program {
    fn start(hub: &Hub, key: &Path, phones: usize, seconds: u64) -> Self {
        let child = std::process::Command::new(env!("CARGO_BIN_EXE_intercom-phone"))
            .args(["--hub", &hub.base, "--name", "load"])
            .args(["--phones", &phones.to_string()])
            .args(["--seconds", &seconds.to_string()])
            .arg("--key-file")
            .arg(key)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let started = Instant::now();
        Self { child, started }
    }

    fn term(&self) {
        let pid = self.child.id().to_string();
        let sent = std::process::Command::new("kill").arg(pid).status();
        assert!(sent.unwrap().success());
    }

    async fn end(self) -> Ended {
        let wait = tokio::task::spawn_blocking(move || self.child.wait_with_output());
        let limit = tokio::time::timeout(Duration::from_secs(60), wait);
        let out = limit.await.expect("it ends").unwrap().unwrap();
        Ended {
            code: out.status.code(),
            after: self.started.elapsed(),
            lines: String::from_utf8(out.stdout)
                .unwrap()
                .lines()
                .map(str::to_string)
                .collect(),
            log: String::from_utf8(out.stderr).unwrap(),
        }
    }
}

#[derive(Debug)]
struct Ended {
    code: Option<i32>,
    after: Duration,
    lines: Vec<String>,
    log: String,
}

impl Ended {
    fn figure(&self, line: usize, name: &str) -> u64 {
        let mut parts = self.lines[line]
            .split(' ')
            .filter_map(|p| p.split_once('='));
        let (_, value) = parts.find(|(n, _)| *n == name).unwrap();
        value.parse().unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_phone_program_takes_the_large_picture_on_every_phone_and_leaves() {
    let _alone = ALONE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("p.sock");
    let _source = Source::start(&socket);
    let hub = hub(&socket, None).await;
    let program = Program::start(&hub, &dir.path().join("state/key"), 2, 6);
    until("both phones' silence", 5, || {
        let phones = hub.shared.phones();
        phones.len() == 2 && phones.iter().all(|p| p.rx_packets > 50)
    })
    .await;
    assert!(hub.shared.phones().iter().all(|p| !p.mic_active));
    let ended = program.end().await;
    assert_eq!((ended.code, ended.lines.len()), (Some(0), 2), "{ended:?}");
    for phone in 0..2 {
        assert_eq!(ended.figure(phone, "phone"), phone as u64 + 1);
        assert!(ended.figure(phone, "pictures") > 120, "{ended:?}");
        assert!(ended.figure(phone, "sound") > 200, "{ended:?}");
        assert!(ended.figure(phone, "video_kbps") > 3_000, "{ended:?}");
        for none in ["skipped", "lost_packets", "reconnects"] {
            assert_eq!(ended.figure(phone, none), 0, "{none}: {ended:?}");
        }
    }
    until("their places are free", 2, || {
        hub.shared.phones().is_empty()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_phone_program_fails_when_no_picture_comes() {
    let _alone = ALONE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    // a hub that offers a picture, and nobody makes one
    let hub = hub(&dir.path().join("p.sock"), None).await;
    let program = Program::start(&hub, &dir.path().join("key"), 2, 60);
    let ended = program.end().await;
    assert_eq!(ended.code, Some(1), "{ended:?}");
    assert!((5..9).contains(&ended.after.as_secs()), "{ended:?}");
    assert!(ended.log.contains("no picture within 5 s"), "{ended:?}");
    assert_eq!(ended.lines.len(), 2, "{ended:?}");
    assert_eq!(ended.figure(0, "pictures"), 0);
    assert!(ended.figure(0, "sound") > 100, "{ended:?}");
    until("their places are free", 2, || {
        hub.shared.phones().is_empty()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_phone_program_fails_when_it_is_stopped_before_a_picture() {
    let _alone = ALONE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(&dir.path().join("p.sock"), None).await;
    let ended = Program::start(&hub, &dir.path().join("key"), 1, 2)
        .end()
        .await;
    assert_eq!((ended.code, ended.lines.len()), (Some(1), 1), "{ended:?}");
    assert!(ended.log.contains("stopped before the first picture"));

    // a cutter who does not answer
    let access = PhoneAccess::load(dir.path().join("phones.json"), None);
    let asked = self::hub(&dir.path().join("p.sock"), Some(access.clone())).await;
    let program = Program::start(&asked, &dir.path().join("key"), 1, 60);
    until("the cutter is asked", 5, || {
        !access.view(now_s()).waiting.is_empty()
    })
    .await;
    program.term();
    let ended = program.end().await;
    assert_eq!(ended.code, Some(1), "{ended:?}");
    assert!(ended.log.contains("stopped before the cutter approved it"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hub_that_refuses_is_named_and_not_flooded() {
    let _alone = ALONE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("key");
    // a file that broke: no key in it
    std::fs::write(&key, "").unwrap();
    let access = PhoneAccess::load(dir.path().join("phones.json"), Some(i64::MAX));
    let hub = start_hub_picture(4, Some(RateLimiter::new(0.0, 0.0)), Some(access), None).await;
    let ended = Program::start(&hub, &key, 1, 60).end().await;
    assert_eq!(ended.code, Some(1), "{ended:?}");
    assert!(ended.after < Duration::from_secs(6), "{ended:?}");
    let (_, why) = ended.log.split_once("Error: ").unwrap();
    assert!(why.contains("429"), "{ended:?}");
    let refused = hub.shared.offers_refused.load(Ordering::Relaxed);
    assert!((2..=5).contains(&refused), "{refused} offers");
    assert_eq!(std::fs::read_to_string(&key).unwrap().trim().len(), 64);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_phone_program_is_approved_once_calls_again_and_ends_on_term() {
    let _alone = ALONE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("p.sock");
    let _source = Source::start(&socket);
    let access = PhoneAccess::load(dir.path().join("phones.json"), None);
    let hub = hub(&socket, Some(access.clone())).await;
    let key_file = dir.path().join("key");
    std::fs::write(&key_file, "broken").unwrap();
    let approve = || {
        let asked = access.view(now_s()).waiting;
        let yes = asked
            .first()
            .and_then(|q| access.decide(&q.id, true, now_s()));
        yes.map(|save| access.write(save)).is_some()
    };

    let program = Program::start(&hub, &key_file, 2, 60);
    until("the cutter is asked", 5, || {
        !access.view(now_s()).waiting.is_empty()
    })
    .await;
    assert_eq!(access.view(now_s()).waiting[0].name, "load");
    assert!(approve());
    let connected = || {
        let phones = hub.shared.phones();
        phones.iter().filter(|p| p.connected).count() == 2
    };
    until("both call", 8, connected).await;
    let mode = std::os::unix::fs::MetadataExt::mode(&key_file.metadata().unwrap());
    assert_eq!(mode & 0o777, 0o600);

    // both calls end at the hub, the approval stays
    tokio::time::sleep(Duration::from_secs(1)).await;
    let listed = access.view(now_s()).phones;
    assert_eq!(listed.len(), 1, "one key for all its phones");
    let (sessions, save) = access.remove(&listed[0].id, now_s()).unwrap();
    access.write(save);
    let key = std::fs::read_to_string(&key_file).unwrap();
    let key = DeviceKey::from_cookies(Some(&format!("interkom_device={}", key.trim()))).unwrap();
    let asked = access.ask(&key, "load", "127.0.0.1", now_s());
    assert!(asked == Access::Waiting && approve());
    assert_eq!(sessions.len(), 2);
    for session in sessions {
        hub.leg.close(session).await.unwrap();
    }
    until("both call again", 12, connected).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    program.term();
    let ended = program.end().await;
    assert_eq!((ended.code, ended.lines.len()), (Some(0), 2), "{ended:?}");
    assert_eq!(ended.figure(0, "reconnects"), 1, "{ended:?}");
    assert_eq!(ended.figure(1, "reconnects"), 1, "{ended:?}");
    assert!(ended.figure(0, "longest_pause_ms") > 900, "{ended:?}");

    // the next run is known
    let ended = Program::start(&hub, &key_file, 1, 2).end().await;
    assert_eq!(ended.code, Some(0), "{ended:?}");
    assert!(ended.figure(0, "pictures") > 20, "{ended:?}");
    assert!(access.view(now_s()).waiting.is_empty());
}
