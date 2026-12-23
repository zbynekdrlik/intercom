//! The phones' picture (intercom#103): the hub's end of `intercom-picture`'s socket. That program
//! encodes vswitcher's picture on the graphics card; this task takes the finished H.264 pictures and
//! hands them to the phones' network task ([`crate::webrtc_leg`]). The hub itself touches no card
//! and no picture's contents. A program that is not there costs the phones the picture, never the
//! sound: the task connects again for ever.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use intercom_picture::wire::{Header, Message, Picture, Status, Stream, Wish, HEADER_LEN};
use serde::{Serialize, Serializer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, watch};

const RECONNECT: Duration = Duration::from_secs(1);
/// The program says its status every second; a silent one hangs.
const SILENT_AFTER: Duration = Duration::from_secs(5);
/// Pictures that may wait for the network task.
const WAITING: usize = 16;
/// Two key pictures a second of each stream at most, for all phones together: each costs the others
/// quality.
const KEY_EVERY: Duration = Duration::from_millis(500);
/// How long a picture counts as the present one on `/api/state`.
const LIVE_WITHIN: Duration = Duration::from_millis(500);

/// A picture for the phones.
#[derive(Debug, Clone)]
pub struct PhonePicture {
    pub picture: Picture,
    /// Its time on the phones' 90 kHz clock.
    pub rtp_time: u64,
}

/// What the network task holds.
#[derive(Debug)]
pub struct PictureFeed {
    /// The network task takes it out and waits on it.
    pub pictures: Option<mpsc::Receiver<Arc<PhonePicture>>>,
    wishes: mpsc::Sender<Wish>,
    watched: watch::Sender<[bool; 2]>,
    asked: [Option<Instant>; 2],
    pub shared: Arc<PictureShared>,
}

impl PictureFeed {
    /// Which streams any phone gets, by [`Stream::index`].
    pub fn watch(&self, watched: [bool; 2]) {
        self.watched.send_if_modified(|w| {
            let changed = *w != watched;
            *w = watched;
            changed
        });
    }

    /// Ask for a key picture, unless one was asked for a moment ago. The caller asks again with the
    /// next picture that is of no use to it, so a wish that gets lost is repeated.
    pub fn want_key(&mut self, now: Instant, stream: Stream) {
        let asked = &mut self.asked[stream.index()];
        if asked.is_some_and(|t| now.saturating_duration_since(t) < KEY_EVERY) {
            return;
        }
        if self.wishes.try_send(Wish::Key(stream)).is_ok() {
            *asked = Some(now);
            self.shared.keys_asked.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The counters behind `/api/state` `video`.
#[derive(Debug, Default)]
pub struct PictureShared {
    socket: String,
    pictures: AtomicU64,
    dropped: AtomicU64,
    keys_asked: AtomicU64,
    phones: [AtomicU64; 3],
    now: Mutex<Now>,
}

#[derive(Debug, Default)]
struct Now {
    connected: bool,
    status: Status,
    error: Option<String>,
    last: Option<Instant>,
}

/// `/api/state` `video`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VideoStats {
    /// The socket of `intercom-picture`.
    pub source: String,
    /// That program is there.
    pub connected: bool,
    /// It has vswitcher's picture.
    pub source_live: bool,
    /// A picture came within the last half second. It is `false` also while no phone watches.
    pub live: bool,
    pub width: u32,
    pub height: u32,
    /// Bits a second of the large and the small stream.
    pub rate: u32,
    pub small_rate: u32,
    pub pictures: u64,
    /// Pictures the hub had no room for.
    pub dropped: u64,
    pub keys_asked: u64,
    /// Phones that get the large picture, the small one, and none because their line carries neither.
    pub phones_large: u64,
    pub phones_small: u64,
    pub phones_off: u64,
    /// Why there is no picture; `null` while there can be one.
    pub last_error: Option<String>,
}

impl PictureShared {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Phones on the large picture, the small one and none.
    pub fn set_phones(&self, counts: [u64; 3]) {
        for (to, n) in self.phones.iter().zip(counts) {
            to.store(n, Ordering::Relaxed);
        }
    }

    /// Bits a second of each stream, 0 before the program said it.
    pub fn rates(&self) -> [u32; 2] {
        self.now().status.rates
    }

    pub fn stats(&self) -> VideoStats {
        let of = |n: &AtomicU64| n.load(Ordering::Relaxed);
        let now = self.now();
        let s = &now.status;
        VideoStats {
            source: self.socket.clone(),
            connected: now.connected,
            source_live: now.connected && s.source_live,
            live: now.last.is_some_and(|t| t.elapsed() < LIVE_WITHIN),
            width: s.width,
            height: s.height,
            rate: s.rates[Stream::Large.index()],
            small_rate: s.rates[Stream::Small.index()],
            pictures: of(&self.pictures),
            dropped: of(&self.dropped),
            keys_asked: of(&self.keys_asked),
            phones_large: of(&self.phones[0]),
            phones_small: of(&self.phones[1]),
            phones_off: of(&self.phones[2]),
            last_error: now.error.clone().or_else(|| s.reason.clone()),
        }
    }

    /// The program went, or cannot be reached. Logged when the reason changes.
    pub fn down(&self, why: String) {
        let mut now = self.now();
        now.connected = false;
        now.last = None;
        now.status.reason = None;
        if now.error.as_ref() != Some(&why) {
            tracing::warn!(socket = %self.socket, reason = %why, "picture: no picture for the phones");
            now.error = Some(why);
        }
    }
}

/// The facet as a snapshot carries it: read when it is serialized, off the mix thread.
#[derive(Debug, Clone)]
pub struct PictureStateRef(pub Arc<PictureShared>);

impl PartialEq for PictureStateRef {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Serialize for PictureStateRef {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.stats().serialize(s)
    }
}

/// The pictures' time on the phones' 90 kHz clock. The grid gives it, so both streams of one picture
/// have the same time and the arrival's jitter does not show. Over a break (a new writer, another
/// machine's clock, one that was set back) the time that really passed counts.
#[derive(Debug, Default)]
pub struct RtpClock {
    newest: Option<Newest>,
    /// Each stream's last grid since the last break.
    grids: [Option<i64>; 2],
    /// Each stream's last ticks: no two pictures of a stream share a time.
    ticks: [Option<u64>; 2],
}

#[derive(Debug, Clone, Copy)]
struct Newest {
    grid_ns: i64,
    /// Its time since the first picture.
    ns: i64,
    seen: Instant,
}

/// How far apart two pictures may be and still be told by the grid.
const ONE_BREAK_NS: i64 = 1_000_000_000;

impl RtpClock {
    pub fn at(&mut self, stream: Stream, grid_ns: i64, now: Instant) -> u64 {
        let newest = self.newest.unwrap_or(Newest {
            grid_ns,
            ns: 0,
            seen: now,
        });
        let step = grid_ns.saturating_sub(newest.grid_ns);
        let onward = self.grids[stream.index()].is_none_or(|last| grid_ns > last);
        let whole = (-ONE_BREAK_NS..=ONE_BREAK_NS).contains(&step) && onward;
        let passed = now.saturating_duration_since(newest.seen).as_nanos();
        let ns = if whole {
            (newest.ns + step).max(0)
        } else {
            self.grids = [None; 2];
            newest.ns + i64::try_from(passed).unwrap_or(0)
        };
        self.grids[stream.index()] = Some(grid_ns);
        // the other stream's picture may be a little older than the newest one
        if self.newest.is_none() || !whole || step > 0 {
            self.newest = Some(Newest {
                grid_ns,
                ns,
                seen: now,
            });
        }
        let ticks = (ns as u128 * 90_000 / 1_000_000_000) as u64;
        let last = &mut self.ticks[stream.index()];
        let ticks = last.map_or(ticks, |last| ticks.max(last + 1));
        *last = Some(ticks);
        ticks
    }
}

/// Start the task on the current tokio runtime.
pub fn start_picture(socket: PathBuf) -> PictureFeed {
    let shared = Arc::new(PictureShared {
        socket: socket.display().to_string(),
        ..PictureShared::default()
    });
    let (to_phones, pictures) = mpsc::channel(WAITING);
    let (wishes, wishes_rx) = mpsc::channel(4);
    let (watched, watched_rx) = watch::channel([false; 2]);
    let leg = Leg {
        shared: shared.clone(),
        to_phones,
        wishes: wishes_rx,
        watched: watched_rx,
        clock: RtpClock::default(),
    };
    tokio::spawn(leg.run(socket));
    PictureFeed {
        pictures: Some(pictures),
        wishes,
        watched,
        asked: [None; 2],
        shared,
    }
}

struct Leg {
    shared: Arc<PictureShared>,
    to_phones: mpsc::Sender<Arc<PhonePicture>>,
    wishes: mpsc::Receiver<Wish>,
    watched: watch::Receiver<[bool; 2]>,
    clock: RtpClock,
}

impl Leg {
    async fn run(mut self, socket: PathBuf) {
        while !self.to_phones.is_closed() {
            let why = match UnixStream::connect(&socket).await {
                Ok(conn) => match self.serve(conn).await {
                    Ok(()) => return,
                    Err(e) => format!("intercom-picture went away: {e}"),
                },
                Err(e) => format!("intercom-picture is not there: {e}"),
            };
            self.shared.down(why);
            tokio::time::sleep(RECONNECT).await;
        }
    }

    /// One connection, until it ends. `Ok` = the network task is gone.
    async fn serve(&mut self, conn: UnixStream) -> anyhow::Result<()> {
        let (mut reads, mut writes) = conn.into_split();
        // Reading a message takes several awaits, so it has a task of its own: a wish that comes
        // in between must not cut it in half.
        let (tx, mut messages) = mpsc::channel(1);
        let reader = tokio::spawn(async move {
            loop {
                let message = read(&mut reads).await;
                let failed = message.is_err();
                if tx.send(message).await.is_err() || failed {
                    return;
                }
            }
        });
        let _stop = AbortOnDrop(reader);
        self.watched.mark_changed();
        loop {
            tokio::select! {
                message = tokio::time::timeout(SILENT_AFTER, messages.recv()) => match message {
                    Err(_) => anyhow::bail!("it says nothing for {} s", SILENT_AFTER.as_secs()),
                    Ok(None) => anyhow::bail!("closed"),
                    Ok(Some(message)) => self.message(message?),
                },
                changed = self.watched.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    let watched = *self.watched.borrow_and_update();
                    let wishes = Stream::ALL.map(|s| match watched[s.index()] {
                        true => Wish::Watch(s).byte(),
                        false => Wish::Idle(s).byte(),
                    });
                    writes.write_all(&wishes).await?;
                }
                Some(wish) = self.wishes.recv() => writes.write_all(&[wish.byte()]).await?,
            }
        }
    }

    fn message(&mut self, message: Message) {
        let at = Instant::now();
        let mut now = self.shared.now();
        if !now.connected {
            tracing::info!(socket = %self.shared.socket, "picture: intercom-picture is there");
            now.connected = true;
            now.error = None;
        }
        match message {
            Message::Status(status) => {
                if status.source_live != now.status.source_live
                    || status.reason != now.status.reason
                {
                    tracing::info!(source_live = status.source_live, reason = ?status.reason, width = status.width, height = status.height, "picture: source");
                }
                now.status = status;
            }
            Message::Picture(picture) => {
                now.last = Some(at);
                drop(now);
                self.shared.pictures.fetch_add(1, Ordering::Relaxed);
                let rtp_time = self.clock.at(picture.stream, picture.grid_ns, at);
                let picture = Arc::new(PhonePicture { picture, rtp_time });
                // The gap shows in the picture's number, and each phone then waits for a key one.
                if self.to_phones.try_send(picture).is_err() {
                    self.shared.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
}

async fn read(conn: &mut (impl AsyncReadExt + Unpin)) -> anyhow::Result<Message> {
    let mut head = [0u8; HEADER_LEN];
    conn.read_exact(&mut head).await?;
    let header = Header::parse(&head)?;
    let mut data = vec![0u8; header.payload_len()];
    conn.read_exact(&mut data).await?;
    Ok(header.finish(data)?)
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_phones_clock_follows_the_grid_and_goes_on_over_a_break() {
        let t = Instant::now();
        let mut c = RtpClock::default();
        assert_eq!(c.at(Stream::Large, 5_000_000_000, t), 0);
        // the arrival's jitter does not show
        assert_eq!(
            c.at(Stream::Large, 5_100_000_000, t + Duration::from_millis(170)),
            9_000
        );
        // a new writer whose clock is behind: the time that passed counts
        let t = t + Duration::from_millis(170);
        assert_eq!(
            c.at(Stream::Large, 1_000, t + Duration::from_millis(500)),
            54_000
        );
        let t = t + Duration::from_millis(500);
        // two seconds without a picture
        assert_eq!(
            c.at(Stream::Large, 9_000_000_000, t + Duration::from_secs(2)),
            54_000 + 180_000
        );
        // it never stands still, so no two pictures share a time
        let before = c.at(Stream::Large, 9_000_000_001, t + Duration::from_secs(2));
        assert!(before > 54_000 + 180_000);
    }

    #[test]
    fn the_two_streams_of_one_picture_share_its_time() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut c = RtpClock::default();
        let start = c.at(Stream::Large, 0, t);
        for n in 0..300u64 {
            let grid = |n: u64| n as i64 * 33_333_333;
            let at = t + ms(33 * n);
            let large = c.at(Stream::Large, grid(n + 1), at) - start;
            assert_eq!(large, (n + 1) * 33_333_333 * 90_000 / 1_000_000_000);
            // the small one comes a little later, at first even after the large one's next picture
            let of = if n < 150 { n } else { n + 1 };
            let small = c.at(Stream::Small, grid(of), at + ms(4)) - start;
            assert_eq!(small, of * 33_333_333 * 90_000 / 1_000_000_000);
        }
    }

    #[test]
    fn a_clock_set_back_a_little_never_sets_a_streams_time_back() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut c = RtpClock::default();
        c.at(Stream::Large, 1_000_000_000, t);
        let before = c.at(Stream::Large, 1_100_000_000, t + ms(100));
        let after = c.at(Stream::Large, 900_000_000, t + ms(200));
        assert_eq!(after - before, 9_000);
        assert_eq!(c.at(Stream::Small, 900_000_000, t + ms(204)), after);
    }
}
