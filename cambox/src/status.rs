//! The read-only status: one JSON snapshot a second, built on its own thread. A page request only
//! reads the last one, so it never waits for the audio. A value that was not measured is `null`
//! with the reason, never 0.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;

use crate::audio_loop::{RunState, Shared};
use crate::button_reader::{ButtonShared, ButtonStatus};
use crate::config::Config;
use crate::gate::GateState;
use crate::hubs::{active, HubView};
use crate::mute::Cause;
use crate::return_queue::TARGET_FRAMES;
use crate::sender::lock;
use crate::wire::SAMPLE_RATE;

pub const SCHEMA_VERSION: u32 = 1;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const COMMIT: &str = env!("INTERCOM_GIT_COMMIT");

/// How often a snapshot is made, and when an old one means the status itself is broken.
pub const SNAPSHOT_EVERY: Duration = Duration::from_secs(1);
const SNAPSHOT_OLD: Duration = Duration::from_secs(5);

/// The quietest level shown.
const FLOOR_DBFS: f64 = -120.0;

/// A measured value, or `null` and why there is none.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Measured<T> {
    pub value: Option<T>,
    pub reason: Option<&'static str>,
}

impl<T> Measured<T> {
    fn new(value: Option<T>, reason: &'static str) -> Self {
        let reason = value.is_none().then_some(reason);
        Measured { value, reason }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MuteStatus {
    pub muted: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ButtonView {
    pub enabled: bool,
    pub readable: bool,
    /// The N of each `/dev/input/eventN` that is read.
    pub devices: Vec<u32>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CardView {
    pub id: String,
    /// `running` = the card and UDP 6980 are both held, `waiting` = neither is.
    pub state: &'static str,
    pub last_error: Option<String>,
    pub capture_rate_hz: Measured<f64>,
    pub playback_rate_hz: Measured<f64>,
    pub playback_queue_frames: Measured<u64>,
    /// The peak of what was written to the card in the last second.
    pub output_level_dbfs: Measured<f64>,
    pub output_level_note: &'static str,
    pub capture_overruns: u64,
    pub playback_underruns: u64,
    pub playback_reopens: u64,
    pub playback_reopens_refused: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HubStatus {
    /// The config entry exactly as written.
    pub hub: String,
    pub name: String,
    pub address: Measured<String>,
    /// The earlier entry with the same address: that one is served, this one is not.
    pub same_address_as: Option<String>,
    pub address_stale: bool,
    pub last_dns_error: Option<String>,
    /// What the mic does for this hub now.
    pub mic_tx: &'static str,
    /// The gate alone, also while muted.
    pub gate: &'static str,
    pub send_error: Option<String>,
    pub audio_packets_sent: u64,
    pub zero_packets_sent: u64,
    pub send_errors: u64,
    pub tx_packets_per_s: Measured<f64>,
    pub valid_packets_last_second: usize,
    pub last_valid_packet_age_ms: Measured<u64>,
    /// Packets from this hub's address that were not valid, by reason.
    pub rejected_packets: BTreeMap<&'static str, u64>,
    pub rx_packets: u64,
    pub rx_packets_per_s: Measured<f64>,
    pub last_packet_age_ms: Measured<u64>,
    pub lost_packets: u64,
    pub queue_depth_frames: Measured<usize>,
    pub queue_underruns: u64,
    pub queue_resyncs: u64,
    /// The hub's clock against the card's, as the queue follows it.
    pub clock_ppm: Measured<f64>,
}

/// One hub that does not work fully.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Degraded {
    /// The config entry exactly as written.
    pub hub: String,
    /// `closed_no_return`, `closed_too_few`, `closed_address_changed`, `unresolved`, `send_error`
    /// or `duplicate_address`, as in `hubs[].mic_tx`.
    pub reason: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnconfiguredView {
    pub ip: String,
    pub packets: u64,
    pub last_packet_age_ms: u64,
    /// It sent in the last 10 s.
    pub active: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub schema_version: u32,
    pub service: &'static str,
    pub version: &'static str,
    pub commit: &'static str,
    /// New at every start. Every counter starts at 0 with it.
    pub run_id: String,
    pub started_unix_s: u64,
    pub uptime_s: u64,
    /// How old this snapshot is.
    pub snapshot_age_ms: u64,
    pub stream_name: String,
    /// At least one configured hub's gate is open, and the card, the button and the senders are
    /// fine. In the normal layout a camera reaches only its own venue's hub.
    pub healthy: bool,
    /// Why `healthy` is false.
    pub reasons: Vec<String>,
    /// What is wrong with single hubs, also while `healthy` is true: a closed gate, no address, a
    /// stale address, failing sends. A check that needs every hub (the joint layout) requires this
    /// to be empty.
    pub degraded_reasons: Vec<Degraded>,
    /// `user`, `start`, or the code of the fault that muted an open mic. Unmuted: `user`.
    pub mute_reason: &'static str,
    pub mute: MuteStatus,
    pub button: ButtonView,
    pub card: CardView,
    /// The fixed depth of every return queue. It never changes while the service runs.
    pub return_target_frames: usize,
    pub return_target_ms: f64,
    pub hubs: Vec<HubStatus>,
    /// Other senders of our stream name. They are never played and never get the mic.
    pub unconfigured_sources: Vec<UnconfiguredView>,
    pub unconfigured_packets: u64,
    /// Packets from other addresses without our stream name.
    pub foreign_packets: u64,
}

/// The counters at the last snapshot, for the rates.
struct Previous {
    at: Instant,
    captured: u64,
    written: u64,
    played: (u64, u64),
    /// Per hub: sent and received packets.
    hubs: Vec<(u64, u64)>,
}

pub struct StatusBuilder {
    stream_name: String,
    card: String,
    run_id: String,
    started: Instant,
    started_unix_s: u64,
    previous: Option<Previous>,
}

fn run_id(started_unix_s: u64) -> String {
    let uuid = std::fs::read_to_string("/proc/sys/kernel/random/uuid");
    uuid.map(|text| text.trim().to_string())
        .unwrap_or_else(|_| format!("{started_unix_s}-{}", std::process::id()))
}

fn millis(age: Option<Duration>) -> Option<u64> {
    age.map(|age| age.as_millis() as u64)
}

fn one_decimal(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn gate_name(gate: GateState) -> &'static str {
    match gate {
        GateState::Open => "open",
        GateState::ClosedNoReturn => "closed_no_return",
        GateState::ClosedTooFew => "closed_too_few",
        GateState::ClosedAddressChanged => "closed_address_changed",
    }
}

fn mic_tx(view: &HubView, muted: bool) -> &'static str {
    if muted {
        "muted"
    } else if view.address.is_none() {
        "unresolved"
    } else if view.same_as.is_some() {
        "duplicate_address"
    } else if view.tx.error.is_some() {
        "send_error"
    } else {
        gate_name(view.gate)
    }
}

impl StatusBuilder {
    pub fn new(config: &Config) -> Self {
        let since_epoch = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let started_unix_s = since_epoch.map_or(0, |d| d.as_secs());
        StatusBuilder {
            stream_name: config.stream_name.clone(),
            card: config.card.clone(),
            run_id: run_id(started_unix_s),
            started: Instant::now(),
            started_unix_s,
            previous: None,
        }
    }

    pub fn build(&mut self, shared: &Shared, button: &ButtonShared, now: Instant) -> Status {
        let (muted, reason) = shared.mute.status();
        let (views, unconfigured, unconfigured_packets, foreign_packets) = {
            let mut hubs = lock(&shared.hubs);
            (
                hubs.views(now),
                hubs.unconfigured().to_vec(),
                hubs.unconfigured_packets(),
                hubs.foreign_packets(),
            )
        };
        let load = |counter: &std::sync::atomic::AtomicU64| counter.load(Ordering::Relaxed);
        let audio = &shared.audio;
        let current = Previous {
            at: now,
            captured: load(&audio.captured_frames),
            written: load(&audio.written_frames),
            played: (load(&audio.played_frames), load(&audio.played_ns)),
            hubs: views
                .iter()
                .map(|v| (v.tx.audio + v.tx.zeros, v.rx.packets))
                .collect(),
        };
        let previous = self.previous.take();
        let rate = |count: fn(&Previous, usize) -> u64, hub: usize| {
            let previous = previous.as_ref()?;
            let seconds = now.saturating_duration_since(previous.at).as_secs_f64();
            let new = count(&current, hub).saturating_sub(count(previous, hub));
            (seconds > 0.0).then(|| one_decimal(new as f64 / seconds))
        };

        let hubs: Vec<HubStatus> = views
            .iter()
            .enumerate()
            .map(|(i, v)| HubStatus {
                hub: v.entry.clone(),
                name: v.name.clone(),
                address: Measured::new(v.address.map(|ip| ip.to_string()), "not resolved yet"),
                same_address_as: v.same_as.clone(),
                address_stale: v.stale,
                last_dns_error: v.lookup_error.clone(),
                mic_tx: mic_tx(v, muted),
                gate: gate_name(v.gate),
                send_error: v
                    .tx
                    .error
                    .map(|e| std::io::Error::from_raw_os_error(e).to_string()),
                audio_packets_sent: v.tx.audio,
                zero_packets_sent: v.tx.zeros,
                send_errors: v.tx.errors,
                tx_packets_per_s: Measured::new(rate(|p, i| p.hubs[i].0, i), "first second"),
                valid_packets_last_second: v.valid_last_second,
                last_valid_packet_age_ms: Measured::new(
                    millis(v.last_valid_age),
                    "no valid packet since the gate was reset",
                ),
                rejected_packets: v.rx.rejected.iter().map(|(r, n)| (r.key(), *n)).collect(),
                rx_packets: v.rx.packets,
                rx_packets_per_s: Measured::new(rate(|p, i| p.hubs[i].1, i), "first second"),
                last_packet_age_ms: Measured::new(
                    millis(v.rx.last.map(|t| now.saturating_duration_since(t))),
                    "no packet yet",
                ),
                lost_packets: v.rx.lost,
                queue_depth_frames: Measured::new(
                    (v.queue.depth_frames > 0).then_some(v.queue.depth_frames),
                    "no whole second of return audio played",
                ),
                queue_underruns: v.underruns,
                queue_resyncs: v.queue.resyncs,
                clock_ppm: Measured::new(v.queue.rate_fit_ppm, "not enough return audio yet"),
            })
            .collect();

        let button = match button.status() {
            ButtonStatus::Off => ButtonView {
                enabled: false,
                readable: false,
                devices: Vec::new(),
                reason: Some("button = false in the config: the mic stays muted".to_string()),
            },
            ButtonStatus::Unusable(reason) => ButtonView {
                enabled: true,
                readable: false,
                devices: Vec::new(),
                reason: Some(reason),
            },
            ButtonStatus::Readable(devices) => ButtonView {
                enabled: true,
                readable: true,
                devices,
                reason: None,
            },
        };

        let (state, last_error) = shared.run_state();
        let running = state == RunState::Running;
        let wrote = previous
            .as_ref()
            .is_some_and(|p| current.written > p.written);
        // Always taken, so a later second never shows an older peak.
        let peak = audio.output_peak.swap(0, Ordering::Relaxed);
        let level = (f64::from(peak) / 32_768.0).log10() * 20.0;
        let played = previous.as_ref().and_then(|p| {
            let ns = current.played.1.saturating_sub(p.played.1);
            let frames = current.played.0.saturating_sub(p.played.0);
            (running && ns > 0).then(|| one_decimal(frames as f64 * 1e9 / ns as f64))
        });
        let queue = load(&audio.playback_queue_plus_one).checked_sub(1);
        let not_running = "the card is not open";
        let card = CardView {
            id: self.card.clone(),
            state: if running { "running" } else { "waiting" },
            last_error,
            capture_rate_hz: Measured::new(
                rate(|p, _| p.captured, 0).filter(|_| running),
                "the card is not open, or this is the first second",
            ),
            playback_rate_hz: Measured::new(played, "no whole check since the card was opened"),
            playback_queue_frames: Measured::new(queue.filter(|_| running), not_running),
            output_level_dbfs: Measured::new(
                wrote.then(|| one_decimal(level.max(FLOOR_DBFS))),
                "nothing was written to the card in the last second",
            ),
            output_level_note:
                "what was written to the card; it does not prove sound in the headset",
            capture_overruns: load(&audio.capture_overruns),
            playback_underruns: load(&audio.playback_underruns),
            playback_reopens: load(&audio.reopens),
            playback_reopens_refused: load(&audio.reopens_refused),
        };

        let unconfigured_sources: Vec<UnconfiguredView> = unconfigured
            .iter()
            .map(|u| UnconfiguredView {
                ip: u.ip.to_string(),
                packets: u.packets,
                last_packet_age_ms: now.saturating_duration_since(u.last).as_millis() as u64,
                active: active(u, now),
            })
            .collect();

        let cause = shared.mute.cause();
        let (mut reasons, degraded_reasons) = reasons(&card, &button, &hubs, &unconfigured_sources);
        if let (true, Cause::Fault(code)) = (muted, cause) {
            reasons.insert(0, format!("mute_fault:{code}"));
        }
        self.previous = Some(current);
        Status {
            schema_version: SCHEMA_VERSION,
            service: "intercom-cambox",
            version: VERSION,
            commit: COMMIT,
            run_id: self.run_id.clone(),
            started_unix_s: self.started_unix_s,
            uptime_s: now.saturating_duration_since(self.started).as_secs(),
            snapshot_age_ms: 0,
            stream_name: self.stream_name.clone(),
            healthy: reasons.is_empty(),
            reasons,
            degraded_reasons,
            mute_reason: cause.code(),
            mute: MuteStatus { muted, reason },
            button,
            card,
            return_target_frames: TARGET_FRAMES,
            return_target_ms: TARGET_FRAMES as f64 * 1000.0 / f64::from(SAMPLE_RATE),
            hubs,
            unconfigured_sources,
            unconfigured_packets,
            foreign_packets,
        }
    }
}

/// What makes the service unhealthy, and what is wrong with single hubs. A muted mic is neither.
fn reasons(
    card: &CardView,
    button: &ButtonView,
    hubs: &[HubStatus],
    unconfigured: &[UnconfiguredView],
) -> (Vec<String>, Vec<Degraded>) {
    let mut reasons = Vec::new();
    if card.state != "running" {
        let error = card.last_error.as_deref().unwrap_or("not started yet");
        reasons.push(format!("card and UDP port not held: {error}"));
    }
    if button.enabled && !button.readable {
        let error = button.reason.as_deref().unwrap_or("unknown");
        reasons.push(format!("power button: {error}"));
    }
    if !hubs
        .iter()
        .any(|h| h.gate == "open" && h.same_address_as.is_none())
    {
        reasons.push("no configured hub's gate is open".to_string());
    }
    for source in unconfigured.iter().filter(|s| s.active) {
        reasons.push(format!("unconfigured source {}", source.ip));
    }
    let mut degraded = Vec::new();
    for hub in hubs {
        let mut add = |reason, detail: String| {
            degraded.push(Degraded {
                hub: hub.hub.clone(),
                reason,
                detail,
            })
        };
        if hub.address.value.is_none() {
            let error = hub.last_dns_error.as_deref().unwrap_or("not looked up yet");
            add("unresolved", format!("no address: {error}"));
        } else if let Some(other) = &hub.same_address_as {
            add(
                "duplicate_address",
                format!("the same address as {other}, which is served"),
            );
        } else if hub.gate != "open" {
            let detail = format!("the gate is closed ({})", hub.gate);
            add(hub.gate, detail);
        }
        if let Some(error) = &hub.send_error {
            add("send_error", format!("sending fails: {error}"));
        }
    }
    (reasons, degraded)
}

/// The last snapshot and when it was made.
#[derive(Clone, Default)]
pub struct Board(Arc<Mutex<Option<(Status, Instant)>>>);

impl Board {
    pub fn publish(&self, status: Status, at: Instant) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((status, at));
    }

    /// The last snapshot with its age. A stuck status is not healthy.
    pub fn read(&self, now: Instant) -> Option<Status> {
        let board = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut status, at) = board.clone()?;
        let age = now.saturating_duration_since(at);
        status.snapshot_age_ms = age.as_millis() as u64;
        if age > SNAPSHOT_OLD {
            status.healthy = false;
            status.reasons.push("this status is old".to_string());
        }
        Some(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HubTarget;
    use crate::gate::{MicAudio, PayloadKind};
    use crate::hubs::Hubs;
    use crate::wire::return_packet;
    use std::net::Ipv4Addr;

    const A: Ipv4Addr = Ipv4Addr::new(127, 58, 0, 1);
    const SECOND: Ipv4Addr = Ipv4Addr::new(127, 58, 0, 2);

    struct Fixture {
        shared: Shared,
        button: ButtonShared,
        builder: StatusBuilder,
    }

    impl Fixture {
        fn new(targets: &[HubTarget]) -> Self {
            let text = "stream_name = \"cam7\"\nhubs = [\"a\"]\nstatus_bind = \"127.0.0.1:1\"";
            Fixture {
                shared: Shared::new(Hubs::new("cam7", targets)),
                button: ButtonShared::new(false),
                builder: StatusBuilder::new(&Config::parse(text).unwrap()),
            }
        }

        fn build(&mut self, now: Instant) -> Status {
            self.builder.build(&self.shared, &self.button, now)
        }

        fn receive(&self, from: Ipv4Addr, counters: std::ops::Range<u32>, now: Instant) {
            for n in counters {
                lock(&self.shared.hubs).receive(from, &return_packet("cam7", n, 1), now);
            }
        }
    }

    #[test]
    fn what_was_not_measured_is_null_with_a_reason() {
        let mut f = Fixture::new(&[HubTarget::Name("strih".into())]);
        let status = serde_json::to_value(f.build(Instant::now())).unwrap();
        let hub = &status["hubs"][0];
        for value in [
            &status["card"]["capture_rate_hz"],
            &status["card"]["playback_rate_hz"],
            &status["card"]["playback_queue_frames"],
            &status["card"]["output_level_dbfs"],
            &hub["address"],
            &hub["tx_packets_per_s"],
            &hub["rx_packets_per_s"],
            &hub["last_packet_age_ms"],
            &hub["last_valid_packet_age_ms"],
            &hub["queue_depth_frames"],
            &hub["clock_ppm"],
        ] {
            assert!(value["value"].is_null(), "{value}");
            assert!(
                value["reason"].as_str().is_some_and(|r| !r.is_empty()),
                "{value}"
            );
        }
        assert_eq!(status["healthy"], false);
        let reasons = status["reasons"].to_string();
        assert!(reasons.contains("not started yet"), "{reasons}");
        assert_eq!(status["degraded_reasons"][0]["reason"], "unresolved");
        assert_eq!(status["degraded_reasons"][0]["hub"], "strih");
        assert_eq!(status["mute_reason"], "start");
        assert_eq!(
            (&status["schema_version"], &status["mute"]["muted"]),
            (&1.into(), &true.into())
        );
        assert_eq!(status["return_target_ms"], 16.0);
        assert_eq!(status["version"], env!("CARGO_PKG_VERSION"));
        assert!(!status["commit"].as_str().unwrap().is_empty());
    }

    #[test]
    fn rates_and_the_level_are_measured_between_two_snapshots() {
        let t0 = Instant::now();
        let mut f = Fixture::new(&[HubTarget::Literal(A)]);
        f.build(t0);
        f.receive(A, 0..188, t0);
        f.shared
            .audio
            .captured_frames
            .fetch_add(96_000, Ordering::Relaxed);
        f.shared
            .audio
            .written_frames
            .fetch_add(1, Ordering::Relaxed);
        f.shared.audio.output_peak.store(16_384, Ordering::Relaxed);
        let t2 = t0 + Duration::from_secs(2);
        let status = f.build(t2);
        assert_eq!(status.hubs[0].rx_packets_per_s.value, Some(94.0));
        assert_eq!(status.hubs[0].last_packet_age_ms.value, Some(2000));
        assert_eq!(status.card.output_level_dbfs.value, Some(-6.0));
        assert_eq!(
            status.card.capture_rate_hz.value, None,
            "the card is not open"
        );
        // Silence was written: that is measured. Nothing written is not.
        f.shared
            .audio
            .written_frames
            .fetch_add(1, Ordering::Relaxed);
        let t3 = t0 + Duration::from_secs(3);
        assert_eq!(f.build(t3).card.output_level_dbfs.value, Some(FLOOR_DBFS));
        let t4 = t0 + Duration::from_secs(4);
        assert_eq!(f.build(t4).card.output_level_dbfs.value, None);
    }

    #[test]
    fn mic_tx_says_what_the_mic_does_for_each_hub() {
        let now = Instant::now();
        let names = ["a", "b", "c"].map(|n| HubTarget::Name(n.into()));
        let mut f = Fixture::new(&names);
        let states = |f: &mut Fixture| {
            f.build(now)
                .hubs
                .iter()
                .map(|h| h.mic_tx)
                .collect::<Vec<_>>()
        };
        assert_eq!(states(&mut f), ["muted"; 3]);
        f.shared.mute.press(0);
        lock(&f.shared.hubs).lookup_done(0, Ok(vec![A]));
        lock(&f.shared.hubs).lookup_done(1, Ok(vec![A]));
        assert_eq!(
            states(&mut f),
            ["closed_no_return", "duplicate_address", "unresolved"]
        );
        f.receive(A, 0..7, now);
        assert_eq!(states(&mut f)[0], "closed_too_few");
        f.receive(A, 7..8, now);
        assert_eq!(states(&mut f)[0], "open");
        lock(&f.shared.hubs).sent(0, PayloadKind::Audio, Err(libc::EAGAIN));
        assert_eq!(states(&mut f)[0], "send_error");
        lock(&f.shared.hubs).sent(0, PayloadKind::Audio, Ok(()));
        lock(&f.shared.hubs).lookup_done(0, Ok(vec![SECOND]));
        assert_eq!(states(&mut f)[0], "closed_address_changed");
        f.shared.mute.fault("test", "test");
        let status = f.build(now);
        assert_eq!(
            (status.hubs[0].mic_tx, status.hubs[0].gate),
            ("muted", "closed_address_changed")
        );
    }

    /// camera-box's case: a hub's packets come from its second, unconfigured address.
    #[test]
    fn a_hub_on_its_second_address_shows_as_an_unconfigured_source() {
        let t0 = Instant::now();
        let mut f = Fixture::new(&[HubTarget::Literal(A)]);
        f.shared.mute.press(0);
        f.receive(A, 0..8, t0);
        assert_eq!(f.build(t0).hubs[0].mic_tx, "open");
        // It switches to its second address in the middle of the run.
        f.receive(SECOND, 8..108, t0);
        let t1 = t0 + Duration::from_millis(1999);
        let status = f.build(t1);
        assert_eq!(status.hubs[0].mic_tx, "open");
        let source = &status.unconfigured_sources[0];
        assert_eq!((source.ip.as_str(), source.packets), ("127.58.0.2", 100));
        assert_eq!((source.last_packet_age_ms, source.active), (1999, true));
        let reason = "unconfigured source 127.58.0.2".to_string();
        assert!(!status.healthy && status.reasons.contains(&reason));

        let t2 = t0 + Duration::from_secs(2);
        let status = f.build(t2);
        assert_eq!(status.hubs[0].mic_tx, "closed_no_return");
        let closed = Degraded {
            hub: "127.58.0.1".into(),
            reason: "closed_no_return",
            detail: "the gate is closed (closed_no_return)".into(),
        };
        assert_eq!(status.degraded_reasons, [closed]);
        assert!(status
            .reasons
            .contains(&"no configured hub's gate is open".to_string()));
        assert_eq!(
            status.hubs[0].rx_packets, 8,
            "nothing from the second address counts"
        );
        let mic = MicAudio::new(&[i16::MAX; 128]);
        let packet = lock(&f.shared.hubs).mic_packet(0, &mic, t2).unwrap();
        assert_eq!((packet.to, packet.kind), (A, PayloadKind::Zeros));
        assert!(packet.bytes[28..].iter().all(|&b| b == 0));

        let status = f.build(t0 + Duration::from_secs(10));
        assert!(!status.reasons.contains(&reason), "it stopped 10 s ago");
        assert!(!status.unconfigured_sources[0].active);
    }

    /// A camera reaches only its own venue's hub in the normal layout: one open gate is healthy.
    #[test]
    fn one_open_gate_is_healthy_and_every_closed_one_is_degraded() {
        let now = Instant::now();
        let entries = [
            ("127.58.0.1".to_string(), HubTarget::Literal(A)),
            (
                "Strih-PP.lan.".to_string(),
                HubTarget::Name("strih-pp.lan".into()),
            ),
        ];
        let mut f = Fixture::new(&[]);
        f.shared = Shared::new(Hubs::with_entries("cam7", &entries));
        f.shared.set_running_for_tests();
        let build = |f: &mut Fixture| {
            let s = f.build(now);
            let degraded: Vec<(String, &str)> = s
                .degraded_reasons
                .iter()
                .map(|d| (d.hub.clone(), d.reason))
                .collect();
            (s.healthy, s.reasons, degraded)
        };
        let (healthy, reasons, degraded) = build(&mut f);
        assert!(!healthy);
        assert_eq!(reasons, ["no configured hub's gate is open"]);
        let both = [
            ("127.58.0.1".to_string(), "closed_no_return"),
            ("Strih-PP.lan.".to_string(), "unresolved"),
        ];
        assert_eq!(degraded, both);

        f.receive(A, 0..8, now);
        let (healthy, reasons, degraded) = build(&mut f);
        assert!(healthy && reasons.is_empty(), "{reasons:?}");
        assert_eq!(degraded, [both[1].clone()]);

        lock(&f.shared.hubs).lookup_done(1, Ok(vec![SECOND]));
        assert_eq!(
            build(&mut f).2,
            [("Strih-PP.lan.".to_string(), "closed_no_return")]
        );
        f.receive(SECOND, 0..8, now);
        let (healthy, reasons, degraded) = build(&mut f);
        assert!(healthy && reasons.is_empty() && degraded.is_empty());

        lock(&f.shared.hubs).sent(1, crate::gate::PayloadKind::Audio, Err(libc::EAGAIN));
        let send = build(&mut f).2;
        assert_eq!(send, [("Strih-PP.lan.".to_string(), "send_error")]);
    }

    /// A mute the cameraman chose is healthy; one a fault forced on an open mic is not.
    #[test]
    fn a_fault_mute_is_unhealthy_with_its_code_and_a_user_mute_is_not() {
        let now = Instant::now();
        let mut f = Fixture::new(&[HubTarget::Literal(A)]);
        f.shared.set_running_for_tests();
        f.receive(A, 0..8, now);
        let state = |f: &mut Fixture| {
            let s = f.build(now);
            (s.healthy, s.mute_reason, s.reasons)
        };
        assert_eq!(state(&mut f), (true, "start", vec![]));
        for code in [
            "card_error",
            "audio_restart",
            "playback_reopened",
            "button_unreadable",
            "no_clock_monotonic",
            "button_lost",
            "button_device_changed",
            "button_stuck",
        ] {
            f.shared.mute.press(f.shared.mute.epoch());
            assert_eq!(state(&mut f), (true, "user", vec![]), "unmuted");
            f.shared.mute.fault(code, "a fault");
            let (healthy, reason, reasons) = state(&mut f);
            assert_eq!((healthy, reason), (false, code));
            assert_eq!(reasons, [format!("mute_fault:{code}")]);
        }
        // The cameraman unmutes and mutes himself: healthy.
        f.shared.mute.press(f.shared.mute.epoch());
        f.shared.mute.press(f.shared.mute.epoch());
        assert_eq!(state(&mut f), (true, "user", vec![]));
        // A fault on a muted mic changes nothing he hears.
        f.shared.mute.fault("card_error", "a fault");
        assert_eq!(state(&mut f), (true, "user", vec![]));
    }

    /// Every field name, nested, of a JSON value (list items merged).
    fn keys(value: &serde_json::Value, path: &str, out: &mut std::collections::BTreeSet<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, value) in map {
                    let path = format!("{path}.{key}");
                    out.insert(path.clone());
                    keys(value, &path, out);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    keys(item, &format!("{path}[]"), out);
                }
            }
            _ => {}
        }
    }

    /// The shipped example has exactly the fields this code writes.
    #[test]
    fn the_shipped_sample_has_the_schema_of_this_code() {
        let now = Instant::now();
        let mut f = Fixture::new(&[HubTarget::Literal(A), HubTarget::Literal(SECOND)]);
        f.receive(A, 0..8, now);
        lock(&f.shared.hubs).receive(
            Ipv4Addr::new(127, 58, 0, 9),
            &return_packet("cam7", 1, 1),
            now,
        );
        lock(&f.shared.hubs).receive(A, &[0; 3], now);
        let built = serde_json::to_value(f.build(now)).unwrap();
        let sample: serde_json::Value =
            serde_json::from_str(include_str!("../status-sample.json")).unwrap();
        let (mut want, mut got) = Default::default();
        keys(&built, "", &mut want);
        keys(&sample, "", &mut got);
        // Values that are a map of counters may differ in their keys.
        let fixed = |k: &String| !k.contains(".rejected_packets.");
        let want: std::collections::BTreeSet<_> = want.into_iter().filter(fixed).collect();
        let got: std::collections::BTreeSet<_> = got.into_iter().filter(fixed).collect();
        assert_eq!(want, got);
        assert_eq!(sample["schema_version"], SCHEMA_VERSION);
    }

    #[test]
    fn an_old_snapshot_is_not_healthy() {
        let now = Instant::now();
        let board = Board::default();
        assert!(board.read(now).is_none());
        let mut f = Fixture::new(&[HubTarget::Literal(A)]);
        let mut status = f.build(now);
        status.healthy = true;
        status.reasons.clear();
        board.publish(status, now);
        let fresh = board.read(now + SNAPSHOT_OLD).unwrap();
        assert_eq!((fresh.healthy, fresh.snapshot_age_ms), (true, 5000));
        let old = board.read(now + Duration::from_millis(5001)).unwrap();
        assert_eq!((old.healthy, old.reasons.len()), (false, 1));
    }
}
