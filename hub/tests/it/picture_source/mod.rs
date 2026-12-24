//! A stand-in for `intercom-picture` (intercom#103), shared by `picture_103` and `phone_program_121`.
#![allow(dead_code)]

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use intercom_picture::server::PictureServer;
use intercom_picture::wire::{Picture, Status, Stream};

/// One test at a time: each one is a hub, its phones and a picture in a debug build, and side by side
/// they wait for a core, which the hub takes for a weak line and sends the small picture.
pub static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub const RATES: [u32; 2] = [4_000_000, 600_000];

/// A picture as an encoder writes it: a NAL of the right kind, the stream and the number in it.
pub fn nal(stream: Stream, number: u64, key: bool, len: usize) -> Vec<u8> {
    let mut v = vec![0, 0, 0, 1, if key { 0x65 } else { 0x41 }];
    v.push(stream.index() as u8 + 1);
    // seven bits a byte with the top one set: never a start code
    v.extend((0..5).map(|i| (number >> (7 * i)) as u8 | 0x80));
    v.resize(len.max(v.len()), 0xaa);
    v
}

/// What [`nal`] put into it: the stream, the number and whether it is a key picture.
pub fn read(data: &[u8]) -> (Stream, u64, bool) {
    assert_eq!(data[..4], [0, 0, 0, 1]);
    let number = (0..5)
        .map(|i| u64::from(data[6 + i] & 0x7f) << (7 * i))
        .sum();
    let stream = Stream::ALL[usize::from(data[5]) - 1];
    (stream, number, data[4] == 0x65)
}

/// Stands in for `intercom-picture`: both streams at their full rates, 30 a second.
pub struct Source {
    pub stop: Arc<AtomicBool>,
    /// Key pictures made, by stream.
    pub keys: Arc<[AtomicU64; 2]>,
}

impl Source {
    pub fn start(socket: &Path) -> Self {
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

pub async fn until(what: &str, within: u64, mut yes: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(within);
    while !yes() {
        assert!(Instant::now() < end, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
