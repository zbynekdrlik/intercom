//! The table of configured hubs: each hub's address, privacy gate, frame counter, return queue and
//! counters. Pure apart from the time the caller passes in: the threads share it behind one mutex
//! and never do I/O or log while they hold it.
//!
//! - The mic goes to a configured hub's current address and nowhere else. No received packet can
//!   change an address.
//! - Return audio is played only from such an address. Our stream name from any other address is
//!   dropped, counted and shown.
//! - Two entries with the same address are one hub: the first one owns it.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use intercom_audio::vban_jitter::NetworkFillStats;

use crate::config::{usable_hub_address, HubTarget};
use crate::gate::{GateState, MicAudio, PayloadKind, ReturnGate};
use crate::return_queue::{CardClock, ReturnQueue, BLOCK_FRAMES};
use crate::wire::{has_name, mic_packet, name_field, parse_return, NameField, Reject};

/// A lookup that takes longer makes the hub's address stale.
pub const LOOKUP_STALE_AFTER: Duration = Duration::from_secs(5);

/// The unconfigured sources kept for the status.
pub const MAX_UNCONFIGURED: usize = 4;

/// An unconfigured source counts as active for this long after its last packet.
pub const UNCONFIGURED_ACTIVE: Duration = Duration::from_secs(10);

/// A packet ready to be sent to one hub.
pub struct MicPacket {
    pub to: Ipv4Addr,
    pub bytes: Vec<u8>,
    pub kind: PayloadKind,
}

/// A sender on another address than the configured hubs, using our stream name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unconfigured {
    pub ip: Ipv4Addr,
    pub packets: u64,
    pub last: Instant,
}

/// Something to log once the lock is released.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Address {
        hub: String,
        old: Option<Ipv4Addr>,
        new: Ipv4Addr,
    },
    LookupFailed {
        hub: String,
        error: String,
        keeps: Option<Ipv4Addr>,
    },
    LookupWorks {
        hub: String,
    },
    NewUnconfigured(Ipv4Addr),
    SendFailing {
        hub: String,
        error: String,
    },
    SendWorks {
        hub: String,
    },
}

#[derive(Debug, Default, Clone)]
pub struct TxStats {
    pub audio: u64,
    pub zeros: u64,
    pub errors: u64,
    /// The OS error of the last send, while sends fail.
    pub error: Option<i32>,
}

#[derive(Debug, Default, Clone)]
pub struct RxStats {
    /// Packets in the right format, all of them played.
    pub packets: u64,
    /// Packets the hub's frame counter skipped.
    pub lost: u64,
    pub last: Option<Instant>,
    pub rejected: BTreeMap<Reject, u64>,
}

struct Hub {
    name: String,
    /// The entry exactly as the config wrote it.
    entry: String,
    literal: bool,
    address: Option<Ipv4Addr>,
    lookup_started: Option<Instant>,
    lookup_error: Option<String>,
    gate: ReturnGate,
    counter: u32,
    queue: ReturnQueue,
    tx: TxStats,
    rx: RxStats,
}

/// What the status shows of one hub.
#[derive(Debug, Clone)]
pub struct HubView {
    pub name: String,
    /// The entry exactly as the config wrote it.
    pub entry: String,
    pub address: Option<Ipv4Addr>,
    /// The earlier entry with the same address, which is served instead of this one.
    pub same_as: Option<String>,
    pub stale: bool,
    pub lookup_error: Option<String>,
    pub gate: GateState,
    pub valid_last_second: usize,
    pub last_valid_age: Option<Duration>,
    pub tx: TxStats,
    pub rx: RxStats,
    pub queue: NetworkFillStats,
    pub underruns: u64,
}

pub struct Hubs {
    stream: NameField,
    hubs: Vec<Hub>,
    unconfigured: Vec<Unconfigured>,
    unconfigured_packets: u64,
    foreign_packets: u64,
    clock: CardClock,
}

impl Hubs {
    /// Hubs whose config entries are their names (the tests).
    pub fn new(stream_name: &str, targets: &[HubTarget]) -> Self {
        let entries: Vec<(String, HubTarget)> = targets
            .iter()
            .map(|t| match t {
                HubTarget::Literal(ip) => (ip.to_string(), t.clone()),
                HubTarget::Name(name) => (name.clone(), t.clone()),
            })
            .collect();
        Self::with_entries(stream_name, &entries)
    }

    /// Each hub with its config entry, as written.
    pub fn with_entries(stream_name: &str, hubs: &[(String, HubTarget)]) -> Self {
        let hubs = hubs
            .iter()
            .map(|(entry, target)| {
                let (name, address) = match target {
                    HubTarget::Literal(ip) => (ip.to_string(), Some(*ip)),
                    HubTarget::Name(name) => (name.clone(), None),
                };
                Hub {
                    name,
                    entry: entry.clone(),
                    literal: address.is_some(),
                    address,
                    lookup_started: None,
                    lookup_error: None,
                    gate: ReturnGate::default(),
                    counter: 0,
                    queue: ReturnQueue::default(),
                    tx: TxStats::default(),
                    rx: RxStats::default(),
                }
            })
            .collect();
        Hubs {
            stream: name_field(stream_name),
            hubs,
            unconfigured: Vec::new(),
            unconfigured_packets: 0,
            foreign_packets: 0,
            clock: CardClock::default(),
        }
    }

    pub fn len(&self) -> usize {
        self.hubs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hubs.is_empty()
    }

    /// The first hub at `ip`: the one that owns the address.
    fn owner(&self, ip: Ipv4Addr) -> Option<usize> {
        self.hubs.iter().position(|h| h.address == Some(ip))
    }

    fn owns_its_address(&self, hub: usize) -> bool {
        self.hubs[hub].address.and_then(|ip| self.owner(ip)) == Some(hub)
    }

    // --- addresses -----------------------------------------------------------------------------

    pub fn lookup_started(&mut self, hub: usize, now: Instant) {
        self.hubs[hub].lookup_started = Some(now);
    }

    /// A lookup ended. The address in use stays while it is still in the answer, else the first
    /// usable one is taken. A failed lookup keeps the last good address.
    pub fn lookup_done(&mut self, hub: usize, answer: Result<Vec<Ipv4Addr>, String>) -> Vec<Event> {
        let h = &mut self.hubs[hub];
        h.lookup_started = None;
        let mut events = Vec::new();
        let usable = answer.and_then(|ips| {
            let keep = h.address.filter(|ip| ips.contains(ip));
            keep.or_else(|| ips.iter().copied().find(|ip| usable_hub_address(*ip)))
                .ok_or_else(|| format!("no usable IPv4 address in {ips:?}"))
        });
        match usable {
            Ok(ip) => {
                if h.lookup_error.take().is_some() {
                    events.push(Event::LookupWorks {
                        hub: h.name.clone(),
                    });
                }
                if h.address != Some(ip) {
                    let old = h.address.replace(ip);
                    if old.is_some() {
                        h.gate.address_changed();
                    } else {
                        h.gate.reset();
                    }
                    h.queue.clear();
                    events.push(Event::Address {
                        hub: h.name.clone(),
                        old,
                        new: ip,
                    });
                }
            }
            Err(error) => {
                if h.lookup_error.as_ref() != Some(&error) {
                    events.push(Event::LookupFailed {
                        hub: h.name.clone(),
                        error: error.clone(),
                        keeps: h.address,
                    });
                }
                h.lookup_error = Some(error);
            }
        }
        events
    }

    // --- receive -------------------------------------------------------------------------------

    /// A datagram arrived from `from`. It can feed that hub's own gate and queue, nothing else.
    pub fn receive(&mut self, from: Ipv4Addr, data: &[u8], now: Instant) -> Option<Event> {
        let Some(owner) = self.owner(from) else {
            return self.receive_unconfigured(from, data, now);
        };
        let card_s = self.clock.seconds(now);
        let h = &mut self.hubs[owner];
        let packet = match parse_return(data, &self.stream) {
            Ok(packet) => packet,
            Err(reason) => {
                *h.rx.rejected.entry(reason).or_default() += 1;
                return None;
            }
        };
        match h.gate.valid_packet(packet.counter, now) {
            Ok(skipped) => h.rx.lost += u64::from(skipped),
            Err(_) => *h.rx.rejected.entry(Reject::Counter).or_default() += 1,
        }
        // The counter only matters to the gate: a restarted hub is heard at once, as before.
        h.rx.packets += 1;
        h.rx.last = Some(now);
        h.queue.push(&packet.samples, card_s, now);
        None
    }

    fn receive_unconfigured(&mut self, ip: Ipv4Addr, data: &[u8], now: Instant) -> Option<Event> {
        if !has_name(data, &self.stream) {
            self.foreign_packets += 1;
            return None;
        }
        self.unconfigured_packets += 1;
        if let Some(known) = self.unconfigured.iter_mut().find(|u| u.ip == ip) {
            let was_active = active(known, now);
            known.packets += 1;
            known.last = now;
            return (!was_active).then_some(Event::NewUnconfigured(ip));
        }
        let mut news = true;
        if self.unconfigured.len() == MAX_UNCONFIGURED {
            let oldest = (0..MAX_UNCONFIGURED)
                .min_by_key(|&i| self.unconfigured[i].last)
                .unwrap_or(0);
            // A flood of made-up addresses is shown, but it does not fill the log.
            news = !active(&self.unconfigured[oldest], now);
            self.unconfigured.swap_remove(oldest);
        }
        self.unconfigured.push(Unconfigured {
            ip,
            packets: 1,
            last: now,
        });
        news.then_some(Event::NewUnconfigured(ip))
    }

    // --- mic -----------------------------------------------------------------------------------

    /// The packet to send to `hub` for this mic block, with that hub's own counter. `None` without
    /// an address, or when an earlier entry owns it. Call it only while the mic is unmuted.
    pub fn mic_packet(&mut self, hub: usize, mic: &MicAudio, now: Instant) -> Option<MicPacket> {
        if !self.owns_its_address(hub) {
            return None;
        }
        let h = &mut self.hubs[hub];
        let to = h.address?;
        let payload = h.gate.payload(mic, now);
        let bytes = mic_packet(&self.stream, h.counter, &payload);
        h.counter = h.counter.wrapping_add(1);
        Some(MicPacket {
            to,
            bytes,
            kind: payload.kind(),
        })
    }

    /// The send of a [`MicPacket`] ended: `Err` = its OS error. An event only on a change.
    pub fn sent(
        &mut self,
        hub: usize,
        kind: PayloadKind,
        result: Result<(), i32>,
    ) -> Option<Event> {
        let h = &mut self.hubs[hub];
        match result {
            Ok(()) => {
                match kind {
                    PayloadKind::Audio => h.tx.audio += 1,
                    PayloadKind::Zeros => h.tx.zeros += 1,
                }
                h.tx.error.take().map(|_| Event::SendWorks {
                    hub: h.name.clone(),
                })
            }
            Err(errno) => {
                h.tx.errors += 1;
                let started = h.tx.error.replace(errno).is_none();
                started.then(|| Event::SendFailing {
                    hub: h.name.clone(),
                    error: std::io::Error::from_raw_os_error(errno).to_string(),
                })
            }
        }
    }

    // --- playback ------------------------------------------------------------------------------

    /// An audio run starts: every gate is closed and every queue is empty.
    pub fn start_run(&mut self) {
        for h in &mut self.hubs {
            h.gate.reset();
        }
        self.clock = CardClock::default();
        for h in &mut self.hubs {
            // The card's clock starts over, and the card may be another one.
            h.queue.clear();
        }
    }

    /// The card lost time (a capture overrun): every queue starts again from its fixed depth.
    pub fn restart_queues(&mut self) {
        for h in &mut self.hubs {
            h.queue.restart();
        }
    }

    /// Take one block from every hub's queue and add them up (interleaved stereo).
    pub fn mix_block(&mut self, now: Instant) -> [i16; BLOCK_FRAMES * 2] {
        if self.clock.block(now) {
            self.restart_queues();
        }
        let mut sum = [0i32; BLOCK_FRAMES * 2];
        for h in &mut self.hubs {
            h.queue.add_block(&mut sum);
        }
        sum.map(|s| s.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16)
    }

    // --- status --------------------------------------------------------------------------------

    /// Return packets in the right format since the start, from all hubs.
    pub fn received_total(&self) -> u64 {
        self.hubs.iter().map(|h| h.rx.packets).sum()
    }

    pub fn unconfigured(&self) -> &[Unconfigured] {
        &self.unconfigured
    }

    pub fn unconfigured_packets(&self) -> u64 {
        self.unconfigured_packets
    }

    pub fn foreign_packets(&self) -> u64 {
        self.foreign_packets
    }

    pub fn views(&mut self, now: Instant) -> Vec<HubView> {
        let same_as: Vec<Option<String>> = (0..self.hubs.len())
            .map(|i| {
                let owner = self.hubs[i].address.and_then(|ip| self.owner(ip))?;
                (owner != i).then(|| self.hubs[owner].name.clone())
            })
            .collect();
        self.hubs
            .iter_mut()
            .zip(same_as)
            .map(|(h, same_as)| HubView {
                name: h.name.clone(),
                entry: h.entry.clone(),
                address: h.address,
                same_as,
                stale: !h.literal
                    && (h.lookup_error.is_some()
                        || h.lookup_started.is_some_and(|t| {
                            now.saturating_duration_since(t) > LOOKUP_STALE_AFTER
                        })),
                lookup_error: h.lookup_error.clone(),
                gate: h.gate.state(now),
                valid_last_second: h.gate.valid_last_second(now),
                last_valid_age: h.gate.last_valid_age(now),
                tx: h.tx.clone(),
                rx: h.rx.clone(),
                queue: h.queue.stats(),
                underruns: h.queue.underruns(),
            })
            .collect()
    }
}

/// Whether an unconfigured source has sent lately.
pub fn active(source: &Unconfigured, now: Instant) -> bool {
    now.saturating_duration_since(source.last) < UNCONFIGURED_ACTIVE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{return_packet, RETURN_SAMPLES};
    use intercom_vban::VBAN_HEADER_SIZE;

    const A: Ipv4Addr = Ipv4Addr::new(127, 55, 0, 1);
    const B: Ipv4Addr = Ipv4Addr::new(127, 55, 0, 2);
    const C: Ipv4Addr = Ipv4Addr::new(127, 55, 0, 3);
    const BLOCK: Duration = Duration::from_nanos(5_333_333);

    fn two_hubs() -> Hubs {
        Hubs::new("cam7", &[HubTarget::Literal(A), HubTarget::Literal(B)])
    }

    fn loud() -> MicAudio {
        MicAudio::new(&[i16::MAX; 128])
    }

    fn counter(packet: &MicPacket) -> u32 {
        u32::from_le_bytes(packet.bytes[24..28].try_into().unwrap())
    }

    fn is_all_zero(packet: &MicPacket) -> bool {
        packet.bytes[VBAN_HEADER_SIZE..].iter().all(|&b| b == 0)
    }

    /// Eight valid packets from `ip`, all at `now`.
    fn open(hubs: &mut Hubs, ip: Ipv4Addr, first: u32, now: Instant) {
        for n in first..first + 8 {
            hubs.receive(ip, &return_packet("cam7", n, 100), now);
        }
    }

    #[test]
    fn each_hub_has_its_own_gate_and_frame_counter() {
        let now = Instant::now();
        let mut hubs = two_hubs();
        for n in 0..3 {
            let a = hubs.mic_packet(0, &loud(), now).unwrap();
            assert_eq!((a.to, a.kind, counter(&a)), (A, PayloadKind::Zeros, n));
            assert!(is_all_zero(&a));
        }
        open(&mut hubs, A, 0, now);
        let a = hubs.mic_packet(0, &loud(), now).unwrap();
        assert_eq!(
            (a.kind, counter(&a)),
            (PayloadKind::Audio, 3),
            "the counter runs on"
        );
        let b = hubs.mic_packet(1, &loud(), now).unwrap();
        assert_eq!((b.to, b.kind, counter(&b)), (B, PayloadKind::Zeros, 0));
        assert!(is_all_zero(&b));
        // Back to zeros after 2 s: the counter still runs on.
        let a = hubs
            .mic_packet(0, &loud(), now + Duration::from_secs(2))
            .unwrap();
        assert_eq!((a.kind, counter(&a)), (PayloadKind::Zeros, 4));
    }

    #[test]
    fn a_missing_or_restarting_hub_never_touches_the_other_ones_gate() {
        let t0 = Instant::now();
        let mut hubs = two_hubs();
        for n in 0..3000u32 {
            let now = t0 + BLOCK * n;
            hubs.receive(A, &return_packet("cam7", n, 1), now);
            // B is missing, then starts, then stops, then starts again from 0.
            if (500..1000).contains(&n) || n >= 2000 {
                hubs.receive(B, &return_packet("cam7", n % 500, 1), now);
            }
            let a = hubs.mic_packet(0, &loud(), now).unwrap();
            assert_eq!(a.kind == PayloadKind::Audio, n >= 7, "packet {n}");
            let b = hubs.mic_packet(1, &loud(), now).unwrap();
            assert!(b.kind == PayloadKind::Audio || is_all_zero(&b));
        }
        assert_eq!(hubs.views(t0 + BLOCK * 3000)[0].rx.rejected.len(), 0);
    }

    #[test]
    fn wrong_packets_from_a_hub_are_counted_by_reason_and_open_nothing() {
        let now = Instant::now();
        let mut hubs = two_hubs();
        let good = return_packet("cam7", 1, 5);
        let mut rate = good.clone();
        rate[4] = 4;
        for _ in 0..20 {
            hubs.receive(A, &return_packet("cam6", 1, 5), now);
            hubs.receive(A, &rate, now);
            hubs.receive(A, &good[..500], now);
            hubs.receive(A, &good, now); // the same counter again and again
        }
        let view = &hubs.views(now)[0];
        let expected = [
            (Reject::StreamName, 20),
            (Reject::SampleRate, 20),
            (Reject::Length, 20),
            (Reject::Counter, 19),
        ];
        assert_eq!(view.rx.rejected, BTreeMap::from(expected));
        assert_eq!(view.gate, GateState::ClosedTooFew);
        assert!(is_all_zero(&hubs.mic_packet(0, &loud(), now).unwrap()));
    }

    #[test]
    fn an_unconfigured_source_is_never_played_and_never_gets_the_mic() {
        let t0 = Instant::now();
        let mut hubs = two_hubs();
        let mut events = 0;
        for n in 0..100u32 {
            let now = t0 + BLOCK * n;
            events += usize::from(
                hubs.receive(C, &return_packet("cam7", n, 999), now)
                    .is_some(),
            );
            hubs.receive(C, &return_packet("cam6", n, 999), now);
            assert!(hubs.mix_block(now).iter().all(|&s| s == 0));
            for hub in 0..2 {
                let packet = hubs.mic_packet(hub, &loud(), now).unwrap();
                assert!(packet.to != C && is_all_zero(&packet));
            }
        }
        assert_eq!(events, 1, "logged once");
        assert_eq!(hubs.unconfigured_packets(), 100);
        assert_eq!(hubs.foreign_packets(), 100);
        assert_eq!(
            (hubs.unconfigured()[0].ip, hubs.unconfigured()[0].packets),
            (C, 100)
        );
        let last = hubs.unconfigured()[0].last;
        assert!(active(
            &hubs.unconfigured()[0],
            last + Duration::from_millis(9999)
        ));
        assert!(!active(&hubs.unconfigured()[0], last + UNCONFIGURED_ACTIVE));
        // It comes back after a pause: logged again.
        let back = hubs.receive(C, &return_packet("cam7", 0, 1), last + UNCONFIGURED_ACTIVE);
        assert_eq!(back, Some(Event::NewUnconfigured(C)));
    }

    #[test]
    fn only_the_last_four_unconfigured_sources_are_kept() {
        let t0 = Instant::now();
        let mut hubs = two_hubs();
        let mut logged = 0;
        for n in 0..50u8 {
            let ip = Ipv4Addr::new(127, 55, 1, n);
            let now = t0 + Duration::from_millis(u64::from(n));
            logged += usize::from(
                hubs.receive(ip, &return_packet("cam7", 0, 1), now)
                    .is_some(),
            );
        }
        let mut last: Vec<u8> = hubs
            .unconfigured()
            .iter()
            .map(|u| u.ip.octets()[3])
            .collect();
        last.sort_unstable();
        assert_eq!(last, [46, 47, 48, 49]);
        assert_eq!(
            (hubs.unconfigured_packets(), logged),
            (50, MAX_UNCONFIGURED)
        );
    }

    /// camera-box's case: a hub with several interfaces sends from one that is not configured.
    #[test]
    fn a_hub_that_moves_to_its_second_address_closes_the_gate_after_two_seconds() {
        let t0 = Instant::now();
        let mut hubs = Hubs::new("cam7", &[HubTarget::Literal(A)]);
        open(&mut hubs, A, 0, t0);
        assert_eq!(
            hubs.mic_packet(0, &loud(), t0).unwrap().kind,
            PayloadKind::Audio
        );
        let mut n = 8;
        let mut now = t0;
        while now < t0 + Duration::from_secs(4) {
            now += BLOCK;
            hubs.receive(C, &return_packet("cam7", n, 999), now);
            n += 1;
            let packet = hubs.mic_packet(0, &loud(), now).unwrap();
            assert_eq!(packet.to, A);
            let open = now < t0 + Duration::from_secs(2);
            assert_eq!(packet.kind == PayloadKind::Audio, open);
            assert!(open || is_all_zero(&packet));
            assert!(
                hubs.mix_block(now).iter().all(|&s| s.abs() <= 100),
                "C is never played"
            );
        }
        let view = &hubs.views(now)[0];
        assert_eq!((view.gate, view.rx.packets), (GateState::ClosedNoReturn, 8));
        assert_eq!(hubs.unconfigured()[0].ip, C);
        assert_eq!(hubs.unconfigured()[0].packets, u64::from(n) - 8);
    }

    #[test]
    fn a_packet_never_changes_an_address_and_a_hubs_address_feeds_only_that_hub() {
        let now = Instant::now();
        let mut hubs = two_hubs();
        for ip in [A, C, B, C] {
            open(&mut hubs, ip, 0, now);
        }
        let views = hubs.views(now);
        assert_eq!([views[0].address, views[1].address], [Some(A), Some(B)]);
        assert_eq!([views[0].rx.packets, views[1].rx.packets], [8, 8]);
    }

    #[test]
    fn a_lookup_moves_the_mic_and_closes_the_gate() {
        let now = Instant::now();
        let mut hubs = Hubs::new("cam7", &[HubTarget::Name("strih".into())]);
        assert!(hubs.mic_packet(0, &loud(), now).is_none(), "no address yet");
        let moved = |old, new| Event::Address {
            hub: "strih".into(),
            old,
            new,
        };
        assert_eq!(hubs.lookup_done(0, Ok(vec![A])), [moved(None, A)]);
        assert_eq!(hubs.views(now)[0].gate, GateState::ClosedNoReturn);
        open(&mut hubs, A, 0, now);
        assert_eq!(
            hubs.mic_packet(0, &loud(), now).unwrap().kind,
            PayloadKind::Audio
        );
        // Still in the answer: it stays, whatever the order.
        assert_eq!(hubs.lookup_done(0, Ok(vec![B, A])), []);
        assert_eq!(hubs.views(now)[0].gate, GateState::Open);

        assert_eq!(hubs.lookup_done(0, Ok(vec![B])), [moved(Some(A), B)]);
        assert_eq!(hubs.views(now)[0].gate, GateState::ClosedAddressChanged);
        let packet = hubs.mic_packet(0, &loud(), now).unwrap();
        assert_eq!((packet.to, is_all_zero(&packet)), (B, true));
        open(&mut hubs, A, 8, now);
        assert!(is_all_zero(&hubs.mic_packet(0, &loud(), now).unwrap()));
        assert!(
            hubs.mix_block(now).iter().all(|&s| s == 0),
            "nor is the old address played"
        );
    }

    #[test]
    fn a_failed_or_hung_lookup_keeps_the_address_and_says_so() {
        let t0 = Instant::now();
        let mut hubs = Hubs::new("cam7", &[HubTarget::Name("strih".into())]);
        hubs.lookup_done(0, Ok(vec![A]));
        let failed = |error: &str| Event::LookupFailed {
            hub: "strih".into(),
            error: error.into(),
            keeps: Some(A),
        };
        assert_eq!(hubs.lookup_done(0, Err("no".into())), [failed("no")]);
        assert_eq!(hubs.lookup_done(0, Err("no".into())), [], "logged once");
        let view = &hubs.views(t0)[0];
        assert_eq!((view.address, view.stale), (Some(A), true));
        assert_eq!(view.lookup_error.as_deref(), Some("no"));
        let unusable = hubs.lookup_done(0, Ok(vec![Ipv4Addr::UNSPECIFIED]));
        assert_eq!(unusable, [failed("no usable IPv4 address in [0.0.0.0]")]);

        let works = Event::LookupWorks {
            hub: "strih".into(),
        };
        assert_eq!(hubs.lookup_done(0, Ok(vec![A])), [works]);
        hubs.lookup_started(0, t0);
        assert!(!hubs.views(t0 + LOOKUP_STALE_AFTER)[0].stale);
        let view = &hubs.views(t0 + Duration::from_millis(5001))[0];
        assert_eq!((view.address, view.stale), (Some(A), true));
    }

    #[test]
    fn two_entries_with_one_address_are_served_once() {
        let now = Instant::now();
        let names = ["a", "b"].map(|n| HubTarget::Name(n.into()));
        let mut hubs = Hubs::new("cam7", &names);
        hubs.lookup_done(0, Ok(vec![A]));
        hubs.lookup_done(1, Ok(vec![A]));
        open(&mut hubs, A, 0, now);
        assert_eq!(
            hubs.mic_packet(0, &loud(), now).unwrap().kind,
            PayloadKind::Audio
        );
        assert!(hubs.mic_packet(1, &loud(), now).is_none());
        assert_eq!(hubs.views(now)[1].same_as.as_deref(), Some("a"));
        // The first entry moves away: the second one starts from a closed gate.
        hubs.lookup_done(0, Ok(vec![B]));
        let packet = hubs.mic_packet(1, &loud(), now).unwrap();
        assert_eq!((packet.to, is_all_zero(&packet)), (A, true));
    }

    #[test]
    fn a_send_error_is_reported_when_it_starts_and_when_it_ends() {
        let mut hubs = two_hubs();
        let audio = PayloadKind::Audio;
        assert!(matches!(
            hubs.sent(0, audio, Err(libc::EAGAIN)),
            Some(Event::SendFailing { .. })
        ));
        assert_eq!(hubs.sent(0, audio, Err(libc::ENETUNREACH)), None);
        assert!(matches!(
            hubs.sent(0, audio, Ok(())),
            Some(Event::SendWorks { .. })
        ));
        assert_eq!(hubs.sent(0, PayloadKind::Zeros, Ok(())), None);
        let views = hubs.views(Instant::now());
        let tx = &views[0].tx;
        assert_eq!((tx.audio, tx.zeros, tx.errors, tx.error), (1, 1, 2, None));
        assert_eq!(views[1].tx.errors, 0);
    }

    /// 30.11.2026: two hubs send the same stream name. In one shared buffer their blocks take
    /// turns at twice the rate. Here the headset gets their sum, sample for sample.
    #[test]
    fn two_hubs_with_one_stream_name_come_out_as_their_sum() {
        let t0 = Instant::now();
        let mut hubs = two_hubs();
        let mut shared = std::collections::VecDeque::new();
        let mut shared_out = Vec::new();
        for n in 0..1000u32 {
            let now = t0 + BLOCK * n;
            for (ip, value) in [(A, 1000i16), (B, 300)] {
                hubs.receive(ip, &return_packet("cam7", n, value), now);
                // The in-program buffer: one second, the oldest samples drop out.
                shared.extend([value; RETURN_SAMPLES]);
                while shared.len() > 48_000 {
                    shared.pop_front();
                }
            }
            let mixed = hubs.mix_block(now);
            let expected = if n < 3 { 0 } else { 1300 };
            assert!(
                mixed.iter().all(|&s| s == expected),
                "block {n}: {:?}",
                &mixed[..4]
            );
            shared_out.extend(shared.drain(..RETURN_SAMPLES));
        }
        assert!(
            shared_out.iter().all(|&s: &i16| s == 1000 || s == 300),
            "never the sum"
        );
        assert!(
            shared_out.windows(2).filter(|w| w[0] != w[1]).count() > 500,
            "chopped"
        );
        assert!(shared.len() > 40_000, "and held almost a second late");
    }

    #[test]
    fn the_sum_of_loud_hubs_is_limited_to_full_scale() {
        let t0 = Instant::now();
        let mut hubs = two_hubs();
        let mut block = [0; BLOCK_FRAMES * 2];
        for n in 0..10u32 {
            for ip in [A, B] {
                hubs.receive(ip, &return_packet("cam7", n, 30_000), t0 + BLOCK * n);
            }
            block = hubs.mix_block(t0 + BLOCK * n);
        }
        assert!(block.iter().all(|&s| s == i16::MAX));
    }

    #[test]
    fn a_new_run_closes_the_gates_and_empties_the_queues() {
        let now = Instant::now();
        let mut hubs = two_hubs();
        open(&mut hubs, A, 0, now);
        assert!(hubs.mix_block(now).iter().any(|&s| s != 0));
        hubs.start_run();
        assert!(hubs.mix_block(now).iter().all(|&s| s == 0));
        assert!(is_all_zero(&hubs.mic_packet(0, &loud(), now).unwrap()));
        // The card's frame count starts over; the stream is played again from the fixed depth.
        for n in 0..1000u32 {
            let at = now + BLOCK * n;
            hubs.receive(A, &return_packet("cam7", 100 + n, 50), at);
            let expected = if n < 3 { 0 } else { 50 };
            assert!(
                hubs.mix_block(at).iter().all(|&s| s == expected),
                "block {n}"
            );
        }
        let view = &hubs.views(now + BLOCK * 1000)[0];
        assert_eq!((view.underruns, view.queue.resyncs), (0, 0));
    }

    #[test]
    fn a_card_that_stood_still_starts_again_from_the_fixed_depth() {
        let t0 = Instant::now();
        let mut hubs = two_hubs();
        for step in 0..200u32 {
            // The card takes no block for half a second, the hub keeps sending.
            let now = t0 + BLOCK * step;
            hubs.receive(A, &return_packet("cam7", step, 50), now);
            if !(50..144).contains(&step) {
                hubs.mix_block(now);
            }
        }
        let depth = hubs.hubs[0].queue.queued();
        assert!(
            depth <= crate::return_queue::TARGET_FRAMES + BLOCK_FRAMES,
            "{depth}"
        );
    }
}
