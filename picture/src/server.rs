//! The program's end of the socket: one hub at a time, and it can never hold the encoder up.

use std::io::{Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::wire::{encode, Message, Picture, Status, Stream, Wish};

/// Messages that may wait for the hub: a quarter of a second of both streams. A hub further behind
/// loses pictures and gets a key picture.
const WAITING: usize = 16;

/// The socket and the hub on it.
#[derive(Debug)]
pub struct PictureServer {
    shared: Arc<Shared>,
}

#[derive(Debug, Default)]
struct Shared {
    hub: Mutex<Option<Hub>>,
    /// By [`Stream::index`], as all pairs here.
    watched: [AtomicBool; 2],
    key: [AtomicBool; 2],
}

#[derive(Debug)]
struct Hub {
    id: u64,
    queue: SyncSender<Vec<u8>>,
    conn: UnixStream,
    /// A picture was lost on the way: nothing but a key picture is of use to the hub.
    needs_key: [bool; 2],
}

impl Shared {
    fn hub(&self) -> MutexGuard<'_, Option<Hub>> {
        self.hub.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn nobody_watches(&self) {
        for w in &self.watched {
            w.store(false, Ordering::Release);
        }
    }

    /// The hub `id` is gone, unless a newer one took its place already.
    fn gone(&self, id: u64) {
        let mut hub = self.hub();
        if hub.as_ref().is_some_and(|h| h.id == id) {
            *hub = None;
            self.nobody_watches();
            tracing::info!("the hub went away");
        }
    }
}

impl PictureServer {
    /// Listen on `path`, open to its user and group. A socket left by an earlier run is replaced;
    /// anything else there is an error.
    pub fn bind(path: &Path) -> std::io::Result<Self> {
        match std::fs::symlink_metadata(path) {
            Ok(m) if m.file_type().is_socket() => std::fs::remove_file(path)?,
            Ok(_) => return Err(std::io::ErrorKind::AlreadyExists.into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
        let shared = Arc::new(Shared::default());
        let for_thread = shared.clone();
        std::thread::Builder::new()
            .name("hub-accept".into())
            .spawn(move || accept(&listener, &for_thread))?;
        Ok(Self { shared })
    }

    /// Whether a hub is there and a phone watches this stream.
    pub fn watched(&self, stream: Stream) -> bool {
        self.shared.watched[stream.index()].load(Ordering::Acquire)
    }

    /// Whether the next picture has to be a key picture. Asking takes the wish; when that picture
    /// is not made, [`PictureServer::want_key`] puts it back.
    pub fn take_key(&self, stream: Stream) -> bool {
        self.shared.key[stream.index()].swap(false, Ordering::AcqRel)
    }

    pub fn want_key(&self, stream: Stream) {
        self.shared.key[stream.index()].store(true, Ordering::Release);
    }

    /// Hand a picture to the hub, if there is one. Never waits.
    pub fn picture(&self, picture: Picture) {
        let mut hub = self.shared.hub();
        let Some(h) = hub.as_mut() else { return };
        let stream = picture.stream;
        let needs_key = &mut h.needs_key[stream.index()];
        if *needs_key && !picture.key {
            return;
        }
        match h.queue.try_send(encode(&Message::Picture(picture))) {
            Ok(()) => *needs_key = false,
            Err(TrySendError::Full(_)) => {
                if !*needs_key {
                    tracing::warn!(
                        ?stream,
                        "the hub is too slow: pictures dropped until a key picture"
                    );
                }
                *needs_key = true;
                self.want_key(stream);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// Hand the status to the hub. When its queue is full it gets the next one.
    pub fn status(&self, status: &Status) {
        if let Some(h) = self.shared.hub().as_ref() {
            let _ = h.queue.try_send(encode(&Message::Status(status.clone())));
        }
    }
}

fn accept(listener: &UnixListener, shared: &Arc<Shared>) {
    for (id, conn) in (0u64..).zip(listener.incoming()) {
        let started = conn.and_then(|conn| start(id, conn, shared));
        if let Err(e) = started {
            tracing::warn!(error = %e, "a hub could not be served");
            // out of descriptors: do not spin on it
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

/// Serve a new hub. The one before it is dropped: a hub that restarted is the only right one.
fn start(id: u64, conn: UnixStream, shared: &Arc<Shared>) -> std::io::Result<()> {
    let (queue, waiting) = sync_channel(WAITING);
    let (reads, writes) = (conn.try_clone()?, conn.try_clone()?);
    let old = {
        let mut hub = shared.hub();
        shared.nobody_watches();
        hub.replace(Hub {
            id,
            queue,
            conn,
            needs_key: [true; 2],
        })
    };
    if let Some(old) = old {
        let _ = old.conn.shutdown(std::net::Shutdown::Both);
    }
    tracing::info!("a hub connected");
    let s = shared.clone();
    std::thread::Builder::new()
        .name("hub-wishes".into())
        .spawn(move || wishes(id, reads, &s))?;
    let s = shared.clone();
    std::thread::Builder::new()
        .name("hub-send".into())
        .spawn(move || send(id, writes, &waiting, &s))?;
    Ok(())
}

fn wishes(id: u64, mut conn: UnixStream, shared: &Shared) {
    let mut buf = [0u8; 64];
    loop {
        let n = match conn.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        // under the lock, so a hub that was replaced cannot speak for the new one
        let hub = shared.hub();
        if hub.as_ref().is_none_or(|h| h.id != id) {
            break;
        }
        for wish in buf[..n].iter().filter_map(|b| Wish::from_byte(*b)) {
            match wish {
                // A new hub takes nothing before a key picture, and the encoder may still run on
                // from the hub before it.
                Wish::Watch(s) => {
                    if !shared.watched[s.index()].load(Ordering::Acquire) {
                        shared.key[s.index()].store(true, Ordering::Release);
                        shared.watched[s.index()].store(true, Ordering::Release);
                    }
                }
                Wish::Idle(s) => shared.watched[s.index()].store(false, Ordering::Release),
                Wish::Key(s) => shared.key[s.index()].store(true, Ordering::Release),
            }
        }
    }
    let _ = conn.shutdown(std::net::Shutdown::Both);
    shared.gone(id);
}

fn send(id: u64, mut conn: UnixStream, waiting: &Receiver<Vec<u8>>, shared: &Shared) {
    while let Ok(message) = waiting.recv() {
        if conn.write_all(&message).is_err() {
            break;
        }
    }
    let _ = conn.shutdown(std::net::Shutdown::Both);
    shared.gone(id);
}
