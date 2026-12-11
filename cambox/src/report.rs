//! The headset report to the hub (intercom#53): once a second, what this box really played, as one
//! VBAN TEXT packet on our own stream name to the hub's VBAN port ([`intercom_vban::HeadsetReport`]).
//! The hub shows it per camera (green / red / grey) and alarms when we play silence while it feeds
//! us. Sent muted or not. Built from the status snapshot and sent by the `monitor` thread: nothing
//! of it runs on the audio thread, and nothing here takes the `HubLink`.
//!
//! One non-blocking socket of its own (an ephemeral port, like the mic sender's): a full buffer or
//! an unreachable hub skips that second's report, counted; a failing send is ONE warning per
//! transition, never a line a second.

use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};

use intercom_vban::{HeadsetReport, VbanText};

use crate::sender::Datagram;

/// What a send did, for the one log line per transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportEvent {
    Failing(String),
    Works,
}

impl ReportEvent {
    pub fn line(&self) -> String {
        match self {
            ReportEvent::Failing(e) => format!("headset report: sending to the hub fails: {e}"),
            ReportEvent::Works => "headset report: sending to the hub works again".to_string(),
        }
    }

    pub fn is_warning(&self) -> bool {
        matches!(self, ReportEvent::Failing(_))
    }
}

type OpenSocket = Box<dyn Fn() -> io::Result<Box<dyn Datagram>> + Send>;

pub struct ReportSender {
    open: OpenSocket,
    port: u16,
    socket: Option<Box<dyn Datagram>>,
    /// The frame counter: one more per report.
    seq: u32,
    sent: u64,
    errors: u64,
    failing: bool,
}

impl ReportSender {
    /// `port` is the hub's VBAN port (the mic's).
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
        ReportSender {
            open,
            port,
            socket: None,
            seq: 0,
            sent: 0,
            errors: 0,
            failing: false,
        }
    }

    /// The packet for `report` from stream `stream` with frame counter `seq`.
    pub fn packet(stream: &str, seq: u32, report: &HeadsetReport) -> Vec<u8> {
        VbanText::encode(stream, seq, &report.to_body())
    }

    /// Send one report to the hub at `to`. Returns a log event only when sending starts to fail
    /// or works again.
    pub fn send(
        &mut self,
        to: Ipv4Addr,
        stream: &str,
        report: &HeadsetReport,
    ) -> Option<ReportEvent> {
        let packet = Self::packet(stream, self.seq, report);
        self.seq = self.seq.wrapping_add(1);
        let result = match &self.socket {
            Some(socket) => socket.send(&packet, SocketAddrV4::new(to, self.port)),
            None => (self.open)().and_then(|socket| {
                let sent = socket.send(&packet, SocketAddrV4::new(to, self.port));
                self.socket = Some(socket);
                sent
            }),
        };
        match result {
            Ok(()) => {
                self.sent += 1;
                std::mem::take(&mut self.failing).then_some(ReportEvent::Works)
            }
            Err(e) => {
                self.errors += 1;
                (!std::mem::replace(&mut self.failing, true))
                    .then(|| ReportEvent::Failing(e.to_string()))
            }
        }
    }

    /// Reports sent and failed since the start.
    pub fn counts(&self) -> (u64, u64) {
        (self.sent, self.errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use intercom_vban::BoxPath;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    fn report(muted: bool) -> HeadsetReport {
        HeadsetReport {
            written_dbfs: Some(-31.2),
            received_dbfs: Some(-30.0),
            path: BoxPath::Ok,
            muted,
            starved: false,
            card_running: true,
        }
    }

    /// A real socket: the hub's port gets one TEXT packet per report, our stream name, a counter
    /// that moves on, the body the hub parses back; muted or not.
    #[test]
    fn a_report_reaches_the_hubs_port_as_text_53() {
        let hub = UdpSocket::bind("127.0.0.1:0").unwrap();
        hub.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let port = hub.local_addr().unwrap().port();
        let mut sender = ReportSender::new(port);
        for muted in [true, false] {
            assert_eq!(
                sender.send(Ipv4Addr::LOCALHOST, "cam5", &report(muted)),
                None
            );
        }
        let mut buf = [0u8; 256];
        for (n, muted) in [true, false].into_iter().enumerate() {
            let (len, _) = hub.recv_from(&mut buf).unwrap();
            assert!(intercom_vban::is_text_packet(&buf[..len]));
            let text = VbanText::decode(&buf[..len]).unwrap();
            assert_eq!(text.stream_name_str(), "cam5");
            assert_eq!(text.frame_counter, n as u32);
            let back = HeadsetReport::parse(&text.body).unwrap();
            assert_eq!(back.muted, muted);
            assert_eq!(back.written_dbfs, Some(-31.2));
            // Never an audio packet: an in-program intercom's audio decode refuses it.
            assert!(intercom_vban::VbanHeader::decode(&buf[..len]).is_err());
        }
        assert_eq!(sender.counts(), (2, 0));
    }

    /// A failing send is one warning when it starts and one info when it works again, never a
    /// line per report; the socket is opened once.
    #[test]
    fn a_failing_send_logs_once_per_transition_53() {
        struct Flaky(Arc<AtomicUsize>);
        impl Datagram for Flaky {
            fn send(&self, _: &[u8], _: SocketAddrV4) -> io::Result<()> {
                let n = self.0.fetch_add(1, Ordering::Relaxed);
                if (2..5).contains(&n) {
                    Err(io::Error::from_raw_os_error(libc::EHOSTUNREACH))
                } else {
                    Ok(())
                }
            }
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let opened = Arc::new(AtomicUsize::new(0));
        let (c, o) = (Arc::clone(&calls), Arc::clone(&opened));
        let mut sender = ReportSender::with_sockets(
            6980,
            Box::new(move || {
                o.fetch_add(1, Ordering::Relaxed);
                Ok(Box::new(Flaky(Arc::clone(&c))))
            }),
        );
        let events: Vec<_> = (0..7)
            .filter_map(|_| sender.send(Ipv4Addr::LOCALHOST, "cam1", &report(false)))
            .collect();
        assert_eq!(events.len(), 2, "{events:?}");
        assert!(events[0].is_warning());
        assert_eq!(events[1], ReportEvent::Works);
        assert!(!events[1].is_warning());
        assert!(events[0].line().contains("fails"));
        assert_eq!(sender.counts(), (4, 3));
        assert_eq!(opened.load(Ordering::Relaxed), 1);
    }
}
