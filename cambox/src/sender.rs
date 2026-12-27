//! Sends the mic packets to the hub through one non-blocking UDP socket of its own. The socket is
//! replaced when the hub's address changes, so packets the kernel still holds for an old address
//! that does not answer ARP never fill the new one's buffer.

use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::Instant;

use intercom_audio::pi_mutex::{PiMutex, PiMutexGuard};

use crate::gate::MicAudio;
use crate::hub::{Event, HubLink};

/// Lock the hub. Nobody does I/O or logs while holding it: the real-time threads wait for it, and
/// lend the holder their priority meanwhile (intercom#137).
pub fn lock(hub: &PiMutex<HubLink>) -> PiMutexGuard<'_, HubLink> {
    hub.lock()
}

/// Log what the hub reported, after its lock was released.
pub fn log(events: impl IntoIterator<Item = Event>) {
    for event in events {
        match event {
            Event::Address { old, new } => {
                let old = old.map_or("none".to_string(), |ip| ip.to_string());
                tracing::info!("hub: address {old} -> {new}");
            }
            Event::LookupFailed { error, keeps } => {
                let keeps = keeps.map_or("no address".to_string(), |ip| ip.to_string());
                tracing::warn!("hub: the lookup failed ({error}), still using {keeps}");
            }
            Event::LookupWorks => tracing::info!("hub: the lookup works again"),
            Event::NewUnconfigured(ip) => {
                tracing::warn!(
                    "our stream name arrives from {ip}, which is not the hub: not played"
                );
            }
            Event::SendFailing(error) => tracing::warn!("hub: sending the mic fails: {error}"),
            Event::SendWorks => tracing::info!("hub: sending the mic works again"),
            // The receive thread applies it (`receiver::apply`); one that reaches the log was not.
            Event::RemoteMute { id } => {
                tracing::warn!("hub: the cutter's mute command {id} was not applied")
            }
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
    /// The address the socket is for, and the socket.
    socket: Option<(Ipv4Addr, Box<dyn Datagram>)>,
}

impl MicSender {
    /// `port` is the hub's VBAN port.
    pub fn new(port: u16) -> Self {
        Self::with_sockets(
            port,
            Box::new(|| {
                let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
                socket.set_nonblocking(true)?;
                Ok(Box::new(socket))
            }),
        )
    }

    pub fn with_sockets(port: u16, open: OpenSocket) -> Self {
        MicSender {
            open,
            port,
            socket: None,
        }
    }

    /// Send one mic block through the gate. An error is counted and the block is skipped.
    pub fn send(&mut self, hub: &PiMutex<HubLink>, mic: &MicAudio, now: Instant) {
        let Some(packet) = lock(hub).mic_packet(mic, now) else {
            return;
        };
        let result = self.send_one(&packet.bytes, packet.to);
        let errno = result.map_err(|e| e.raw_os_error().unwrap_or(libc::EIO));
        let event = lock(hub).sent(packet.kind, errno);
        log(event);
    }

    fn send_one(&mut self, bytes: &[u8], to: Ipv4Addr) -> io::Result<()> {
        if self.socket.as_ref().is_some_and(|(ip, _)| *ip != to) {
            self.socket = None;
        }
        let (_, socket) = match &mut self.socket {
            Some(open) => open,
            None => self.socket.insert((to, (self.open)()?)),
        };
        socket.send(bytes, SocketAddrV4::new(to, self.port))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HubTarget;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    const A: Ipv4Addr = Ipv4Addr::new(127, 59, 0, 1);
    const B: Ipv4Addr = Ipv4Addr::new(127, 59, 0, 2);

    fn counter(packet: &[u8]) -> u32 {
        u32::from_le_bytes(packet[24..28].try_into().unwrap())
    }

    /// Every error the hub's socket can give is counted and skipped, and the next block is sent.
    #[test]
    fn send_errors_are_counted_and_never_stop_the_next_block() {
        const ERRORS: [i32; 4] = [
            libc::EHOSTUNREACH,
            libc::ENETUNREACH,
            libc::ECONNREFUSED,
            libc::EAGAIN,
        ];
        struct Failing(AtomicUsize);
        impl Datagram for Failing {
            fn send(&self, _: &[u8], _: SocketAddrV4) -> io::Result<()> {
                let n = self.0.fetch_add(1, Ordering::Relaxed);
                Err(io::Error::from_raw_os_error(ERRORS[n % 4]))
            }
        }
        let hub = PiMutex::new(HubLink::literal("cam7", A));
        let mut sender =
            MicSender::with_sockets(9, Box::new(|| Ok(Box::new(Failing(AtomicUsize::new(0))))));
        for _ in 0..2000 {
            sender.send(&hub, &MicAudio::new(&[1; 128]), Instant::now());
        }
        let tx = lock(&hub).view(Instant::now()).tx;
        assert_eq!(
            (tx.errors, tx.error, tx.zeros),
            (2000, Some(libc::EAGAIN), 0)
        );
    }

    #[test]
    fn the_hub_gets_every_packet_in_order() {
        let socket = UdpSocket::bind((A, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let hub = PiMutex::new(HubLink::literal("cam7", A));
        let mut sender = MicSender::new(socket.local_addr().unwrap().port());
        let mut data = [0u8; 2048];
        for n in 0..1000 {
            sender.send(&hub, &MicAudio::new(&[1; 128]), Instant::now());
            let len = socket.recv(&mut data).unwrap();
            assert_eq!((len, counter(&data)), (540, n));
        }
        assert_eq!(lock(&hub).view(Instant::now()).tx.zeros, 1000);
    }

    #[test]
    fn a_new_address_gets_a_new_socket_and_a_failed_open_is_tried_again() {
        let hub = PiMutex::new(HubLink::new(
            "cam7",
            "strih",
            &HubTarget::Name("strih".into()),
        ));
        let opened = Arc::new(Mutex::new(0));
        let count = Arc::clone(&opened);
        let mut sender = MicSender::with_sockets(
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
                sender.send(&hub, &MicAudio::new(&[1; 128]), Instant::now());
            }
            *opened.lock().unwrap()
        };
        assert_eq!(send(1), 0, "no address, no socket");
        lock(&hub).lookup_done(Ok(vec![A]));
        assert_eq!(send(1), 1);
        assert_eq!(lock(&hub).view(Instant::now()).tx.error, Some(libc::EMFILE));
        assert_eq!(send(5), 2);
        assert_eq!(lock(&hub).view(Instant::now()).tx.error, None);
        lock(&hub).lookup_done(Ok(vec![B]));
        assert_eq!(send(5), 3);
    }
}
