//! Sends the mic packets: one non-blocking UDP socket PER hub, never a shared one. The kernel can
//! hold packets for an address that does not answer ARP, and they fill the sending socket's buffer.
//! In a shared socket, one dead hub could block the sends to a live one.

use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use crate::gate::MicAudio;
use crate::hubs::{Event, Hubs};

/// Lock the hub table. Nobody does I/O or logs while holding it.
pub fn lock(hubs: &Mutex<Hubs>) -> MutexGuard<'_, Hubs> {
    hubs.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Log what the hub table reported, after its lock was released.
pub fn log(events: impl IntoIterator<Item = Event>) {
    for event in events {
        match event {
            Event::Address { hub, old, new } => {
                let old = old.map_or("none".to_string(), |ip| ip.to_string());
                tracing::info!("hub {hub}: address {old} -> {new}");
            }
            Event::LookupFailed { hub, error, keeps } => {
                let keeps = keeps.map_or("no address".to_string(), |ip| ip.to_string());
                tracing::warn!("hub {hub}: the lookup failed ({error}), still using {keeps}");
            }
            Event::LookupWorks { hub } => tracing::info!("hub {hub}: the lookup works again"),
            Event::NewUnconfigured(ip) => {
                tracing::warn!(
                    "our stream name arrives from {ip}, which is no configured hub: not played"
                );
            }
            Event::SendFailing { hub, error } => {
                tracing::warn!("hub {hub}: sending the mic fails: {error}");
            }
            Event::SendWorks { hub } => tracing::info!("hub {hub}: sending the mic works again"),
        }
    }
}

/// A non-blocking datagram socket.
pub trait Datagram: Send {
    fn send(&self, packet: &[u8], to: SocketAddrV4) -> io::Result<()>;
}

impl Datagram for UdpSocket {
    fn send(&self, packet: &[u8], to: SocketAddrV4) -> io::Result<()> {
        self.send_to(packet, to).map(|_| ())
    }
}

type OpenSocket = Box<dyn Fn() -> io::Result<Box<dyn Datagram>> + Send>;

pub struct MicSender {
    open: OpenSocket,
    port: u16,
    /// Per hub: the address its socket is for, and the socket.
    sockets: Vec<Option<(Ipv4Addr, Box<dyn Datagram>)>>,
}

impl MicSender {
    /// `port` is the hubs' VBAN port.
    pub fn new(hubs: usize, port: u16) -> Self {
        Self::with_sockets(
            hubs,
            port,
            Box::new(|| {
                let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
                socket.set_nonblocking(true)?;
                Ok(Box::new(socket))
            }),
        )
    }

    pub fn with_sockets(hubs: usize, port: u16, open: OpenSocket) -> Self {
        MicSender {
            open,
            port,
            sockets: (0..hubs).map(|_| None).collect(),
        }
    }

    /// Send one mic block to every hub, each through its own gate and socket. An error on one hub
    /// is counted and skipped.
    pub fn send(&mut self, hubs: &Mutex<Hubs>, mic: &MicAudio, now: Instant) {
        for hub in 0..self.sockets.len() {
            let Some(packet) = lock(hubs).mic_packet(hub, mic, now) else {
                continue;
            };
            let result = self.send_one(hub, &packet.bytes, packet.to);
            let errno = result.map_err(|e| e.raw_os_error().unwrap_or(libc::EIO));
            let event = lock(hubs).sent(hub, packet.kind, errno);
            log(event);
        }
    }

    fn send_one(&mut self, hub: usize, bytes: &[u8], to: Ipv4Addr) -> io::Result<()> {
        let slot = &mut self.sockets[hub];
        // A new address gets a new socket: packets held for the old one do not fill it.
        if slot.as_ref().is_some_and(|(ip, _)| *ip != to) {
            *slot = None;
        }
        let (_, socket) = match slot {
            Some(open) => open,
            None => slot.insert((to, (self.open)()?)),
        };
        socket.send(bytes, SocketAddrV4::new(to, self.port))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HubTarget;
    use crate::hubs::Hubs;
    use std::net::IpAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    const A: Ipv4Addr = Ipv4Addr::new(127, 59, 0, 1);
    const B: Ipv4Addr = Ipv4Addr::new(127, 59, 0, 2);

    fn table(targets: &[HubTarget]) -> Mutex<Hubs> {
        Mutex::new(Hubs::new("cam7", targets))
    }

    fn counter(packet: &[u8]) -> u32 {
        u32::from_le_bytes(packet[24..28].try_into().unwrap())
    }

    /// The first socket that is opened always fails; the others are real. A shared socket would
    /// lose the packets of every hub.
    #[test]
    fn a_full_socket_of_one_hub_never_costs_the_other_one_a_packet() {
        const ERRORS: [i32; 4] = [
            libc::EHOSTUNREACH,
            libc::ENETUNREACH,
            libc::ECONNREFUSED,
            libc::EAGAIN,
        ];
        struct Full(AtomicUsize);
        impl Datagram for Full {
            fn send(&self, _: &[u8], _: SocketAddrV4) -> io::Result<()> {
                let n = self.0.fetch_add(1, Ordering::Relaxed);
                Err(io::Error::from_raw_os_error(ERRORS[n % 4]))
            }
        }
        let live = UdpSocket::bind((B, 0)).unwrap();
        live.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let hubs = table(&[HubTarget::Literal(A), HubTarget::Literal(B)]);
        let opened = Mutex::new(0);
        let mut sender = MicSender::with_sockets(
            2,
            live.local_addr().unwrap().port(),
            Box::new(move || {
                let mut opened = opened.lock().unwrap();
                *opened += 1;
                if *opened == 1 {
                    return Ok(Box::new(Full(AtomicUsize::new(0))));
                }
                Ok(Box::new(UdpSocket::bind("0.0.0.0:0")?))
            }),
        );
        let mut data = [0u8; 2048];
        for n in 0..2000 {
            sender.send(&hubs, &MicAudio::new(&[1; 128]), Instant::now());
            let len = live.recv(&mut data).unwrap();
            assert_eq!((len, counter(&data)), (540, n));
        }
        let views = lock(&hubs).views(Instant::now());
        assert_eq!(
            (views[0].tx.errors, views[0].tx.error),
            (2000, Some(libc::EAGAIN))
        );
        assert_eq!((views[0].tx.zeros, views[0].tx.audio), (0, 0));
        assert_eq!((views[1].tx.zeros, views[1].tx.errors), (2000, 0));
    }

    #[test]
    fn each_hub_gets_every_packet_from_its_own_source_port() {
        let first = UdpSocket::bind((A, 0)).unwrap();
        let port = first.local_addr().unwrap().port();
        let second = UdpSocket::bind((B, port)).unwrap();
        let hubs = table(&[HubTarget::Literal(A), HubTarget::Literal(B)]);
        let mut sender = MicSender::new(2, port);
        let mut sources = [0; 2];
        for n in 0..100 {
            sender.send(&hubs, &MicAudio::new(&[1; 128]), Instant::now());
            for (socket, source) in [&first, &second].into_iter().zip(&mut sources) {
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut data = [0u8; 2048];
                let (_, from) = socket.recv_from(&mut data).unwrap();
                assert_eq!(counter(&data), n);
                assert!(matches!(from.ip(), IpAddr::V4(_)));
                *source = from.port();
            }
        }
        assert_ne!(sources[0], sources[1], "one socket per hub");
    }

    #[test]
    fn a_new_address_gets_a_new_socket_and_a_failed_open_is_tried_again() {
        let hubs = table(&[HubTarget::Name("strih".into())]);
        let opened = Arc::new(Mutex::new(0));
        let count = Arc::clone(&opened);
        let mut sender = MicSender::with_sockets(
            1,
            9,
            Box::new(move || {
                let mut count = count.lock().unwrap();
                *count += 1;
                if *count == 1 {
                    return Err(io::Error::from_raw_os_error(libc::EMFILE));
                }
                Ok(Box::new(UdpSocket::bind("0.0.0.0:0")?))
            }),
        );
        let mut send = |times| {
            for _ in 0..times {
                sender.send(&hubs, &MicAudio::new(&[1; 128]), Instant::now());
            }
            *opened.lock().unwrap()
        };
        assert_eq!(send(1), 0, "no address, no socket");
        lock(&hubs).lookup_done(0, Ok(vec![A]));
        assert_eq!(send(1), 1);
        assert_eq!(
            lock(&hubs).views(Instant::now())[0].tx.error,
            Some(libc::EMFILE)
        );
        assert_eq!(send(5), 2);
        assert_eq!(lock(&hubs).views(Instant::now())[0].tx.error, None);
        lock(&hubs).lookup_done(0, Ok(vec![B]));
        assert_eq!(send(5), 3);
    }
}
