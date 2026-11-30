//! Receives the return packets, ported from camera-box `src/intercom/receiver.rs` (MIT, dev
//! `d15f3275e5`, issue 1539): one blocking UDP socket in one thread.
//!
//! [`ReturnReceiver`] belongs to ONE audio run. Dropping it stops and joins the thread and frees the
//! port, so the next run can bind it again (cam5, 29.11.2026: an old thread kept the port).
//!
//! Changed from camera-box: the packets go to the [`Hubs`] table by source address, a panic ends
//! the whole process, and a repeated socket error pauses and is logged once.

use std::io;
use std::net::{SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::hubs::Hubs;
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

    /// Discard what queued up while the card opened (it is old audio), then start receiving.
    pub fn start(self, hubs: Arc<Mutex<Hubs>>) -> io::Result<ReturnReceiver> {
        let discarded = discard_queued(&self.0, MAX_DISCARDED_PACKETS)?;
        if discarded > 0 {
            tracing::info!("discarded {discarded} return packets from before the start");
        }
        // Without it a silent port would block the thread, and the drop, for ever.
        self.0.set_read_timeout(Some(READ_TIMEOUT))?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("vban-rx".to_string())
            .spawn(move || receive_loop(&self.0, &hubs, &thread_stop))?;
        Ok(ReturnReceiver {
            stop,
            thread: Some(thread),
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

/// The receiver of one audio run. Never drop it while holding the hub table's lock.
pub struct ReturnReceiver {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ReturnReceiver {
    /// Whether the thread still runs. It only ends when this guard is dropped.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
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

fn receive_loop(socket: &UdpSocket, hubs: &Mutex<Hubs>, stop: &AtomicBool) {
    let mut buffer = [0u8; MAX_DATAGRAM];
    let mut failing = false;
    while !stop.load(Ordering::SeqCst) {
        match socket.recv_from(&mut buffer) {
            Ok((len, SocketAddr::V4(from))) => {
                failing = false;
                let event = lock(hubs).receive(*from.ip(), &buffer[..len], Instant::now());
                log(event);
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
    use crate::config::HubTarget;
    use crate::wire::return_packet;
    use std::net::Ipv4Addr;

    /// Each test has its own addresses, so a freed port is not taken by another one.
    fn addresses(test: u8) -> (Ipv4Addr, Ipv4Addr) {
        (
            Ipv4Addr::new(127, 56, test, 1),
            Ipv4Addr::new(127, 56, test, 2),
        )
    }

    fn table(hub: Ipv4Addr) -> Arc<Mutex<Hubs>> {
        Arc::new(Mutex::new(Hubs::new("cam7", &[HubTarget::Literal(hub)])))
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
            let hubs = table(hub);
            let socket = ReturnSocket::bind(addr).unwrap();
            addr.set_port(port_of(&socket));
            assert!(ReturnSocket::bind(addr).is_err(), "the port is held");
            let receiver = socket.start(Arc::clone(&hubs)).unwrap();
            until("the run receives", || {
                sender.send_to(&return_packet("cam7", 0, 1), addr).unwrap();
                lock(&hubs).received_total() > 0
            });
            assert!(receiver.is_running());
            let start = Instant::now();
            drop(receiver);
            assert!(start.elapsed() < Duration::from_secs(1));
            assert_eq!(Arc::strong_count(&hubs), 1, "the thread is gone");
        }
        ReturnSocket::bind(addr).expect("the port is free");
    }

    #[test]
    fn packets_from_before_the_start_are_never_played_1539() {
        let (hub, me) = addresses(2);
        let sender = UdpSocket::bind((hub, 0)).unwrap();
        let hubs = table(hub);
        let socket = ReturnSocket::bind(SocketAddrV4::new(me, 0)).unwrap();
        let to = socket.local_addr().unwrap();
        for n in 0..50 {
            sender.send_to(&return_packet("cam7", n, 9), to).unwrap();
        }
        // The last of them is there, so all are (one sender keeps its order on loopback).
        std::thread::sleep(Duration::from_millis(50));
        let _receiver = socket.start(Arc::clone(&hubs)).unwrap();
        until("new packets arrive", || {
            sender.send_to(&return_packet("cam7", 99, 7), to).unwrap();
            lock(&hubs).received_total() >= 5
        });
        for _ in 0..5 {
            let block = lock(&hubs).mix_block(Instant::now());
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

    /// The failure of 30.11.2026 over real sockets: two sources, one stream name, one port.
    #[test]
    fn two_hubs_on_one_port_come_out_as_their_sum() {
        let (a, me) = addresses(4);
        let b = Ipv4Addr::new(127, 56, 4, 3);
        let stranger = Ipv4Addr::new(127, 56, 4, 4);
        let targets = [a, b].map(HubTarget::Literal);
        let hubs = Arc::new(Mutex::new(Hubs::new("cam7", &targets)));
        let socket = ReturnSocket::bind(SocketAddrV4::new(me, 0)).unwrap();
        let to = socket.local_addr().unwrap();
        let _receiver = socket.start(Arc::clone(&hubs)).unwrap();
        let senders = [a, b, stranger].map(|ip| UdpSocket::bind((ip, 0)).unwrap());
        // The card's time is made up: a slow runner must not look like a card that stood still.
        let t0 = Instant::now();
        for n in 0..100u32 {
            for (sender, value) in senders.iter().zip([1000, 300, 7000]) {
                sender
                    .send_to(&return_packet("cam7", n, value), to)
                    .unwrap();
            }
            let all = 2 * (u64::from(n) + 1);
            until("both hubs' packets arrive", || {
                lock(&hubs).received_total() == all
            });
            let now = t0 + Duration::from_nanos(5_333_333) * n;
            let block = lock(&hubs).mix_block(now);
            let expected = if n < 3 { 0 } else { 1300 };
            assert!(
                block.iter().all(|&s| s == expected),
                "block {n}: {:?}",
                &block[..4]
            );
        }
        until("the stranger is counted", || {
            lock(&hubs).unconfigured_packets() == 100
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
}
