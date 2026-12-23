//! `intercom-picture` on a real card, against a writer in a process of its own. Needs an NVIDIA
//! card and ffmpeg and fails without them (`.claude/rules/phone-picture.md`).

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use intercom_picture::wire::{Header, Message, Picture, Status, Stream, Wish, HEADER_LEN};

const L: Stream = Stream::Large;
const S: Stream = Stream::Small;

/// Killed at the end, also when a test fails.
struct Program(Child);

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn writer(base: &Path) -> Program {
    let mut child = Command::new(env!("CARGO_BIN_EXE_intercom-picture-writer"))
        .arg(base)
        .arg("vswitcher/crew")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    out.read_line(&mut line).unwrap();
    assert_eq!(line, "up\n");
    Program(child)
}

fn program(base: &Path) -> (Program, UnixStream) {
    let socket: PathBuf = base.join("p.sock");
    let child = Command::new(env!("CARGO_BIN_EXE_intercom-picture"))
        .arg("--share-base")
        .arg(base)
        .arg("--socket")
        .arg(&socket)
        .spawn()
        .unwrap();
    let child = Program(child);
    let end = Instant::now() + Duration::from_secs(20);
    let conn = loop {
        match UnixStream::connect(&socket) {
            Ok(c) => break c,
            Err(e) => assert!(Instant::now() < end, "{e}"),
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    conn.set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    (child, conn)
}

fn read(conn: &mut UnixStream) -> Message {
    let mut head = [0u8; HEADER_LEN];
    conn.read_exact(&mut head).unwrap();
    let h = Header::parse(&head).unwrap();
    let mut data = vec![0u8; h.payload_len()];
    conn.read_exact(&mut data).unwrap();
    h.finish(data).unwrap()
}

fn picture(conn: &mut UnixStream) -> Picture {
    loop {
        if let Message::Picture(p) = read(conn) {
            return p;
        }
    }
}

fn status(conn: &mut UnixStream, what: &str, yes: impl Fn(&Status) -> bool) -> Status {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Message::Status(s) = read(conn) {
            if yes(&s) {
                return s;
            }
            assert!(Instant::now() < end, "{what}: {s:?}");
        }
    }
}

fn say(conn: &mut UnixStream, wish: Wish) {
    conn.write_all(&[wish.byte()]).unwrap();
}

/// Whether each picture has the grey the writer drew at its time.
fn check_greys(dir: &Path, got: &[Picture]) {
    let stream: Vec<u8> = got.iter().flat_map(|p| p.data.clone()).collect();
    let greys = greys(dir, &stream);
    assert_eq!(greys.len(), got.len());
    for (p, grey) in got.iter().zip(greys) {
        let drawn = 40 + (p.grid_ns / 1000) % 160;
        assert!((i64::from(grey) - drawn).abs() <= 3, "{grey} for {drawn}");
    }
}

/// The middle pixel's brightness in each picture, as ffmpeg decodes the stream.
fn greys(dir: &Path, stream: &[u8]) -> Vec<u8> {
    let file = dir.join("out.h264");
    std::fs::write(&file, stream).unwrap();
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&file)
        // the stream's own values: `gray` would stretch the limited range
        .args(["-vf", "crop=2:2", "-f", "rawvideo", "-pix_fmt"])
        .args(["yuv420p", "-"])
        .output()
        .unwrap();
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout.chunks(6).map(|c| c[0]).collect()
}

#[test]
fn the_pictures_on_the_card_come_out_as_h264_in_their_order() {
    let dir = tempfile::tempdir().unwrap();
    let _writer = writer(dir.path());
    let (_program, mut hub) = program(dir.path());
    let s = status(&mut hub, "the writer is seen", |s| s.source_live);
    assert_eq!((s.width, s.height, s.reason), (1920, 1080, None));

    say(&mut hub, Wish::Watch(L));
    let got: Vec<Picture> = (0..60).map(|_| picture(&mut hub)).collect();
    assert!(got[0].key);
    // SPS first, constrained baseline: what every phone decodes
    assert_eq!(got[0].data[..5], [0, 0, 0, 1, 0x67]);
    assert_eq!(got[0].data[5], 66);
    assert_ne!(got[0].data[6] & 0x40, 0);
    assert!(got[1..].iter().all(|p| !p.key), "no key picture unasked");
    assert!(got.windows(2).all(|w| w[1].number == w[0].number + 1));

    check_greys(dir.path(), &got);

    // pictures from while ffmpeg ran still wait in the socket: the time counts, not their number
    say(&mut hub, Wish::Key(L));
    let asked = Instant::now();
    while !picture(&mut hub).key {}
    assert!(asked.elapsed() < Duration::from_millis(500));
}

#[test]
fn nobody_watching_stops_it_and_a_new_writer_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let (_program, mut hub) = program(dir.path());
    let s = status(&mut hub, "no writer yet", |s| !s.source_live);
    assert!(s.reason.is_some());
    say(&mut hub, Wish::Watch(L));

    let first = writer(dir.path());
    assert!(picture(&mut hub).key);
    drop(first);
    let s = status(&mut hub, "the writer is gone", |s| !s.source_live);
    assert!(s.reason.is_some(), "{s:?}");

    let _second = writer(dir.path());
    let mut false_alarm = None;
    let p = loop {
        match read(&mut hub) {
            Message::Picture(p) => break p,
            // making the encoder takes a quarter of a second: not the writer's fault
            Message::Status(s) => {
                false_alarm = s.reason.filter(|r| r.contains("no new picture"));
            }
        }
    };
    assert_eq!(false_alarm, None);
    assert!(p.key && p.number == 1, "{} {}", p.key, p.number);

    say(&mut hub, Wish::Idle(L));
    // what was on its way still comes, then only the status
    let quiet = Instant::now() + Duration::from_secs(3);
    let mut last_picture = Instant::now();
    while Instant::now() < quiet {
        if let Message::Picture(_) = read(&mut hub) {
            last_picture = Instant::now();
        }
    }
    assert!(last_picture.elapsed() > Duration::from_secs(2));
}

#[test]
fn both_streams_run_side_by_side_from_the_same_pictures() {
    let dir = tempfile::tempdir().unwrap();
    let _writer = writer(dir.path());
    let (_program, mut hub) = program(dir.path());
    say(&mut hub, Wish::Watch(S));
    let first = picture(&mut hub);
    assert!(first.key && first.stream == S);
    say(&mut hub, Wish::Watch(L));
    let mut streams = [vec![], vec![]];
    streams[S.index()].push(first);
    while streams.iter().any(|s| s.len() < 40) {
        let p = picture(&mut hub);
        streams[p.stream.index()].push(p);
    }
    for (stream, size) in [(L, "1920,1080"), (S, "960,540")] {
        let got = &streams[stream.index()];
        assert!(got[0].key, "{stream:?}");
        assert!(got[1..].iter().all(|p| !p.key), "{stream:?}");
        check_greys(dir.path(), got);
        let seen = Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "stream=width,height"])
            .args(["-of", "csv=p=0"])
            .arg(dir.path().join("out.h264"))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&seen.stdout).trim(), size);
    }
    // the same picture carries the same time in both
    let times = |s: Stream| -> Vec<i64> { streams[s.index()].iter().map(|p| p.grid_ns).collect() };
    let small = times(S);
    let shared = times(L).iter().filter(|t| small.contains(t)).count();
    assert!(shared > 20, "{shared}");
}
