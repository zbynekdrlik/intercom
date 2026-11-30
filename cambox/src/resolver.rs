//! Looks up one hub's name again and again, on its own thread. A lookup that hangs or fails only
//! leaves that hub's address as it is; no other thread waits for it.

use std::io;
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::hubs::Hubs;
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

/// The resolver thread of one named hub.
pub fn run(
    hubs: &Mutex<Hubs>,
    hub: usize,
    name: &str,
    lookup: &Lookup,
    every: Duration,
    stop: &AtomicBool,
) {
    while !stop.load(Ordering::SeqCst) {
        lock(hubs).lookup_started(hub, Instant::now());
        let answer = lookup(name).map_err(|e| e.to_string());
        let events = lock(hubs).lookup_done(hub, answer);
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

    const A: Ipv4Addr = Ipv4Addr::new(127, 60, 0, 1);
    const B: Ipv4Addr = Ipv4Addr::new(127, 60, 0, 2);

    /// Start one resolver per name, looking up every 10 ms.
    fn start(names: &[&str], lookup: Lookup) -> Arc<Mutex<Hubs>> {
        let targets: Vec<HubTarget> = names
            .iter()
            .map(|n| HubTarget::Name(n.to_string()))
            .collect();
        let hubs = Arc::new(Mutex::new(Hubs::new("cam7", &targets)));
        for (hub, name) in names.iter().enumerate() {
            let (hubs, name, lookup) = (Arc::clone(&hubs), name.to_string(), Arc::clone(&lookup));
            std::thread::spawn(move || {
                let never = AtomicBool::new(false);
                run(
                    &hubs,
                    hub,
                    &name,
                    &lookup,
                    Duration::from_millis(10),
                    &never,
                );
            });
        }
        hubs
    }

    fn address(hubs: &Mutex<Hubs>, hub: usize) -> Option<Ipv4Addr> {
        lock(hubs).views(Instant::now())[hub].address
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_hung_or_failing_lookup_never_delays_another_hub() {
        let lookup: Lookup = Arc::new(|name| match name {
            "hangs" => loop {
                std::thread::park();
            },
            "fails" => Err(io::Error::other("no such name")),
            _ => Ok(vec![B]),
        });
        let hubs = start(&["hangs", "fails", "works"], lookup);
        until("the third hub resolves", || address(&hubs, 2) == Some(B));

        let live = UdpSocket::bind((B, 0)).unwrap();
        live.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut sender = MicSender::new(3, live.local_addr().unwrap().port());
        let start = Instant::now();
        for n in 0..500u32 {
            sender.send(&hubs, &MicAudio::new(&[1; 128]), Instant::now());
            let mut data = [0u8; 2048];
            live.recv(&mut data).unwrap();
            assert_eq!(data[24..28], n.to_le_bytes());
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        until("the failure shows", || {
            lock(&hubs).views(Instant::now())[1].lookup_error.is_some()
        });
        let later = Instant::now() + Duration::from_millis(5100);
        assert!(lock(&hubs).views(later)[0].stale, "the hung one is stale");
        assert_eq!([address(&hubs, 0), address(&hubs, 1)], [None, None]);
    }

    #[test]
    fn a_changed_name_moves_the_mic_without_a_restart() {
        let answer = Arc::new(Mutex::new(A));
        let current = Arc::clone(&answer);
        let hubs = start(
            &["strih"],
            Arc::new(move |_| Ok(vec![*current.lock().unwrap()])),
        );
        until("the first address", || address(&hubs, 0) == Some(A));
        let old = UdpSocket::bind((A, 0)).unwrap();
        let port = old.local_addr().unwrap().port();
        let new = UdpSocket::bind((B, port)).unwrap();
        let mut sender = MicSender::new(1, port);
        let mut data = [0u8; 2048];
        for (socket, ip) in [(&old, A), (&new, B)] {
            *answer.lock().unwrap() = ip;
            until("the address moves", || address(&hubs, 0) == Some(ip));
            sender.send(&hubs, &MicAudio::new(&[1; 128]), Instant::now());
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
