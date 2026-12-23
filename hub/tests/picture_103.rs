//! intercom#103: the phones' picture, from `intercom-picture`'s socket through the hub into a
//! phone's call. The phones are str0m peers over real UDP; the pictures are plain bytes with their
//! number inside, so a test sees which ones arrived.
//!
//! A test binary of its own, because cargo runs those one after another: among the 700 tests of `it`
//! the phones' threads wait for a core, and the hub rightly takes that for a weak line.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use intercom_hub::matrix::Matrix;
use intercom_hub::picture_leg::{start_picture, PictureShared};
use intercom_picture::server::PictureServer;
use intercom_picture::wire::{Picture, Status, Stream};

#[path = "it/webrtc_phone/mod.rs"]
mod webrtc_phone;
use webrtc_phone::{run_client_with, start_hub_picture, ClientOpts, Hub, Pictures};

const RATES: [u32; 2] = [4_000_000, 600_000];

/// A picture as an encoder writes it: a NAL of the right kind, the stream and the number in it.
fn nal(stream: Stream, number: u64, key: bool, len: usize) -> Vec<u8> {
    let mut v = vec![0, 0, 0, 1, if key { 0x65 } else { 0x41 }];
    v.push(stream.index() as u8 + 1);
    // seven bits a byte with the top one set: never a start code
    v.extend((0..5).map(|i| (number >> (7 * i)) as u8 | 0x80));
    v.resize(len.max(v.len()), 0xaa);
    v
}

/// What [`nal`] put into it: the stream, the number and whether it is a key picture.
fn read(data: &[u8]) -> (Stream, u64, bool) {
    assert_eq!(data[..4], [0, 0, 0, 1]);
    let number = (0..5)
        .map(|i| u64::from(data[6 + i] & 0x7f) << (7 * i))
        .sum();
    let stream = Stream::ALL[usize::from(data[5]) - 1];
    (stream, number, data[4] == 0x65)
}

/// Stands in for `intercom-picture`: both streams at their full rates, 30 a second.
struct Source {
    stop: Arc<AtomicBool>,
    /// Key pictures made, by stream.
    keys: Arc<[AtomicU64; 2]>,
}

impl Source {
    fn start(socket: &Path) -> Self {
        let server = PictureServer::bind(socket).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let keys = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
        let (s, k) = (stop.clone(), keys.clone());
        std::thread::spawn(move || {
            let every = Duration::from_nanos(1_000_000_000 / 30);
            let mut due = Instant::now();
            let (mut numbers, mut n) = ([0u64; 2], 0i64);
            while !s.load(Ordering::Relaxed) {
                due += every;
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                if n % 30 == 0 {
                    server.status(&Status {
                        source_live: true,
                        width: 1920,
                        height: 1080,
                        rates: RATES,
                        reason: None,
                    });
                }
                n += 1;
                for stream in Stream::ALL {
                    let i = stream.index();
                    if !server.watched(stream) {
                        numbers[i] = 0;
                        continue;
                    }
                    numbers[i] += 1;
                    let key = server.take_key(stream) || numbers[i] == 1;
                    k[i].fetch_add(u64::from(key), Ordering::Relaxed);
                    server.picture(Picture {
                        stream,
                        key,
                        number: numbers[i],
                        grid_ns: n * every.as_nanos() as i64,
                        data: nal(stream, numbers[i], key, RATES[i] as usize / 8 / 30),
                    });
                }
            }
        });
        Self { stop, keys }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The sound of a phone.
struct Heard {
    seconds: f64,
    /// Each packet's arrival and its own time in seconds.
    packets: Vec<(Instant, f64)>,
}

impl Heard {
    /// The share of the packets from `after` on that came more than `by` later than the quickest.
    fn late(&self, after: Duration, by: Duration) -> f64 {
        let start = self.packets[0].0;
        let took = |p: &(Instant, f64)| (p.0 - start).as_secs_f64() - p.1;
        let least = self.packets.iter().map(took).fold(f64::MAX, f64::min);
        let of: Vec<f64> = self
            .packets
            .iter()
            .filter(|p| p.0 - start >= after)
            .map(|p| took(p) - least)
            .collect();
        of.iter().filter(|l| **l > by.as_secs_f64()).count() as f64 / of.len() as f64
    }
}

struct Phone {
    got: Pictures,
    line: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    run: std::thread::JoinHandle<Heard>,
}

impl Phone {
    fn join(hub: &Hub, name: &str, line: u64) -> Self {
        let got = Arc::new(Mutex::new(Vec::new()));
        let line = Arc::new(AtomicU64::new(line));
        let stop = Arc::new(AtomicBool::new(false));
        let opts = ClientOpts {
            base: hub.base.clone(),
            display: name.to_string(),
            run_for: Duration::from_secs(120),
            stop: stop.clone(),
            picture: Some(got.clone()),
            line: line.clone(),
            ..Default::default()
        };
        let run = std::thread::spawn(move || {
            let (_, run) = run_client_with(opts);
            assert!(run.connected);
            Heard {
                seconds: run.received.len() as f64 / 48_000.0,
                packets: run.sound,
            }
        });
        Self {
            got,
            line,
            stop,
            run,
        }
    }

    fn pictures(&self) -> Vec<(Stream, u64, bool)> {
        let got = self.got.lock().unwrap();
        got.iter().map(|(_, d)| read(d)).collect()
    }

    /// The seconds of sound it heard.
    async fn leave(self) -> f64 {
        self.heard().await.seconds
    }

    async fn heard(self) -> Heard {
        self.stop.store(true, Ordering::Relaxed);
        let run = tokio::task::spawn_blocking(move || self.run.join().unwrap());
        run.await.unwrap()
    }
}

async fn hub(socket: &Path) -> (Hub, Arc<PictureShared>) {
    let feed = start_picture(socket.to_path_buf());
    let shared = feed.shared.clone();
    (start_hub_picture(4, None, None, Some(feed)).await, shared)
}

async fn until(what: &str, within: u64, mut yes: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(within);
    while !yes() {
        assert!(Instant::now() < end, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_phone_gets_the_large_picture_from_a_key_picture_on_without_a_gap() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("p.sock");
    let source = Source::start(&socket);
    let (hub, shared) = hub(&socket).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let s = shared.stats();
    assert!(s.connected && s.source_live && !s.live, "{s:?}");
    assert_eq!((s.pictures, s.rate, s.small_rate), (0, RATES[0], RATES[1]));

    let phones = [Phone::join(&hub, "cam1", 0), Phone::join(&hub, "cam2", 0)];
    for p in &phones {
        until("two seconds of pictures", 20, || p.pictures().len() >= 60).await;
    }
    for p in &phones {
        let got = p.pictures();
        assert!(got[0].2, "a key picture first");
        assert!(got.iter().all(|g| g.0 == Stream::Large));
        assert!(got.windows(2).all(|w| w[1].1 == w[0].1 + 1), "{got:?}");
    }
    let s = shared.stats();
    assert!(s.live && s.last_error.is_none(), "{s:?}");
    assert_eq!((s.phones_large, s.phones_small, s.phones_off), (2, 0, 0));
    // one for the start and at most one for the second phone
    assert!(source.keys[0].load(Ordering::Relaxed) <= 3);
    assert_eq!(source.keys[1].load(Ordering::Relaxed), 0);

    for p in phones {
        assert!(p.leave().await > 1.0, "the sound beside it");
    }
    until("nobody watches", 30, || !shared.stats().live).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_weak_line_gets_the_small_picture_and_keeps_its_sound() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("p.sock");
    let _source = Source::start(&socket);
    let (hub, shared) = hub(&socket).await;
    let good = Phone::join(&hub, "cam1", 0);
    let weak = Phone::join(&hub, "cam2", 1_500_000);
    until("the small one comes", 15, || {
        weak.pictures().last().is_some_and(|p| p.0 == Stream::Small)
    })
    .await;
    let s = shared.stats();
    assert_eq!((s.phones_large, s.phones_small, s.phones_off), (1, 1, 0));
    let from = weak.pictures().len();
    tokio::time::sleep(Duration::from_secs(4)).await;
    let small = weak.pictures().split_off(from);
    assert!(small.len() > 90, "{} in four seconds", small.len());
    // the good phone never noticed
    let got = good.pictures();
    assert!(got.iter().all(|g| g.0 == Stream::Large));
    assert!(got.windows(2).all(|w| w[1].1 == w[0].1 + 1));

    // the line gets better: the large one comes back by itself, within three probes
    weak.line.store(0, Ordering::Relaxed);
    until("the large one comes back", 70, || {
        weak.pictures().last().is_some_and(|p| p.0 == Stream::Large)
    })
    .await;
    let joined = weak.got.lock().unwrap()[0].0;
    let age = joined.elapsed().as_secs_f64();
    let sound = weak.leave().await;
    assert!(sound > age * 0.9, "{sound:.1} s of sound in {age:.1} s");
    good.leave().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_that_carries_no_picture_still_carries_the_sound() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("p.sock");
    let _source = Source::start(&socket);
    let (hub, shared) = hub(&socket).await;
    let phone = Phone::join(&hub, "cam3", 250_000);
    until("no picture", 30, || shared.stats().phones_off == 1).await;
    // What was written before goes out first, then nothing comes until the next probe.
    let mut had = usize::MAX;
    until("the pictures stop", 30, || {
        std::thread::sleep(Duration::from_secs(2));
        std::mem::replace(&mut had, phone.pictures().len()) == phone.pictures().len()
    })
    .await;
    assert_eq!(shared.stats().phones_off, 1);
    let state =
        serde_json::to_value(intercom_hub::webrtc_leg::WebrtcStateRef(hub.shared.clone())).unwrap();
    assert_eq!(state["phones"][0]["connected"], true);
    assert!(phone.leave().await > 3.0);
}

/// The line carries the small picture and is probed for the large one again and again: that must not
/// fill its queue, in which the sound waits too.
#[tokio::test(flavor = "multi_thread")]
async fn probing_a_weak_line_does_not_delay_its_sound() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("p.sock");
    let _source = Source::start(&socket);
    let (hub, _shared) = hub(&socket).await;
    let phone = Phone::join(&hub, "cam4", 800_000);
    tokio::time::sleep(Duration::from_secs(50)).await;
    assert_eq!(phone.pictures().last().map(|p| p.0), Some(Stream::Small));
    let heard = phone.heard().await;
    // The queue of this line is 300 ms long. The padding once kept it full through each probing: 25 %.
    // The line is nearly full with the small picture, so one burst alone takes up to 4 s (10 %) to drain.
    let late = heard.late(Duration::from_secs(12), Duration::from_millis(200));
    assert!(late < 0.15, "{:.1} % of the sound came late", late * 100.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sound_goes_on_while_the_picture_program_is_gone_and_the_picture_returns() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("p.sock");
    let (hub, shared) = hub(&socket).await;
    let phone = Phone::join(&hub, "cam1", 0);
    until("the reason is told", 5, || {
        let s = shared.stats();
        !s.connected && s.last_error.is_some_and(|e| e.contains("not there"))
    })
    .await;
    for _ in 0..2 {
        let had = phone.pictures().len();
        let source = Source::start(&socket);
        until("the picture is there", 10, || {
            phone.pictures().len() > had + 30
        })
        .await;
        let got = phone.pictures().split_off(had);
        assert!(got[0].2, "from a key picture on");
        assert_eq!(shared.stats().last_error, None);
        drop(source);
        until("it is gone", 10, || !shared.stats().live).await;
    }
    assert!(phone.leave().await > 2.0);
}

fn matrix(video: &str) -> anyhow::Result<Matrix> {
    Matrix::from_toml(&format!(
        r#"
[hub]
bind = "0.0.0.0:8790"
vban_bind = "0.0.0.0:6980"
sample_rate = 48000
block_frames = 256
{video}
[[participant]]
name = "cam1"
role = "cambox"
adapter = "vban"
host = "cam1.lan"
in_stream = "cam1"
out_stream = "cam1"
in_channels = 2
out_channels = 2
"#
    ))
}

#[test]
fn the_config_names_the_socket_and_refuses_the_ndi_picture() {
    assert!(matrix("").unwrap().video.is_none());
    let v = matrix("[video]").unwrap().video.unwrap();
    assert!(v.enabled);
    assert_eq!(v.socket, Path::new("/run/intercom-picture/picture.sock"));
    let v = matrix("[video]\nenabled = false\nsocket = \"/x/y\"");
    let v = v.unwrap().video.unwrap();
    assert!(!v.enabled && v.socket == Path::new("/x/y"));
    assert!(matrix("[video]\nsocket = \"y\"").is_err());
    let old = matrix("[video]\nndi_source_name = \"STRIH-SNV (interkom)\"").unwrap_err();
    assert!(format!("{old:#}").contains("ndi_source_name"), "{old:#}");
}
