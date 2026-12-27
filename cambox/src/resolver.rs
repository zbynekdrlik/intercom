//! Looks up the hub's name again and again, on its own thread. A lookup that hangs or fails only
//! leaves the hub's address as it is; no other thread waits for it.

use std::io;
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use intercom_audio::pi_mutex::PiMutex;

use crate::hub::HubLink;
use crate::sender::{lock, log};

pub const LOOKUP_EVERY: Duration = Duration::from_secs(10);

pub type Lookup = Arc<dyn Fn(&str) -> io::Result<Vec<Ipv4Addr>> + Send + Sync>;

/// The system's resolver, IPv4 only.
pub fn system_lookup() -> Lookup {
    Arc::new(|name| {
        let found = (name, 0).to_socket_addrs()?;
        Ok(found
            .filter_map(|addr| match addr.ip() {
                IpAddr::V4(ip) => Some(ip),
                IpAddr::V6(_) => None,
            })
            .collect())
    })
}

/// The resolver thread of a hub that is a name.
pub fn run(
    hub: &PiMutex<HubLink>,
    name: &str,
    lookup: &Lookup,
    every: Duration,
    stop: &AtomicBool,
) {
    while !stop.load(Ordering::SeqCst) {
        lock(hub).lookup_started(Instant::now());
        let answer = lookup(name).map_err(|e| e.to_string());
        let events = lock(hub).lookup_done(answer);
        log(events);
        std::thread::sleep(every);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HubTarget;
    use crate::gate::MicAudio;
    use crate::sender::MicSender;
    use std::net::UdpSocket;
    use std::sync::Mutex;

    const A: Ipv4Addr = Ipv4Addr::new(127, 60, 0, 1);
    const B: Ipv4Addr = Ipv4Addr::new(127, 60, 0, 2);

    /// Start the resolver, looking up every 10 ms.
    fn start(lookup: Lookup) -> Arc<PiMutex<HubLink>> {
        let target = HubTarget::Name("strih".into());
        let hub = Arc::new(PiMutex::new(HubLink::new("cam7", "strih", &target)));
        let shared = Arc::clone(&hub);
        std::thread::spawn(move || {
            let never = AtomicBool::new(false);
            run(&shared, "strih", &lookup, Duration::from_millis(10), &never);
        });
        hub
    }

    fn address(hub: &PiMutex<HubLink>) -> Option<Ipv4Addr> {
        lock(hub).view(Instant::now()).address
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The lookup hangs after the first answer: the mic still goes out, block after block.
    #[test]
    fn a_hung_lookup_never_delays_the_mic() {
        let answered = Arc::new(AtomicBool::new(false));
        let hanging = Arc::new(AtomicBool::new(false));
        let (first, hangs) = (Arc::clone(&answered), Arc::clone(&hanging));
        let hub = start(Arc::new(move |_| {
            if first.swap(true, Ordering::SeqCst) {
                hangs.store(true, Ordering::SeqCst);
                loop {
                    std::thread::park();
                }
            }
            Ok(vec![B])
        }));
        until("the first address", || address(&hub) == Some(B));
        // From here on every block goes out while the lookup hangs.
        until("the second lookup hangs", || hanging.load(Ordering::SeqCst));
        let live = UdpSocket::bind((B, 0)).unwrap();
        live.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut sender = MicSender::new(live.local_addr().unwrap().port());
        let start = Instant::now();
        for n in 0..500u32 {
            sender.send(&hub, &MicAudio::new(&[1; 128]), Instant::now());
            let mut data = [0u8; 2048];
            live.recv(&mut data).unwrap();
            assert_eq!(data[24..28], n.to_le_bytes());
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        let later = Instant::now() + Duration::from_millis(5100);
        assert!(
            lock(&hub).view(later).stale,
            "the hung lookup makes it stale"
        );
        assert_eq!(address(&hub), Some(B), "and the address stays");
    }

    #[test]
    fn a_failing_lookup_leaves_no_address_and_says_why() {
        let hub = start(Arc::new(|_| Err(io::Error::other("no such name"))));
        until("the failure shows", || {
            lock(&hub).view(Instant::now()).lookup_error.is_some()
        });
        assert_eq!(address(&hub), None);
    }

    #[test]
    fn a_changed_name_moves_the_mic_without_a_restart() {
        let answer = Arc::new(Mutex::new(A));
        let current = Arc::clone(&answer);
        let hub = start(Arc::new(move |_| Ok(vec![*current.lock().unwrap()])));
        until("the first address", || address(&hub) == Some(A));
        let old = UdpSocket::bind((A, 0)).unwrap();
        let port = old.local_addr().unwrap().port();
        let new = UdpSocket::bind((B, port)).unwrap();
        let mut sender = MicSender::new(port);
        let mut data = [0u8; 2048];
        for (socket, ip) in [(&old, A), (&new, B)] {
            *answer.lock().unwrap() = ip;
            until("the address moves", || address(&hub) == Some(ip));
            sender.send(&hub, &MicAudio::new(&[1; 128]), Instant::now());
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            assert_eq!(socket.recv(&mut data).unwrap(), 540);
        }
        old.set_nonblocking(true).unwrap();
        assert!(
            old.recv(&mut data).is_err(),
            "nothing more goes to the old address"
        );
    }

    #[test]
    fn the_system_lookup_gives_ipv4_and_an_impossible_name_fails() {
        let lookup = system_lookup();
        assert!(lookup("localhost").unwrap().contains(&Ipv4Addr::LOCALHOST));
        // A label may have 63 characters at most, so this never reaches a DNS server.
        assert!(lookup(&format!("{}.invalid", "x".repeat(64))).is_err());
    }
}
