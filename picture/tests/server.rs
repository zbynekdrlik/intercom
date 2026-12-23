//! The program's socket, as a hub sees it.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use intercom_picture::server::PictureServer;
use intercom_picture::wire::{Header, Message, Picture, Status, Stream, Wish, HEADER_LEN};

const L: Stream = Stream::Large;
const S: Stream = Stream::Small;

struct Rig {
    _dir: tempfile::TempDir,
    path: PathBuf,
    server: PictureServer,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.sock");
    let server = PictureServer::bind(&path).unwrap();
    Rig {
        _dir: dir,
        path,
        server,
    }
}

fn hub(rig: &Rig) -> UnixStream {
    let conn = UnixStream::connect(&rig.path).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    conn
}

fn until(what: &str, mut yes: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !yes() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn read(conn: &mut UnixStream) -> std::io::Result<Message> {
    let mut head = [0u8; HEADER_LEN];
    conn.read_exact(&mut head)?;
    let h = Header::parse(&head).unwrap();
    let mut data = vec![0u8; h.payload_len()];
    conn.read_exact(&mut data)?;
    Ok(h.finish(data).unwrap())
}

fn picture(number: u64, key: bool, len: usize) -> Picture {
    Picture {
        stream: L,
        key,
        number,
        grid_ns: 1,
        data: vec![7; len],
    }
}

fn watch(rig: &Rig, conn: &mut UnixStream) {
    conn.write_all(&[Wish::Watch(L).byte()]).unwrap();
    until("the wish arrives", || rig.server.watched(L));
}

#[test]
fn the_hub_says_when_to_encode_and_its_end_stops_it() {
    let rig = rig();
    assert!(!rig.server.watched(L));
    let mut conn = hub(&rig);
    watch(&rig, &mut conn);
    conn.write_all(&[Wish::Idle(L).byte()]).unwrap();
    until("idle", || !rig.server.watched(L));
    assert!(rig.server.take_key(L), "who starts to watch needs one");
    watch(&rig, &mut conn);
    until("again", || rig.server.take_key(L));
    // the hub tells both streams' state whenever one changes
    conn.write_all(&[Wish::Watch(L).byte(), Wish::Watch(S).byte()])
        .unwrap();
    until("the small one", || rig.server.watched(S));
    assert!(!rig.server.take_key(L), "it watched already");
    conn.write_all(&[Wish::Key(L).byte()]).unwrap();
    until("a key picture is wanted", || rig.server.take_key(L));
    assert!(!rig.server.take_key(L), "one wish, one key picture");
    assert!(rig.server.watched(L));
    drop(conn);
    until("nobody watches a hub that left", || !rig.server.watched(L));
}

#[test]
fn a_hub_starts_with_a_key_picture() {
    let rig = rig();
    let mut conn = hub(&rig);
    watch(&rig, &mut conn);
    assert!(
        rig.server.take_key(L),
        "an encoder that runs already is asked for one"
    );
    rig.server.picture(picture(1, false, 10));
    let status = Status {
        width: 1920,
        ..Status::default()
    };
    rig.server.status(&status);
    rig.server.picture(picture(2, true, 10));
    rig.server.picture(picture(3, false, 10));
    assert_eq!(read(&mut conn).unwrap(), Message::Status(status));
    assert_eq!(
        read(&mut conn).unwrap(),
        Message::Picture(picture(2, true, 10))
    );
    assert_eq!(
        read(&mut conn).unwrap(),
        Message::Picture(picture(3, false, 10))
    );
}

#[test]
fn a_hub_that_does_not_read_holds_nothing_up_and_goes_on_from_a_key_picture() {
    let rig = rig();
    let mut conn = hub(&rig);
    watch(&rig, &mut conn);
    let start = Instant::now();
    rig.server.picture(picture(1, true, 500_000));
    for n in 2..=60 {
        rig.server.picture(picture(n, false, 500_000));
    }
    assert!(start.elapsed() < Duration::from_secs(2), "it waited");
    assert!(
        rig.server.take_key(L),
        "a key picture is wanted after a loss"
    );
    let mut last = 0;
    conn.set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    while let Ok(Message::Picture(p)) = read(&mut conn) {
        assert_eq!(p.number, last + 1, "no gap inside what came");
        last = p.number;
    }
    assert!((1..60).contains(&last), "{last}");
    rig.server.picture(picture(61, false, 10));
    rig.server.picture(picture(62, true, 10));
    assert_eq!(
        read(&mut conn).unwrap(),
        Message::Picture(picture(62, true, 10))
    );
}

#[test]
fn a_new_hub_takes_the_place_of_the_old_one() {
    let rig = rig();
    let mut old = hub(&rig);
    watch(&rig, &mut old);
    let mut new = hub(&rig);
    assert!(read(&mut old).is_err(), "the old one is closed");
    watch(&rig, &mut new);
    rig.server.picture(picture(9, true, 10));
    assert_eq!(
        read(&mut new).unwrap(),
        Message::Picture(picture(9, true, 10))
    );
}

#[test]
fn a_socket_left_behind_is_replaced_and_a_file_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.sock");
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
    assert!(path.exists());
    PictureServer::bind(&path).unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, "mine").unwrap();
    assert!(PictureServer::bind(&file).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
}

#[test]
fn the_two_streams_are_watched_and_asked_for_apart() {
    let rig = rig();
    let mut conn = hub(&rig);
    let wishes = [Wish::Watch(S), Wish::Key(S)].map(Wish::byte);
    conn.write_all(&wishes).unwrap();
    until("the small one is watched", || rig.server.watched(S));
    until("its key picture is wanted", || rig.server.take_key(S));
    assert!(!rig.server.watched(L) && !rig.server.take_key(L));
    rig.server.picture(picture(1, true, 10));
    // the large one's key picture does not open the small one
    let small = |number, key| Picture {
        stream: S,
        ..picture(number, key, 10)
    };
    rig.server.picture(small(1, false));
    rig.server.picture(small(2, true));
    let got: Vec<Message> = (0..2).map(|_| read(&mut conn).unwrap()).collect();
    assert_eq!(
        got,
        [
            Message::Picture(picture(1, true, 10)),
            Message::Picture(small(2, true))
        ]
    );
}
