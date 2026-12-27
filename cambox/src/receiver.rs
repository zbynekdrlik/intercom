//! Receives the return packets, ported from camera-box `src/intercom/receiver.rs` (MIT, dev
//! `d15f3275e5`, issue 1539): one blocking UDP socket in one thread.
//!
//! [`ReturnReceiver`] belongs to ONE audio run. Dropping it stops and joins the thread and frees the
//! port, so the next run can bind it again (cam5, 29.11.2026: an old thread kept the port).
//!
//! Changed from camera-box: only the hub's own address is played ([`HubLink`]), a panic ends
//! the whole process, and a repeated socket error pauses and is logged once. The hub's mute
//! command (intercom#80) is applied here, after the `HubLink` lock ([`apply`]).

use std::io;
use std::net::{SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use intercom_audio::pi_mutex::PiMutex;

use crate::hub::{Event, HubLink};
use crate::mute::Mute;
use crate::sender::{lock, log};

/// How long one receive waits before the loop looks at its stop flag. It also bounds the drop.
const READ_TIMEOUT: Duration = Duration::from_millis(100);

/// The pause after a socket error, so a lasting one does not spin.
const ERROR_PAUSE: Duration = Duration::from_millis(100);

/// The most packets a start discards. The boxes' receive queue is 1 MiB and the kernel charges more
/// than 256 bytes per packet, so it holds fewer than this. It also bounds the work under a flood.
const MAX_DISCARDED_PACKETS: usize = 4096;

/// Larger than any VBAN packet, so a longer datagram is seen as too long.
const MAX_DATAGRAM: usize = 2048;

/// The bound VBAN port, before the receiver starts. It is bound before the card is opened, so a
/// taken port never touches the card. Dropping it frees the port.
pub struct ReturnSocket(UdpSocket);

impl ReturnSocket {
    pub fn bind(addr: SocketAddrV4) -> Result<Self, String> {
        UdpSocket::bind(addr)
            .map(ReturnSocket)
            .map_err(|e| format!("cannot bind UDP {addr}: {e}"))
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }

    /// Discard what queued up while the card opened (it is old audio), then start receiving on a
    /// SCHED_FIFO thread ([`crate::audio_sched::enter_realtime_rx`]): it holds the `HubLink` the
    /// real-time audio thread waits for. `mute` takes the hub's mute command (intercom#80).
    pub fn start(self, hub: Arc<PiMutex<HubLink>>, mute: Arc<Mute>) -> io::Result<ReturnReceiver> {
        self.start_with(hub, mute, crate::audio_sched::enter_realtime_rx)
    }

    /// [`ReturnSocket::start`] with `enter` run on the new thread before its first packet.
    pub fn start_with(
        self,
        hub: Arc<PiMutex<HubLink>>,
        mute: Arc<Mute>,
        enter: impl FnOnce() -> RxSched + Send + 'static,
    ) -> io::Result<ReturnReceiver> {
        let discarded = discard_queued(&self.0, MAX_DISCARDED_PACKETS)?;
        if discarded > 0 {
            tracing::info!("discarded {discarded} return packets from before the start");
        }
        // Without it a silent port would block the thread, and the drop, for ever.
        self.0.set_read_timeout(Some(READ_TIMEOUT))?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let sched = Arc::new(OnceLock::new());
        let thread_sched = Arc::clone(&sched);
        let thread = std::thread::Builder::new()
            .name("vban-rx".to_string())
            .spawn(move || {
                let _ = thread_sched.set(enter());
                receive_loop(&self.0, &hub, &mute, &thread_stop)
            })?;
        Ok(ReturnReceiver {
            stop,
            thread: Some(thread),
            sched,
        })
    }
}

/// Read and drop up to `limit` queued packets without waiting, then block again.
fn discard_queued(socket: &UdpSocket, limit: usize) -> io::Result<usize> {
    let mut buffer = [0u8; MAX_DATAGRAM];
    let mut discarded = 0;
    socket.set_nonblocking(true)?;
    for _ in 0..limit {
        match socket.recv_from(&mut buffer) {
            Ok(_) => discarded += 1,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(_) => {} // e.g. interrupted: the next read goes on, within the limit
        }
    }
    socket.set_nonblocking(false)?;
    Ok(discarded)
}

/// The receiver of one audio run. Never drop it while holding the `HubLink`'s lock.
pub struct ReturnReceiver {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    sched: Arc<OnceLock<RxSched>>,
}

/// What the thread's real-time request came to: the class, and the warning it logged if refused.
pub type RxSched = (crate::audio_sched::SchedClass, Option<String>);

impl ReturnReceiver {
    /// Whether the thread still runs. It only ends when this guard is dropped.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// The thread's real-time request, once it has made it (before its first packet).
    pub fn sched(&self) -> Option<RxSched> {
        self.sched.get().cloned()
    }
}

impl Drop for ReturnReceiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                tracing::error!("the return receiver panicked");
            }
        }
    }
}

/// Act on what the hub reported, after its lock was released: the hub's mute command mutes the
/// mic (intercom#80), everything else is logged.
pub fn apply(event: Option<Event>, mute: &Mute) {
    match event {
        Some(Event::RemoteMute { id }) => {
            if mute.remote() {
                tracing::info!("microphone MUTED remotely by the cutter (hub command {id})");
            } else {
                tracing::info!(
                    "the cutter's mute command {id} arrived; the microphone was muted already"
                );
            }
        }
        other => log(other),
    }
}

fn receive_loop(socket: &UdpSocket, hub: &PiMutex<HubLink>, mute: &Mute, stop: &AtomicBool) {
    let mut buffer = [0u8; MAX_DATAGRAM];
    let mut failing = false;
    while !stop.load(Ordering::SeqCst) {
        match socket.recv_from(&mut buffer) {
            Ok((len, SocketAddr::V4(from))) => {
                failing = false;
                let event = lock(hub).receive(*from.ip(), &buffer[..len], Instant::now());
                apply(event, mute);
            }
            Ok((_, SocketAddr::V6(_))) => {} // never on an IPv4 socket
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => {
                if !failing {
                    tracing::warn!("receiving return audio fails: {e}");
                }
                failing = true;
                std::thread::sleep(ERROR_PAUSE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::return_packet;
    use std::net::Ipv4Addr;
    use std::sync::Mutex;

    /// Each test has its own addresses, so a freed port is not taken by another one.
    fn addresses(test: u8) -> (Ipv4Addr, Ipv4Addr) {
        (
            Ipv4Addr::new(127, 56, test, 1),
            Ipv4Addr::new(127, 56, test, 2),
        )
    }

    fn link(hub: Ipv4Addr) -> Arc<PiMutex<HubLink>> {
        Arc::new(PiMutex::new(HubLink::literal("cam7", hub)))
    }

    fn port_of(socket: &ReturnSocket) -> u16 {
        socket.local_addr().unwrap().port()
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_next_run_receives_on_the_same_port_after_a_restart_1539() {
        let (hub, me) = addresses(1);
        let sender = UdpSocket::bind((hub, 0)).unwrap();
        let mut addr = SocketAddrV4::new(me, 0);
        for _ in 0..3 {
            let link = link(hub);
            let socket = ReturnSocket::bind(addr).unwrap();
            addr.set_port(port_of(&socket));
            assert!(ReturnSocket::bind(addr).is_err(), "the port is held");
            let receiver = socket.start(Arc::clone(&link), Arc::default()).unwrap();
            until("the run receives", || {
                sender.send_to(&return_packet("cam7", 0, 1), addr).unwrap();
                lock(&link).received_total() > 0
            });
            assert!(receiver.is_running());
            let start = Instant::now();
            drop(receiver);
            assert!(start.elapsed() < Duration::from_secs(1));
            assert_eq!(Arc::strong_count(&link), 1, "the thread is gone");
        }
        ReturnSocket::bind(addr).expect("the port is free");
    }

    /// SNV 10.12.2026: cam2 30 and cam5 9 underruns, cam3 0. `vban-rx` holds the `HubLink` for
    /// every packet; at SCHED_OTHER a busy CPU preempts it inside the lock and the SCHED_FIFO
    /// `audio` thread waits past its lead. So the thread asks for the real-time class itself,
    /// on its own thread, before it takes the first packet.
    #[test]
    fn the_receive_thread_asks_for_real_time_before_its_first_packet_55() {
        let (hub, me) = addresses(6);
        let sender = UdpSocket::bind((hub, 0)).unwrap();
        let link = link(hub);
        let socket = ReturnSocket::bind(SocketAddrV4::new(me, 0)).unwrap();
        let to = socket.local_addr().unwrap();
        let asked = Arc::new(Mutex::new(None));
        let probe = Arc::clone(&asked);
        let seen_link = Arc::clone(&link);
        let _receiver = socket
            .start_with(Arc::clone(&link), Arc::default(), move || {
                let name = std::thread::current().name().map(str::to_string);
                *probe.lock().unwrap() = Some((name, lock(&seen_link).received_total()));
                (crate::audio_sched::SchedClass::Other, None)
            })
            .unwrap();
        until("packets arrive", || {
            sender.send_to(&return_packet("cam7", 1, 3), to).unwrap();
            lock(&link).received_total() > 0
        });
        let asked = asked.lock().unwrap().clone();
        assert_eq!(asked, Some((Some("vban-rx".to_string()), 0)));
    }

    /// The production `start` really asks: granted (a box with `LimitRTPRIO=10`) it is FIFO 10,
    /// refused (dev1 and CI have `ulimit -r` 0) it carries the one warning naming the thread.
    #[test]
    fn start_makes_the_real_time_request_55() {
        let (hub, me) = addresses(7);
        let socket = ReturnSocket::bind(SocketAddrV4::new(me, 0)).unwrap();
        let receiver = socket.start(link(hub), Arc::default()).unwrap();
        until("the thread asked", || receiver.sched().is_some());
        match receiver.sched().unwrap() {
            (crate::audio_sched::SchedClass::Fifo(10), None) => {}
            (crate::audio_sched::SchedClass::Other, Some(warning)) => {
                assert!(
                    warning.starts_with("vban-rx: SCHED_FIFO 10 refused"),
                    "{warning}"
                )
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn packets_from_before_the_start_are_never_played_1539() {
        let (hub, me) = addresses(2);
        let sender = UdpSocket::bind((hub, 0)).unwrap();
        let link = link(hub);
        let socket = ReturnSocket::bind(SocketAddrV4::new(me, 0)).unwrap();
        let to = socket.local_addr().unwrap();
        for n in 0..50 {
            sender.send_to(&return_packet("cam7", n, 9), to).unwrap();
        }
        // The last of them is there, so all are (one sender keeps its order on loopback).
        std::thread::sleep(Duration::from_millis(50));
        let _receiver = socket.start(Arc::clone(&link), Arc::default()).unwrap();
        until("new packets arrive", || {
            sender.send_to(&return_packet("cam7", 99, 7), to).unwrap();
            lock(&link).received_total() >= 5
        });
        for _ in 0..5 {
            let block = lock(&link).play_block(Instant::now());
            assert!(block.iter().all(|&s| s == 0 || s == 7), "{:?}", &block[..4]);
        }
    }

    #[test]
    fn the_discard_stops_at_its_limit_and_never_waits_1539() {
        let socket = UdpSocket::bind("127.56.3.1:0").unwrap();
        let to = socket.local_addr().unwrap();
        for n in 0u8..6 {
            socket.send_to(&[n], to).unwrap();
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(discard_queued(&socket, 4).unwrap(), 4);
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut left = [0u8; 1];
        socket.recv_from(&mut left).unwrap();
        assert_eq!(left, [4], "the oldest four are gone, in order");
        assert_eq!(discard_queued(&socket, 4).unwrap(), 1);
        assert_eq!(discard_queued(&socket, 4).unwrap(), 0);
    }

    /// The failure of 30.11.2026 over real sockets: three senders of one stream name on one port.
    /// Only the hub's own stream plays, never interleaved with the others.
    #[test]
    fn other_senders_of_the_stream_name_never_reach_the_headset() {
        let (hub_ip, me) = addresses(4);
        let others = [Ipv4Addr::new(127, 56, 4, 3), Ipv4Addr::new(127, 56, 4, 4)];
        let hub = link(hub_ip);
        let socket = ReturnSocket::bind(SocketAddrV4::new(me, 0)).unwrap();
        let to = socket.local_addr().unwrap();
        let _receiver = socket.start(Arc::clone(&hub), Arc::default()).unwrap();
        let senders = [hub_ip, others[0], others[1]].map(|ip| UdpSocket::bind((ip, 0)).unwrap());
        // The card's time is made up: a slow runner must not look like a card that stood still.
        let t0 = Instant::now();
        for n in 0..100u32 {
            for (sender, value) in senders.iter().zip([1000, 300, 7000]) {
                sender
                    .send_to(&return_packet("cam7", n, value), to)
                    .unwrap();
            }
            let all = u64::from(n) + 1;
            until("the hub's packet arrives", || {
                lock(&hub).received_total() == all
            });
            let now = t0 + Duration::from_nanos(5_333_333) * n;
            let block = lock(&hub).play_block(now);
            let expected = if n < 3 { 0 } else { 1000 };
            assert!(
                block.iter().all(|&s| s == expected),
                "block {n}: {:?}",
                &block[..4]
            );
        }
        until("the others are counted", || {
            lock(&hub).unconfigured_packets() == 200
        });
    }

    #[test]
    fn a_taken_port_is_an_error_that_names_it() {
        let (me, _) = addresses(5);
        let holder = ReturnSocket::bind(SocketAddrV4::new(me, 0)).unwrap();
        let port = port_of(&holder);
        let error = ReturnSocket::bind(SocketAddrV4::new(me, port))
            .err()
            .unwrap();
        assert!(error.contains(&format!("{me}:{port}")), "{error}");
    }

    /// intercom#80 over real sockets: the hub's mute command, sent three times, mutes an open mic
    /// once with the cutter's cause; the same command from another address never does; the next
    /// single press unmutes.
    #[test]
    fn the_hubs_mute_command_mutes_the_mic_and_a_press_unmutes_it_80() {
        let (hub_ip, me) = addresses(8);
        let stranger = UdpSocket::bind((Ipv4Addr::new(127, 56, 8, 3), 0)).unwrap();
        let hub_sock = UdpSocket::bind((hub_ip, 0)).unwrap();
        let link = link(hub_ip);
        let mute = Arc::new(crate::mute::Mute::default());
        let epoch = mute.epoch();
        assert_eq!(mute.press(epoch), Some(false), "the cameraman talks");
        let socket = ReturnSocket::bind(SocketAddrV4::new(me, 0)).unwrap();
        let to = socket.local_addr().unwrap();
        let _receiver = socket.start(Arc::clone(&link), Arc::clone(&mute)).unwrap();
        let command = intercom_vban::VbanText::encode("cam7", 7, "mute");
        // A stranger first: ignored, counted as an unconfigured sender of our name.
        stranger.send_to(&command, to).unwrap();
        until("the stranger is counted", || {
            lock(&link).unconfigured_packets() == 1
        });
        assert!(!mute.is_muted(), "a stranger cannot mute");
        for _ in 0..3 {
            hub_sock.send_to(&command, to).unwrap();
        }
        until("the hub's command mutes", || mute.is_muted());
        assert_eq!(mute.cause(), crate::mute::Cause::Cutter);
        assert_eq!(mute.status().1, "muted remotely by the cutter");
        assert_eq!(mute.epoch(), epoch);
        assert_eq!(mute.press(epoch), Some(false), "his next press unmutes");
        // The two repeats were the same command: they never mute him again.
        std::thread::sleep(Duration::from_millis(100));
        assert!(!mute.is_muted());
    }
}
