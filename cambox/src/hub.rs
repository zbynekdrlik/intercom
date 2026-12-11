//! The one configured hub: its address, privacy gate, frame counter, return queue and counters
//! (owner 30.11.2026: each camera talks to exactly ONE hub). Pure apart from the time the caller
//! passes in: the threads share it behind one mutex and never do I/O or log while they hold it.
//!
//! - The mic goes to the hub's current address and nowhere else. No received packet can change it.
//! - Return audio is played only from that address. Our stream name from any other address is
//!   dropped, counted and shown, never mixed in (on 30.11.2026 two senders of one stream name were
//!   interleaved into chopped audio).

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use intercom_audio::vban_jitter::NetworkFillStats;

use crate::config::{usable_hub_address, HubTarget};
use crate::gate::{GateState, MicAudio, PayloadKind, ReturnGate};
use crate::levels::peak;
use crate::return_queue::{CardClock, ReturnQueue, BLOCK_FRAMES};
use crate::wire::{
    has_name, mic_packet, mute_command, name_field, parse_return, NameField, Reject,
};

/// A lookup that takes longer makes the hub's address stale.
pub const LOOKUP_STALE_AFTER: Duration = Duration::from_secs(5);

/// The unconfigured sources kept for the status.
pub const MAX_UNCONFIGURED: usize = 4;

/// An unconfigured source counts as active for this long after its last packet.
pub const UNCONFIGURED_ACTIVE: Duration = Duration::from_secs(10);

/// A packet ready to be sent to the hub.
pub struct MicPacket {
    pub to: Ipv4Addr,
    pub bytes: Vec<u8>,
    pub kind: PayloadKind,
}

/// The hub sends each mute command a few times (UDP, intercom#80) with one id: a repeat of the
/// last applied id within this long is the same command.
pub const COMMAND_REPEAT_WINDOW: Duration = Duration::from_secs(2);

/// A sender on another address than the hub's, using our stream name.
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
        old: Option<Ipv4Addr>,
        new: Ipv4Addr,
    },
    LookupFailed {
        error: String,
        keeps: Option<Ipv4Addr>,
    },
    LookupWorks,
    NewUnconfigured(Ipv4Addr),
    SendFailing(String),
    SendWorks,
    /// The hub's mute command (intercom#80): the receive thread mutes the mic after the lock.
    RemoteMute {
        id: u32,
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

/// What the status shows of the hub.
#[derive(Debug, Clone)]
pub struct HubView {
    /// The config entry exactly as written.
    pub entry: String,
    pub address: Option<Ipv4Addr>,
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

pub struct HubLink {
    stream: NameField,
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
    unconfigured: Vec<Unconfigured>,
    unconfigured_packets: u64,
    foreign_packets: u64,
    clock: CardClock,
    /// The highest sample of the hub's return audio as it arrived, since the status took it.
    received_peak: u16,
    /// Return packets since the status took the peak.
    received_since_peak: u64,
    /// The last mute command taken from the hub: its id and when (intercom#80).
    last_command: Option<(u32, Instant)>,
}

impl HubLink {
    /// `entry` is the config's `hub` exactly as written, `target` what it means.
    pub fn new(stream_name: &str, entry: &str, target: &HubTarget) -> Self {
        let address = match target {
            HubTarget::Literal(ip) => Some(*ip),
            HubTarget::Name(_) => None,
        };
        HubLink {
            stream: name_field(stream_name),
            entry: entry.to_string(),
            literal: address.is_some(),
            address,
            lookup_started: None,
            lookup_error: None,
            gate: ReturnGate::default(),
            counter: 0,
            queue: ReturnQueue::default(),
            tx: TxStats::default(),
            rx: RxStats::default(),
            unconfigured: Vec::new(),
            unconfigured_packets: 0,
            foreign_packets: 0,
            clock: CardClock::default(),
            received_peak: 0,
            received_since_peak: 0,
            last_command: None,
        }
    }

    /// A hub at an IPv4 literal (the tests).
    pub fn literal(stream_name: &str, ip: Ipv4Addr) -> Self {
        Self::new(stream_name, &ip.to_string(), &HubTarget::Literal(ip))
    }

    // --- the address ---------------------------------------------------------------------------

    pub fn lookup_started(&mut self, now: Instant) {
        self.lookup_started = Some(now);
    }

    /// A lookup ended. The address in use stays while it is still in the answer, else the first
    /// usable one is taken. A failed lookup keeps the last good address.
    pub fn lookup_done(&mut self, answer: Result<Vec<Ipv4Addr>, String>) -> Vec<Event> {
        self.lookup_started = None;
        let mut events = Vec::new();
        let current = self.address;
        let usable = answer.and_then(|ips| {
            let keep = current.filter(|ip| ips.contains(ip));
            keep.or_else(|| ips.iter().copied().find(|ip| usable_hub_address(*ip)))
                .ok_or_else(|| format!("no usable IPv4 address in {ips:?}"))
        });
        match usable {
            Ok(ip) => {
                if self.lookup_error.take().is_some() {
                    events.push(Event::LookupWorks);
                }
                if self.address != Some(ip) {
                    let old = self.address.replace(ip);
                    if old.is_some() {
                        self.gate.address_changed();
                    } else {
                        self.gate.reset();
                    }
                    self.queue.clear();
                    events.push(Event::Address { old, new: ip });
                }
            }
            Err(error) => {
                if self.lookup_error.as_ref() != Some(&error) {
                    events.push(Event::LookupFailed {
                        error: error.clone(),
                        keeps: self.address,
                    });
                }
                self.lookup_error = Some(error);
            }
        }
        events
    }

    // --- receive -------------------------------------------------------------------------------

    /// A datagram arrived from `from`. Only the hub's own address feeds its gate and queue, and
    /// only it can mute the mic (intercom#80: a TEXT `mute` on our own stream name; another name
    /// or body is counted as a non-audio reject, like before).
    pub fn receive(&mut self, from: Ipv4Addr, data: &[u8], now: Instant) -> Option<Event> {
        if self.address != Some(from) {
            return self.receive_unconfigured(from, data, now);
        }
        if let Some(id) = mute_command(data, &self.stream) {
            return self.mute_command(id, now);
        }
        let packet = match parse_return(data, &self.stream) {
            Ok(packet) => packet,
            Err(reason) => {
                *self.rx.rejected.entry(reason).or_default() += 1;
                return None;
            }
        };
        match self.gate.valid_packet(packet.counter, now) {
            Ok(skipped) => self.rx.lost += u64::from(skipped),
            Err(_) => *self.rx.rejected.entry(Reject::Counter).or_default() += 1,
        }
        // The counter only matters to the gate: a restarted hub is heard at once, as before.
        self.rx.packets += 1;
        self.rx.last = Some(now);
        // Before the queue: what the hub sent, whatever the queue makes of it (intercom#59).
        self.received_peak = self.received_peak.max(peak(&packet.samples));
        self.received_since_peak += 1;
        let card_s = self.clock.seconds(now);
        self.queue.push(&packet.samples, card_s, now);
        None
    }

    /// One copy of the hub's mute command: the first of its id is the event, its repeats are not.
    fn mute_command(&mut self, id: u32, now: Instant) -> Option<Event> {
        let repeat = self.last_command.is_some_and(|(last, at)| {
            last == id && now.saturating_duration_since(at) < COMMAND_REPEAT_WINDOW
        });
        if repeat {
            return None;
        }
        self.last_command = Some((id, now));
        Some(Event::RemoteMute { id })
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

    /// The packet for this mic block through the gate. `None` without an address. Call it only
    /// while the mic is unmuted.
    pub fn mic_packet(&mut self, mic: &MicAudio, now: Instant) -> Option<MicPacket> {
        let to = self.address?;
        let payload = self.gate.payload(mic, now);
        let bytes = mic_packet(&self.stream, self.counter, &payload);
        self.counter = self.counter.wrapping_add(1);
        Some(MicPacket {
            to,
            bytes,
            kind: payload.kind(),
        })
    }

    /// The send of a [`MicPacket`] ended: `Err` = its OS error. An event only on a change.
    pub fn sent(&mut self, kind: PayloadKind, result: Result<(), i32>) -> Option<Event> {
        match result {
            Ok(()) => {
                match kind {
                    PayloadKind::Audio => self.tx.audio += 1,
                    PayloadKind::Zeros => self.tx.zeros += 1,
                }
                self.tx.error.take().map(|_| Event::SendWorks)
            }
            Err(errno) => {
                self.tx.errors += 1;
                let started = self.tx.error.replace(errno).is_none();
                started.then(|| {
                    Event::SendFailing(std::io::Error::from_raw_os_error(errno).to_string())
                })
            }
        }
    }

    // --- playback ------------------------------------------------------------------------------

    /// An audio run starts: the gate is closed and the queue is empty.
    pub fn start_run(&mut self) {
        self.gate.reset();
        // The card's clock starts over, and the card may be another one.
        self.clock = CardClock::default();
        self.queue.clear();
    }

    /// The card lost time (a capture overrun): the queue starts again from its fixed depth.
    pub fn restart_queue(&mut self) {
        self.queue.restart();
    }

    /// Take one block of return audio (interleaved stereo).
    pub fn play_block(&mut self, now: Instant) -> [i16; BLOCK_FRAMES * 2] {
        if self.clock.block(now) {
            self.queue.restart();
        }
        self.queue.render_block()
    }

    // --- status --------------------------------------------------------------------------------

    /// The peak of the return audio that arrived since the last call; `None` = no packet came.
    pub fn take_received_peak(&mut self) -> Option<u16> {
        let peak = std::mem::take(&mut self.received_peak);
        (std::mem::take(&mut self.received_since_peak) > 0).then_some(peak)
    }

    /// Return packets in the right format since the start.
    pub fn received_total(&self) -> u64 {
        self.rx.packets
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

    #[cfg(test)]
    fn queued(&self) -> usize {
        self.queue.queued()
    }

    pub fn view(&mut self, now: Instant) -> HubView {
        HubView {
            entry: self.entry.clone(),
            address: self.address,
            stale: !self.literal
                && (self.lookup_error.is_some()
                    || self
                        .lookup_started
                        .is_some_and(|t| now.saturating_duration_since(t) > LOOKUP_STALE_AFTER)),
            lookup_error: self.lookup_error.clone(),
            gate: self.gate.state(now),
            valid_last_second: self.gate.valid_last_second(now),
            last_valid_age: self.gate.last_valid_age(now),
            tx: self.tx.clone(),
            rx: self.rx.clone(),
            queue: self.queue.stats(),
            underruns: self.queue.underruns(),
        }
    }
}

/// Whether an unconfigured source has sent lately.
pub fn active(source: &Unconfigured, now: Instant) -> bool {
    now.saturating_duration_since(source.last) < UNCONFIGURED_ACTIVE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::return_packet;
    use intercom_vban::VBAN_HEADER_SIZE;

    const A: Ipv4Addr = Ipv4Addr::new(127, 55, 0, 1);
    const B: Ipv4Addr = Ipv4Addr::new(127, 55, 0, 2);
    const C: Ipv4Addr = Ipv4Addr::new(127, 55, 0, 3);
    const BLOCK: Duration = Duration::from_nanos(5_333_333);

    fn hub() -> HubLink {
        HubLink::literal("cam7", A)
    }

    fn named() -> HubLink {
        HubLink::new("cam7", "Strih.lan.", &HubTarget::Name("strih.lan".into()))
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
    fn open(hub: &mut HubLink, ip: Ipv4Addr, first: u32, now: Instant) {
        for n in first..first + 8 {
            hub.receive(ip, &return_packet("cam7", n, 100), now);
        }
    }

    /// intercom#59: the return audio's peak as it arrives, only from the hub, taken once.
    #[test]
    fn the_received_peak_is_the_hubs_return_audio_before_the_queue() {
        let now = Instant::now();
        let mut hub = hub();
        assert_eq!(hub.take_received_peak(), None, "no packet: not measured");
        let mut samples = [-20i16; crate::wire::RETURN_SAMPLES];
        samples[7] = -9000;
        hub.receive(A, &crate::wire::return_packet_of("cam7", 0, &samples), now);
        hub.receive(A, &return_packet("cam7", 1, 300), now);
        // Neither another sender nor a wrong packet counts.
        hub.receive(B, &return_packet("cam7", 0, i16::MAX), now);
        hub.receive(A, &return_packet("cam8", 2, i16::MAX), now);
        assert_eq!(hub.take_received_peak(), Some(9000));
        assert_eq!(hub.take_received_peak(), None, "taken");
        hub.receive(A, &return_packet("cam7", 3, 0), now);
        assert_eq!(
            hub.take_received_peak(),
            Some(0),
            "silence arrived: measured"
        );
    }

    #[test]
    fn the_gate_decides_audio_or_zeros_and_the_counter_runs_on() {
        let now = Instant::now();
        let mut hub = hub();
        for n in 0..3 {
            let packet = hub.mic_packet(&loud(), now).unwrap();
            assert_eq!(
                (packet.to, packet.kind, counter(&packet)),
                (A, PayloadKind::Zeros, n)
            );
            assert!(is_all_zero(&packet));
        }
        open(&mut hub, A, 0, now);
        let packet = hub.mic_packet(&loud(), now).unwrap();
        assert_eq!((packet.kind, counter(&packet)), (PayloadKind::Audio, 3));
        // Back to zeros after 2 s: the counter still runs on.
        let packet = hub
            .mic_packet(&loud(), now + Duration::from_secs(2))
            .unwrap();
        assert_eq!((packet.kind, counter(&packet)), (PayloadKind::Zeros, 4));
        assert!(is_all_zero(&packet));
    }

    #[test]
    fn wrong_packets_from_the_hub_are_counted_by_reason_and_open_nothing() {
        let now = Instant::now();
        let mut hub = hub();
        let good = return_packet("cam7", 1, 5);
        let mut rate = good.clone();
        rate[4] = 4;
        for _ in 0..20 {
            hub.receive(A, &return_packet("cam6", 1, 5), now);
            hub.receive(A, &rate, now);
            hub.receive(A, &good[..500], now);
            hub.receive(A, &good, now); // the same counter again and again
        }
        let view = hub.view(now);
        let expected = [
            (Reject::StreamName, 20),
            (Reject::SampleRate, 20),
            (Reject::Length, 20),
            (Reject::Counter, 19),
        ];
        assert_eq!(view.rx.rejected, BTreeMap::from(expected));
        assert_eq!(view.gate, GateState::ClosedTooFew);
        assert!(is_all_zero(&hub.mic_packet(&loud(), now).unwrap()));
    }

    #[test]
    fn an_unconfigured_source_is_never_played_and_never_gets_the_mic() {
        let t0 = Instant::now();
        let mut hub = hub();
        let mut events = 0;
        for n in 0..100u32 {
            let now = t0 + BLOCK * n;
            events += usize::from(
                hub.receive(C, &return_packet("cam7", n, 999), now)
                    .is_some(),
            );
            hub.receive(C, &return_packet("cam6", n, 999), now);
            assert!(hub.play_block(now).iter().all(|&s| s == 0));
            let packet = hub.mic_packet(&loud(), now).unwrap();
            assert!(packet.to == A && is_all_zero(&packet));
        }
        assert_eq!(events, 1, "logged once");
        assert_eq!(
            (hub.unconfigured_packets(), hub.foreign_packets()),
            (100, 100)
        );
        let source = hub.unconfigured()[0];
        assert_eq!((source.ip, source.packets), (C, 100));
        assert!(active(&source, source.last + Duration::from_millis(9999)));
        assert!(!active(&source, source.last + UNCONFIGURED_ACTIVE));
        // It comes back after a pause: logged again.
        let back = hub.receive(
            C,
            &return_packet("cam7", 0, 1),
            source.last + UNCONFIGURED_ACTIVE,
        );
        assert_eq!(back, Some(Event::NewUnconfigured(C)));
    }

    #[test]
    fn only_the_last_four_unconfigured_sources_are_kept() {
        let t0 = Instant::now();
        let mut hub = hub();
        let mut logged = 0;
        for n in 0..50u8 {
            let ip = Ipv4Addr::new(127, 55, 1, n);
            let now = t0 + Duration::from_millis(u64::from(n));
            logged += usize::from(hub.receive(ip, &return_packet("cam7", 0, 1), now).is_some());
        }
        let mut last: Vec<u8> = hub
            .unconfigured()
            .iter()
            .map(|u| u.ip.octets()[3])
            .collect();
        last.sort_unstable();
        assert_eq!(last, [46, 47, 48, 49]);
        assert_eq!((hub.unconfigured_packets(), logged), (50, MAX_UNCONFIGURED));
    }

    /// camera-box's case: a hub with several interfaces sends from one that is not configured.
    #[test]
    fn a_hub_that_moves_to_its_second_address_closes_the_gate_after_two_seconds() {
        let t0 = Instant::now();
        let mut hub = hub();
        open(&mut hub, A, 0, t0);
        assert_eq!(
            hub.mic_packet(&loud(), t0).unwrap().kind,
            PayloadKind::Audio
        );
        let (mut n, mut now) = (8, t0);
        while now < t0 + Duration::from_secs(4) {
            now += BLOCK;
            hub.receive(C, &return_packet("cam7", n, 999), now);
            n += 1;
            let packet = hub.mic_packet(&loud(), now).unwrap();
            assert_eq!(packet.to, A);
            let open = now < t0 + Duration::from_secs(2);
            assert_eq!(packet.kind == PayloadKind::Audio, open);
            assert!(open || is_all_zero(&packet));
            assert!(
                hub.play_block(now).iter().all(|&s| s.abs() <= 100),
                "C is never played"
            );
        }
        let view = hub.view(now);
        assert_eq!((view.gate, view.rx.packets), (GateState::ClosedNoReturn, 8));
        assert_eq!(hub.unconfigured()[0].ip, C);
        assert_eq!(hub.unconfigured()[0].packets, u64::from(n) - 8);
    }

    #[test]
    fn a_packet_never_changes_the_address() {
        let now = Instant::now();
        let mut hub = hub();
        for ip in [C, B, C] {
            open(&mut hub, ip, 0, now);
        }
        let view = hub.view(now);
        assert_eq!((view.address, view.rx.packets), (Some(A), 0));
    }

    #[test]
    fn a_lookup_moves_the_mic_and_closes_the_gate() {
        let now = Instant::now();
        let mut hub = named();
        assert!(hub.mic_packet(&loud(), now).is_none(), "no address yet");
        let moved = |old, new| Event::Address { old, new };
        assert_eq!(hub.lookup_done(Ok(vec![A])), [moved(None, A)]);
        assert_eq!(hub.view(now).gate, GateState::ClosedNoReturn);
        assert_eq!(hub.view(now).entry, "Strih.lan.");
        open(&mut hub, A, 0, now);
        assert_eq!(
            hub.mic_packet(&loud(), now).unwrap().kind,
            PayloadKind::Audio
        );
        // Still in the answer: it stays, whatever the order.
        assert_eq!(hub.lookup_done(Ok(vec![B, A])), []);
        assert_eq!(hub.view(now).gate, GateState::Open);

        assert_eq!(hub.lookup_done(Ok(vec![B])), [moved(Some(A), B)]);
        assert_eq!(hub.view(now).gate, GateState::ClosedAddressChanged);
        let packet = hub.mic_packet(&loud(), now).unwrap();
        assert_eq!((packet.to, is_all_zero(&packet)), (B, true));
        open(&mut hub, A, 8, now);
        assert!(is_all_zero(&hub.mic_packet(&loud(), now).unwrap()));
        assert!(
            hub.play_block(now).iter().all(|&s| s == 0),
            "nor is the old address played"
        );
    }

    #[test]
    fn a_failed_or_hung_lookup_keeps_the_address_and_says_so() {
        let t0 = Instant::now();
        let mut hub = named();
        hub.lookup_done(Ok(vec![A]));
        let failed = |error: &str| Event::LookupFailed {
            error: error.into(),
            keeps: Some(A),
        };
        assert_eq!(hub.lookup_done(Err("no".into())), [failed("no")]);
        assert_eq!(hub.lookup_done(Err("no".into())), [], "logged once");
        let view = hub.view(t0);
        assert_eq!((view.address, view.stale), (Some(A), true));
        assert_eq!(view.lookup_error.as_deref(), Some("no"));
        let unusable = hub.lookup_done(Ok(vec![Ipv4Addr::UNSPECIFIED]));
        assert_eq!(unusable, [failed("no usable IPv4 address in [0.0.0.0]")]);

        assert_eq!(hub.lookup_done(Ok(vec![A])), [Event::LookupWorks]);
        hub.lookup_started(t0);
        assert!(!hub.view(t0 + LOOKUP_STALE_AFTER).stale);
        let view = hub.view(t0 + Duration::from_millis(5001));
        assert_eq!((view.address, view.stale), (Some(A), true));
        assert!(
            !HubLink::literal("cam7", A).view(t0).stale,
            "a literal is never stale"
        );
    }

    #[test]
    fn a_send_error_is_reported_when_it_starts_and_when_it_ends() {
        let mut hub = hub();
        let audio = PayloadKind::Audio;
        assert!(matches!(
            hub.sent(audio, Err(libc::EAGAIN)),
            Some(Event::SendFailing(_))
        ));
        assert_eq!(hub.sent(audio, Err(libc::ENETUNREACH)), None);
        assert_eq!(hub.sent(audio, Ok(())), Some(Event::SendWorks));
        assert_eq!(hub.sent(PayloadKind::Zeros, Ok(())), None);
        let tx = hub.view(Instant::now()).tx;
        assert_eq!((tx.audio, tx.zeros, tx.errors, tx.error), (1, 1, 2, None));
    }

    /// 30.11.2026: two senders used the same stream name, and the in-program buffer took both, so
    /// their blocks took turns at twice the rate. Here only the hub's own stream plays, sample for
    /// sample, whichever packet comes first.
    #[test]
    fn a_second_sender_of_the_stream_name_never_chops_the_hubs_audio() {
        for second_first in [false, true] {
            let t0 = Instant::now();
            let mut hub = hub();
            for n in 0..1000u32 {
                let now = t0 + BLOCK * n;
                let mut order = [(A, 1000i16), (B, 300)];
                if second_first {
                    order.reverse();
                }
                for (ip, value) in order {
                    hub.receive(ip, &return_packet("cam7", n, value), now);
                }
                let played = hub.play_block(now);
                let expected = if n < 3 { 0 } else { 1000 };
                assert!(
                    played.iter().all(|&s| s == expected),
                    "block {n}: {:?}",
                    &played[..4]
                );
            }
            assert_eq!(hub.unconfigured()[0].packets, 1000);
            assert_eq!(hub.view(t0 + BLOCK * 1000).rx.packets, 1000);
        }
    }

    #[test]
    fn a_new_run_closes_the_gate_and_empties_the_queue() {
        let now = Instant::now();
        let mut hub = hub();
        open(&mut hub, A, 0, now);
        assert!(hub.play_block(now).iter().any(|&s| s != 0));
        hub.start_run();
        assert!(hub.play_block(now).iter().all(|&s| s == 0));
        assert!(is_all_zero(&hub.mic_packet(&loud(), now).unwrap()));
        // The card's frame count starts over; the stream plays again from the fixed depth.
        for n in 0..1000u32 {
            let at = now + BLOCK * n;
            hub.receive(A, &return_packet("cam7", 100 + n, 50), at);
            let expected = if n < 3 { 0 } else { 50 };
            assert!(
                hub.play_block(at).iter().all(|&s| s == expected),
                "block {n}"
            );
        }
        let view = hub.view(now + BLOCK * 1000);
        assert_eq!((view.underruns, view.queue.resyncs), (0, 0));
    }

    #[test]
    fn a_card_that_stood_still_starts_again_from_the_fixed_depth() {
        let t0 = Instant::now();
        let mut hub = hub();
        for step in 0..200u32 {
            // The card takes no block for half a second, the hub keeps sending.
            let now = t0 + BLOCK * step;
            hub.receive(A, &return_packet("cam7", step, 50), now);
            if !(50..144).contains(&step) {
                hub.play_block(now);
            }
        }
        let depth = hub.queued();
        assert!(
            depth <= crate::return_queue::TARGET_FRAMES + BLOCK_FRAMES,
            "{depth}"
        );
    }

    fn mute(name: &str, id: u32, body: &str) -> Vec<u8> {
        intercom_vban::VbanText::encode(name, id, body)
    }

    /// intercom#80: the hub's TEXT `mute` on our own stream name is a mute event, once per
    /// command id: the hub sends each command a few times.
    #[test]
    fn the_hubs_mute_command_is_one_event_per_command_80() {
        let mut hub = hub();
        let t0 = Instant::now();
        assert_eq!(
            hub.receive(A, &mute("cam7", 41, "mute"), t0),
            Some(Event::RemoteMute { id: 41 })
        );
        for ms in [20, 40, 1999] {
            let at = t0 + Duration::from_millis(ms);
            assert_eq!(
                hub.receive(A, &mute("cam7", 41, "mute"), at),
                None,
                "a repeat"
            );
        }
        let next = t0 + Duration::from_millis(500);
        assert_eq!(
            hub.receive(A, &mute("cam7", 42, "mute"), next),
            Some(Event::RemoteMute { id: 42 }),
            "a new command"
        );
        // The same id again long after (a restarted hub can reuse an id): a new command.
        let later = next + COMMAND_REPEAT_WINDOW;
        assert_eq!(
            hub.receive(A, &mute("cam7", 42, "mute"), later),
            Some(Event::RemoteMute { id: 42 })
        );
        assert_eq!(
            hub.view(later).rx.packets,
            0,
            "a command is no audio packet"
        );
        assert!(hub.view(later).rx.rejected.is_empty());
    }

    /// intercom#80: only the hub's address, our own stream name and the body `mute` can mute.
    #[test]
    fn a_mute_command_from_anyone_else_or_for_anything_else_is_ignored_80() {
        let mut hub = hub();
        let now = Instant::now();
        // Another sender with our stream name: counted as an unconfigured source, never a mute.
        assert_eq!(
            hub.receive(B, &mute("cam7", 1, "mute"), now),
            Some(Event::NewUnconfigured(B))
        );
        assert_eq!(hub.receive(C, &mute("cam3", 2, "mute"), now), None);
        // From the hub, but another stream name or another body: a non-audio reject as before.
        assert_eq!(hub.receive(A, &mute("cam3", 3, "mute"), now), None);
        assert_eq!(hub.receive(A, &mute("cam7", 4, "unmute"), now), None);
        assert_eq!(hub.receive(A, &mute("cam7", 5, "MUTE"), now), None);
        let view = hub.view(now);
        assert_eq!(
            view.rx.rejected,
            BTreeMap::from([(Reject::NotAudio, 3)]),
            "the wrong name and the two wrong bodies"
        );
        assert_eq!((hub.unconfigured_packets(), hub.foreign_packets()), (1, 1));
        // A named hub with no address yet takes no command at all: the sender is a stranger.
        let mut named = named();
        assert_eq!(
            named.receive(A, &mute("cam7", 6, "mute"), now),
            Some(Event::NewUnconfigured(A))
        );
    }
}
