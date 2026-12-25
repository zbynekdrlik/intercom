//! `GET /api/status` (intercom#69): the hub on the av-rig contract (airuleset
//! `rules/av-rig-services.md`), so dcontroller draws the intercom on its Map without knowing the
//! hub's own `/api/state`.
//!
//! `{app, version, run_id, health, problems, links}`. The hub judges its health itself; dcontroller
//! never guesses a threshold. `links` = one map edge per connection the hub holds: one per
//! participant leg (a cambox, a program feed, the card, the Dante device, a PipeWire
//! sink) and one per phone on the WebRTC leg.
//!
//! What colours what:
//! - The HUB's `health` comes from the hub's own problems only: blocks lost on every output, the
//!   mix thread without its real-time grant, memory not locked, traffic refused on the Dante leg,
//!   the picture source failing, the hub's own Dante device down. A link's problem stays on its
//!   link: a cambox is silent whenever its cameraman is muted or the box is off between events,
//!   so a silent link is `warn` on that link at most and never colours the hub.
//! - A LINK is `bad` only when the hub's own end of it is broken (a card not on the box, the
//!   Dante device not running); a peer that is quiet or
//!   connecting is `warn`.
//!
//! `/api/state` counters are cumulative since the hub started, so "rising" needs history: a
//! [`StatusWatch`] keeps each counter's last value, when it last rose and its rate. A counter's
//! first sight is its baseline (no warning: an old count says nothing about now). The history
//! lives as long as the process; keys of a phone that left are dropped at the next call.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use intercom_rig::{ContractFields, ServiceState};
use serde::Serialize;

use crate::headset_proof::{ProofState, Proofs};
use crate::matrix::{
    ADAPTER_ALSA, ADAPTER_DLINK, ADAPTER_NONE, ADAPTER_PIPEWIRE, ADAPTER_VBAN, ADAPTER_WEBRTC,
    CAMBOX_ROLE,
};
use crate::state::{HubState, ParticipantState};
use crate::webrtc_leg::PhoneFacet;

/// The contract's `app`.
pub const APP_NAME: &str = "intercom-hub";

/// A counter that rose within this window is "rising" (a warning). One minute: dcontroller polls
/// every few seconds, so a single dropout stays visible long enough to be seen on the Map, and a
/// leg that recovered turns green again within a minute.
pub const RISE_WINDOW: Duration = Duration::from_secs(60);

/// A source leg with no packet for longer than this reads silent (a warning on its link). 5 s:
/// far above any jitter or a stalled sender's 500 ms (`STALE_STREAM_MS`), so only a muted or off
/// sender trips it, never a network hiccup.
pub const LINK_SILENT_MS: u64 = 5_000;

/// A rate (packets per second) is computed over at least this much time, so two polls in a row
/// never divide by a few ms.
pub const RATE_MIN_INTERVAL: Duration = Duration::from_secs(1);

/// The contract's health levels; ordered, so the worst of a set is its `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    Ok,
    Warn,
    Bad,
}

/// A link's direction, seen from the hub: `up` = only into the hub (a program feed), `down` =
/// only out of it, `both`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Up,
    Down,
    Both,
}

/// One map edge.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Link {
    /// Stable within the run: the participant name, or `phone-<8 hex>` for a phone.
    pub id: String,
    /// The map name at the other end: the participant's TOML `map_node`, else its name (`cam7`,
    /// `cutters`); a far-end Dante device's name for the Dante leg; the phone's display name.
    pub to: String,
    /// `vban` / `dante` / `alsa` / `pipewire` / `webrtc`.
    pub kind: String,
    pub direction: Direction,
    /// `off` = a camera that is not at this venue: no address here and no packet from it since the
    /// start (intercom#125). Every other leg is `on`, a broken one with its health.
    pub state: ServiceState,
    pub health: Health,
    pub problems: Vec<String>,
    /// One short line for the edge's tooltip (address, rates, device, level, a phone's loss).
    pub detail: String,
    /// The leg's one-way latency in ms (intercom#73, the av-rig contract's `latency_ms`): a
    /// resampler leg's fixed receive buffer, or the Dante latency the hub's device plays out at.
    /// Absent = the hub measures none for this leg.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<f64>,
}

/// The `/api/status` body.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HubStatus {
    pub app: &'static str,
    pub version: String,
    /// Random per process start: a change tells the reader the hub restarted.
    pub run_id: String,
    pub health: Health,
    pub problems: Vec<String>,
    pub links: Vec<Link>,
    /// The rig-service contract v2 fields (intercom#86): `contract`, `machine`, `state`,
    /// `switchable`. [`hub_status`] fills `on` with no machine; [`StatusBoard::status`] puts in the
    /// board's own.
    #[serde(flatten)]
    pub contract: ContractFields,
}

/// The board's contract facts: the configured machine name (the identity is re-read at every
/// status, so a new DHCP lease or a rewritten mediabox file shows at once) and the state this
/// process runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractConfig {
    pub machine_name: Option<String>,
    pub mediabox_file: std::path::PathBuf,
    pub state: ServiceState,
    /// Whether the hub can write its state file (decided at start, like the cambox's).
    pub switchable: bool,
}

impl ContractConfig {
    pub fn new(machine_name: Option<String>, state: ServiceState) -> Self {
        ContractConfig {
            machine_name,
            mediabox_file: intercom_rig::MEDIABOX_MACHINE_FILE.into(),
            state,
            switchable: true,
        }
    }

    /// The fields now.
    pub fn fields(&self) -> ContractFields {
        let id = intercom_rig::machine_identity(
            &self.mediabox_file,
            self.machine_name.as_deref(),
            intercom_rig::live_ipv4,
        );
        ContractFields::new(id.machine, self.state, self.switchable)
    }
}

/// The status of a hub that is switched off (intercom#86): it runs only its API, so there is
/// nothing to judge. Off and fine is `ok` (§3).
pub fn off_status(version: &str, run_id: &str, contract: &ContractConfig) -> HubStatus {
    HubStatus {
        app: APP_NAME,
        version: version.to_string(),
        run_id: run_id.to_string(),
        health: Health::Ok,
        problems: Vec::new(),
        links: Vec::new(),
        contract: contract.fields(),
    }
}

/// A health level and its problems, built up check by check.
#[derive(Debug, Default)]
struct Judge {
    health: Option<Health>,
    problems: Vec<String>,
}

impl Judge {
    fn flag(&mut self, level: Health, problem: String) {
        self.health = Some(self.health.map_or(level, |h| h.max(level)));
        self.problems.push(problem);
    }
    fn warn(&mut self, problem: String) {
        self.flag(Health::Warn, problem);
    }
    fn bad(&mut self, problem: String) {
        self.flag(Health::Bad, problem);
    }
    fn health(&self) -> Health {
        self.health.unwrap_or(Health::Ok)
    }
}

/// What [`StatusWatch::observe`] says about one counter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Observed {
    /// It rose within [`RISE_WINDOW`] (between two reads that lie at most that far apart).
    pub rising: bool,
    /// Its rate per second, once two observations lie [`RATE_MIN_INTERVAL`] apart.
    pub per_s: Option<f64>,
}

#[derive(Debug, Clone)]
struct Seen {
    value: u64,
    /// The last read.
    at: Instant,
    rose_at: Option<Instant>,
    rate_from: (u64, Instant),
    per_s: Option<f64>,
    pass: u64,
}

/// The counters' history between two `/api/status` calls.
#[derive(Debug, Default)]
pub struct StatusWatch {
    seen: HashMap<String, Seen>,
    pass: u64,
}

impl StatusWatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record `value` for `key` at `now`. The first sight is the baseline: not rising, no rate. So
    /// is a read more than [`RISE_WINDOW`] after the previous one: a rise across that gap may be
    /// long over, so it is never reported as "within the last minute".
    pub fn observe(&mut self, key: &str, value: u64, now: Instant) -> Observed {
        let pass = self.pass;
        let fresh = Seen {
            value,
            at: now,
            rose_at: None,
            rate_from: (value, now),
            per_s: None,
            pass,
        };
        let s = self
            .seen
            .entry(key.to_string())
            .or_insert_with(|| fresh.clone());
        if now.saturating_duration_since(s.at) > RISE_WINDOW {
            *s = fresh;
        }
        if value > s.value {
            s.rose_at = Some(now);
        }
        s.at = now;
        if value < s.rate_from.0 {
            // A counter that went back (a new phone session reusing nothing; never in-process for
            // the hub's own counters): start its rate again from here.
            s.rate_from = (value, now);
            s.per_s = None;
        }
        s.value = value;
        s.pass = pass;
        let dt = now.saturating_duration_since(s.rate_from.1);
        if dt >= RATE_MIN_INTERVAL {
            s.per_s = Some((value - s.rate_from.0) as f64 / dt.as_secs_f64());
            s.rate_from = (value, now);
        }
        Observed {
            rising: s
                .rose_at
                .is_some_and(|t| now.saturating_duration_since(t) <= RISE_WINDOW),
            per_s: s.per_s,
        }
    }

    /// Keys the watch holds (tests: a phone that left is forgotten).
    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }

    fn begin(&mut self) {
        self.pass += 1;
    }

    /// Forget every key this pass did not observe (a phone that left, a refusal port no longer
    /// listed), so the history stays bounded by what the hub holds now.
    fn end(&mut self) {
        let pass = self.pass;
        self.seen.retain(|_, s| s.pass == pass);
    }
}

fn rate(per_s: Option<f64>) -> String {
    per_s.map_or_else(|| "?".to_string(), |r| format!("{r:.0}"))
}

/// The contract's `kind` for an adapter.
fn link_kind(adapter: &str) -> &str {
    match adapter {
        ADAPTER_DLINK => "dante",
        // vban, alsa, pipewire and anything newer keep their adapter name.
        other => other,
    }
}

/// The edge's direction from the participant's channels: a source only sends into the hub (`up`),
/// an output only receives from it (`down`). `None` for a declared but unrouted participant (no
/// channel either way): it holds no connection.
fn link_direction(p: &ParticipantState) -> Option<Direction> {
    match (p.in_channels > 0, p.out_channels > 0) {
        (true, true) => Some(Direction::Both),
        (true, false) => Some(Direction::Up),
        (false, true) => Some(Direction::Down),
        (false, false) => None,
    }
}

/// Build `/api/status` from one `/api/state` snapshot (pure apart from the counters' history).
pub fn hub_status(
    state: &HubState,
    run_id: &str,
    watch: &mut StatusWatch,
    now: Instant,
) -> HubStatus {
    watch.begin();
    let mut hub = Judge::default();

    if watch
        .observe("hub/lost_ticks", state.lost_ticks, now)
        .rising
    {
        hub.warn(format!(
            "the hub lost blocks on every output within the last {} s (lost_ticks {})",
            RISE_WINDOW.as_secs(),
            state.lost_ticks
        ));
    }
    if let Some(sched) = state
        .mix_thread_sched
        .as_deref()
        .filter(|s| !s.starts_with("SCHED_FIFO"))
    {
        hub.warn(format!(
            "the mix thread runs {sched}: its real-time grant (LimitRTPRIO) was refused"
        ));
    }
    if state.memory_locked == Some(false) {
        hub.warn(
            "the hub's memory is not locked in RAM: its unit lacks LimitMEMLOCK=infinity"
                .to_string(),
        );
    }
    for (port, n) in &state.dante_refusals {
        if watch
            .observe(&format!("hub/dante_refusals/{port}"), *n, now)
            .rising
        {
            hub.warn(format!(
                "traffic on the Dante leg refused on port {port} ({n} since the start)"
            ));
        }
    }
    // Also while nobody watches: `intercom-picture` says once a second whether it has a picture.
    if let Some(e) = state.video.as_ref().and_then(|v| v.0.stats().last_error) {
        hub.warn(format!("no picture for the phones: {e}"));
    }

    let mut links = Vec::new();
    for p in &state.participants {
        if p.adapter == ADAPTER_NONE || p.adapter == ADAPTER_WEBRTC {
            continue; // nothing held / one link per phone below
        }
        let Some(direction) = link_direction(p) else {
            continue;
        };
        let link = participant_link(p, direction, state.sample_rate, watch, now);
        if p.adapter == ADAPTER_DLINK {
            if p.dlink.as_ref().is_some_and(|d| !d.facet.running) {
                hub.bad(format!(
                    "the hub's Dante device {} is not running",
                    p.dlink.as_ref().map_or("", |d| d.device.as_str())
                ));
            }
            links.extend(dante_links(p, link));
        } else {
            links.push(link);
        }
    }
    if let Some(w) = &state.webrtc {
        for phone in w.0.phones() {
            links.push(phone_link(&phone, watch, now));
        }
    }

    watch.end();
    HubStatus {
        app: APP_NAME,
        version: state.version.clone(),
        run_id: run_id.to_string(),
        health: hub.health(),
        problems: hub.problems,
        links,
        contract: ContractFields::new(None, ServiceState::On, true),
    }
}

/// A level as the Map's tooltip shows it (`-18 dBFS`).
fn fmt_dbfs(db: f32) -> String {
    format!("{db:.0} dBFS")
}

/// The level the hub measures for a leg (intercom#69, agreed with dcontroller): what arrives from
/// the peer (the input's peak), or for an output-only leg what the hub sends it; `with_level` is
/// false where one participant level would be passed off as one device's (a Dante leg fed by
/// several devices). Nothing the hub does not measure.
fn leg_level(p: &ParticipantState, with_level: bool) -> Vec<String> {
    if !with_level {
        return Vec::new();
    }
    let level = if p.in_channels > 0 {
        Some(p.level_dbfs)
    } else {
        p.out_level_dbfs
    };
    level
        .filter(|d| d.is_finite())
        .map(fmt_dbfs)
        .into_iter()
        .collect()
}

/// The leg's one-way latency in ms, rounded to 0.01 ms (intercom#73): the leg's fixed receive
/// buffer (a resampler leg's target), or the Dante latency the hub's device plays out at. `None`
/// when the hub measures none.
fn leg_latency_ms(p: &ParticipantState, sample_rate: u32) -> Option<f64> {
    let ms = match (&p.dlink, &p.jitter) {
        (Some(d), _) => d.latency.map(|l| l.latency_ns as f64 / 1e6),
        (None, Some(j)) if sample_rate > 0 => {
            Some(j.target_frames as f64 * 1000.0 / f64::from(sample_rate))
        }
        _ => None,
    }?;
    Some((ms * 100.0).round() / 100.0)
}

/// `detail` = the leg's own line, then its level / loss, joined by ` · `.
fn join_detail(head: String, extras: Vec<String>) -> String {
    std::iter::once(head)
        .filter(|h| !h.is_empty())
        .chain(extras)
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The Dante leg as map edges (intercom#69, agreed with dcontroller): one link per FAR-END Dante
/// device, `to` = that device's Dante name exactly as Dante shows it, so the edge ends on the
/// device's node on the Map. The devices come from the hub's live RX subscriptions (what Dante
/// Controller set, which wins over the TOML); while the device is down (no live channels) from
/// the declared `[[dlink.subscribe]]`; with neither, the one participant link stays (`to` = its
/// `map_node` or name). Each device's link carries the participant's own judgement (the hub's
/// device down = `bad`, a full ring) plus its channels' subscription state. dlink lists no TX
/// subscribers, and the leg is an input only (`Matrix::from_toml`), so every link is `up`.
fn dante_links(p: &ParticipantState, base: Link) -> Vec<Link> {
    let Some(d) = &p.dlink else {
        return vec![base];
    };
    let mut devices: Vec<&str> = Vec::new();
    for row in &d.facet.rx {
        if let Some(dev) = row.tx_device.as_deref().filter(|s| !s.is_empty()) {
            if !devices.contains(&dev) {
                devices.push(dev);
            }
        }
    }
    let live = !devices.is_empty();
    if !live {
        devices = d.declared_tx_devices.iter().map(String::as_str).collect();
    }
    if devices.is_empty() {
        return vec![base];
    }
    let single = devices.len() == 1;
    devices
        .into_iter()
        .map(|dev| {
            let mut link = base.clone();
            link.id = format!("{}/{dev}", p.name);
            link.to = dev.to_string();
            let rows: Vec<_> = d
                .facet
                .rx
                .iter()
                .filter(|r| r.tx_device.as_deref() == Some(dev))
                .collect();
            for r in &rows {
                if r.state != Some("connected") {
                    link.health = link.health.max(Health::Warn);
                    link.problems.push(format!(
                        "rx {} ({}) from {}: {}",
                        r.rx,
                        r.name,
                        r.tx_channel.as_deref().unwrap_or("?"),
                        r.status.or(r.state).unwrap_or("not subscribed")
                    ));
                }
            }
            let head = if live {
                let chans: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
                format!("{} -> device {} on {}", chans.join(", "), d.device, d.iface)
            } else {
                format!("declared -> device {} on {}", d.device, d.iface)
            };
            link.detail = join_detail(head, leg_level(p, single));
            link.latency_ms = leg_latency_ms(p, 0);
            link
        })
        .collect()
}

/// The end of an absent camera's detail; [`apply_headset`] replaces it when the camera reports.
const NEVER_HEARD: &str = "never heard";

/// The problem of a leg that is used and has no address.
fn no_address(name: &str) -> String {
    format!("no address to send {name}'s mix to")
}

fn participant_link(
    p: &ParticipantState,
    direction: Direction,
    sample_rate: u32,
    watch: &mut StatusWatch,
    now: Instant,
) -> Link {
    let mut j = Judge::default();
    let name = &p.name;
    let key = |c: &str| format!("p/{name}/{c}");
    let rx = watch.observe(&key("rx_packets"), p.rx_packets, now);
    let tx = watch.observe(&key("tx_packets"), p.tx_packets, now);

    if watch.observe(&key("underruns"), p.underruns, now).rising {
        j.warn(format!("dropouts: underruns rising ({})", p.underruns));
    }
    if let Some(jit) = p.jitter {
        if watch.observe(&key("resyncs"), jit.resyncs, now).rising {
            j.warn(format!(
                "the buffer overflowed and was resynced ({})",
                jit.resyncs
            ));
        }
    }
    if watch.observe(&key("tx_dropped"), p.tx_dropped, now).rising {
        j.warn(format!(
            "packets to {name} dropped on a backed-up socket ({})",
            p.tx_dropped
        ));
    }
    if let Some(n) = p.rate_rejects {
        if watch.observe(&key("rate_rejects"), n, now).rising {
            j.warn(format!(
                "packets at an unsupported sample rate refused ({n})"
            ));
        }
    }
    if let Some(n) = p.decode_rejects {
        if watch.observe(&key("decode_rejects"), n, now).rising {
            j.warn(format!("packets that do not decode refused ({n})"));
        }
    }

    let mut state = ServiceState::On;
    let detail = match p.adapter.as_str() {
        ADAPTER_VBAN => {
            // Idle is not a fault (2026-12-10, the owner rejects amber on a rig where nothing is
            // wrong): a leg that never sent since the start (a muted cambox, an unused feed) and a
            // muted cambox (the legacy box sends nothing while muted) read ok with `idle` in the
            // detail. Only a program feed that stopped after it was flowing warns.
            let mut idle = None;
            if p.in_channels > 0 {
                match p.last_rx_age_ms {
                    None => idle = Some("idle".to_string()),
                    Some(ms) if ms > LINK_SILENT_MS && p.role == CAMBOX_ROLE => {
                        idle = Some(format!("idle (mic off {} s)", ms / 1000));
                    }
                    Some(ms) if ms > LINK_SILENT_MS => {
                        j.warn(format!("no audio from {name} for {} s", ms / 1000))
                    }
                    Some(_) => {}
                }
            }
            // A camera whose name does not resolve here and that was never heard since the start is
            // at the other venue, not a fault (intercom#69). One that IS heard without an address
            // (no steady source to learn it from) gets no mix: a fault, as on any other output.
            let unaddressed =
                p.out_channels > 0 && p.return_addr.as_ref().is_some_and(|r| r.addr.is_none());
            let absent = unaddressed
                && p.role == CAMBOX_ROLE
                && p.last_rx_age_ms.is_none()
                && p.decode_rejects.unwrap_or(0) == 0
                && p.rate_rejects.unwrap_or(0) == 0;
            if absent {
                state = ServiceState::Off;
            } else if unaddressed {
                j.warn(no_address(name));
            }
            let addr = p
                .return_addr
                .as_ref()
                .and_then(|r| r.addr)
                .map(|a| a.to_string())
                .or_else(|| p.host.clone())
                .unwrap_or_else(|| "any sender".to_string());
            let line = format!("{addr} rx {}/s tx {}/s", rate(rx.per_s), rate(tx.per_s));
            match idle {
                _ if absent => format!("{addr} has no address here, {NEVER_HEARD}"),
                Some(i) => format!("{line}, {i}"),
                None => line,
            }
        }
        ADAPTER_ALSA => match &p.alsa {
            Some(a) => {
                if !a.present {
                    j.bad(format!("card {} is not on the box", a.card));
                }
                for (side, s) in [("playback", &a.playback), ("capture", &a.capture)] {
                    let Some(s) = s else { continue };
                    if a.present && !s.running {
                        let why = if s.state == "ready" {
                            "not running"
                        } else {
                            s.state
                        };
                        j.bad(format!("{side}: {why}"));
                    }
                    if watch
                        .observe(&key(&format!("{side}_xruns")), s.xruns, now)
                        .rising
                    {
                        j.warn(format!("{side} xruns rising ({})", s.xruns));
                    }
                }
                format!("card {} ({})", a.card, a.pcm)
            }
            None => String::new(),
        },
        ADAPTER_DLINK => match &p.dlink {
            Some(d) => {
                if !d.facet.running {
                    j.bad(format!("the Dante device {} is not running", d.device));
                }
                if watch
                    .observe(&key("ring_dropped"), d.facet.ring_dropped_frames, now)
                    .rising
                {
                    j.warn(format!(
                        "frames dropped on a full ring ({})",
                        d.facet.ring_dropped_frames
                    ));
                }
                format!(
                    "device {} on {}, {} rx channels",
                    d.device, d.iface, d.rx_channels
                )
            }
            None => String::new(),
        },
        ADAPTER_PIPEWIRE => match &p.local_audio {
            Some(l) => {
                if watch
                    .observe(&key("pipe_refills"), l.pipe_refills, now)
                    .rising
                {
                    j.warn(format!(
                        "the pw-cat pipe ran dry and was refilled ({})",
                        l.pipe_refills
                    ));
                }
                if watch.observe(&key("exits"), l.exits, now).rising {
                    j.warn(format!("pw-cat exited and was respawned ({})", l.exits));
                }
                format!("pw-cat, {} spawns", l.spawns)
            }
            None => String::new(),
        },
        _ => String::new(),
    };

    Link {
        id: name.clone(),
        to: p.map_node.clone().unwrap_or_else(|| name.clone()),
        kind: link_kind(&p.adapter).to_string(),
        direction,
        state,
        health: j.health(),
        problems: j.problems,
        detail: join_detail(detail, leg_level(p, true)),
        latency_ms: leg_latency_ms(p, sample_rate),
    }
}

fn phone_link(phone: &PhoneFacet, watch: &mut StatusWatch, now: Instant) -> Link {
    let mut j = Judge::default();
    let key = |c: &str| format!("phone/{}/{c}", phone.id);
    let rx = watch.observe(&key("rx_packets"), phone.rx_packets, now);
    let tx = watch.observe(&key("tx_packets"), phone.tx_packets, now);
    if !phone.connected {
        j.warn(format!("connecting (ICE {})", phone.ice_state));
    } else if phone.ice_state == "disconnected" {
        j.warn("ICE disconnected: the session is held for the grace".to_string());
    }
    if watch
        .observe(&key("rx_lost_frames"), phone.rx_lost_frames, now)
        .rising
    {
        j.warn(format!(
            "audio frames lost on the way from the phone ({})",
            phone.rx_lost_frames
        ));
    }
    let to = if phone.display.is_empty() {
        phone.id.clone()
    } else {
        phone.display.clone()
    };
    Link {
        id: format!("phone-{}", phone.id),
        to,
        kind: ADAPTER_WEBRTC.to_string(),
        direction: Direction::Both,
        state: ServiceState::On,
        health: j.health(),
        problems: j.problems,
        detail: join_detail(
            format!(
                "{} rx {}/s tx {}/s, mic {}",
                phone.pair.unwrap_or("no path yet"),
                rate(rx.per_s),
                rate(tx.per_s),
                if phone.mic_active { "on" } else { "off" }
            ),
            phone_loss(phone).into_iter().collect(),
        ),
        // The hub measures no one-way latency for a phone (its ring's target is not the path).
        latency_ms: None,
    }
}

/// The share of the phone's audio frames lost on the way to the hub over its session (FEC / PLC
/// concealed them), `None` before the first frame. One packet carries one 20 ms frame.
fn phone_loss(phone: &PhoneFacet) -> Option<String> {
    let total = phone.rx_packets + phone.rx_lost_frames;
    (total > 0).then(|| {
        format!(
            "loss {:.1}%",
            phone.rx_lost_frames as f64 * 100.0 / total as f64
        )
    })
}

/// A fresh run id: 16 random bytes from the kernel as 32 hex characters (the same source and
/// form as a phone's id).
pub fn new_run_id() -> std::io::Result<String> {
    crate::webrtc_signal::PhoneId::random().map(|id| id.to_string())
}

/// What the board remembers between reads.
#[derive(Debug, Default)]
struct BoardState {
    watch: StatusWatch,
    /// The hub's health at the last read (`None` before the first).
    hub: Option<Health>,
    /// Each link's health at the last read, by link id (pruned to the links of that read).
    links: HashMap<String, Health>,
}

/// The process's `/api/status` source: its run id, the counters' history and the last health of
/// the hub and of every link (a change is logged once, never per request).
#[derive(Debug)]
pub struct StatusBoard {
    run_id: String,
    inner: Mutex<BoardState>,
    /// The cameras' headset proofs (intercom#53): a red camera warns its link.
    headset: Option<Proofs>,
    /// The rig-service contract v2 facts (intercom#86); absent = `on`, no machine.
    contract: Option<ContractConfig>,
}

impl StatusBoard {
    /// A board with a fresh run id. Without `/dev/urandom` (never on a Linux box) the id falls back
    /// to the start time and pid, with a warning: still unique per start, just not random.
    pub fn new() -> Self {
        let run_id = new_run_id().unwrap_or_else(|e| {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            tracing::warn!(error = %e, "status: /dev/urandom unreadable, run_id from the start time");
            format!("{nanos:x}-{:x}", std::process::id())
        });
        Self::with_run_id(run_id)
    }

    pub fn with_run_id(run_id: String) -> Self {
        StatusBoard {
            run_id,
            inner: Mutex::new(BoardState::default()),
            headset: None,
            contract: None,
        }
    }

    /// Judge the cambox links with the hub's headset proofs too (intercom#53).
    pub fn with_headset(mut self, proofs: Proofs) -> Self {
        self.headset = Some(proofs);
        self
    }

    /// Report the machine and the state of the rig-service contract v2 (intercom#86).
    pub fn with_contract(mut self, contract: ContractConfig) -> Self {
        self.contract = Some(contract);
        self
    }

    pub fn contract(&self) -> Option<&ContractConfig> {
        self.contract.as_ref()
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The status of `state` now. The first read logs the hub's health; after that a changed
    /// health of the hub or of a link is logged once with its problems.
    pub fn status(&self, state: &HubState, now: Instant) -> HubStatus {
        // The mediabox file and getifaddrs are read before the lock.
        let contract = self.contract.as_ref().map(ContractConfig::fields);
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let b = &mut *guard;
        let mut status = hub_status(state, &self.run_id, &mut b.watch, now);
        if let Some(c) = contract {
            status.contract = c;
        }
        if let Some(proofs) = &self.headset {
            apply_headset(&mut status.links, proofs);
        }
        match b.hub {
            None => tracing::info!(
                health = ?status.health,
                problems = ?status.problems,
                links = status.links.len(),
                "status: hub health"
            ),
            Some(last) if last != status.health => tracing::info!(
                from = ?last,
                to = ?status.health,
                problems = ?status.problems,
                "status: hub health changed"
            ),
            Some(_) => {}
        }
        b.hub = Some(status.health);
        for l in &status.links {
            // A link first seen healthy is not news; one first seen unhealthy is.
            let last = b.links.get(&l.id).copied().unwrap_or(Health::Ok);
            if last != l.health {
                tracing::info!(
                    link = %l.id,
                    from = ?last,
                    to = ?l.health,
                    problems = ?l.problems,
                    "status: link health changed"
                );
            }
        }
        b.links = status
            .links
            .iter()
            .map(|l| (l.id.clone(), l.health))
            .collect();
        status
    }
}

/// A camera's headset proof on its link (intercom#53): `silent_while_fed` = `warn` with the
/// `headset ...` problem; every camera that reported names its state in the detail (also
/// `reports_stopped`, which never warns the link: a camera switched off after an event is no
/// fault). A grey `no_proof` camera (an in-program one) changes nothing (camera-box: never red,
/// never an alarm).
///
/// An `off` link whose camera sent a report turns `on` with the missing address as its problem
/// (intercom#125): a muted camera is never heard, and without an address its reports are refused,
/// but they prove that it is here and gets no mix.
pub fn apply_headset(links: &mut [Link], proofs: &Proofs) {
    for link in links.iter_mut() {
        if link.state == ServiceState::Off && proofs.sent_a_report(&link.id) {
            link.state = ServiceState::On;
            link.health = link.health.max(Health::Warn);
            link.problems.push(no_address(&link.id));
            link.detail = link.detail.replacen(NEVER_HEARD, "it has sent reports", 1);
        }
        let Some((state, silent_s)) = proofs.state_of(&link.id) else {
            continue;
        };
        if state.warns_link() {
            link.problems.extend(state.problem(silent_s));
            if link.health == Health::Ok {
                link.health = Health::Warn;
            }
        }
        if state != ProofState::NoProof {
            link.detail
                .push_str(&format!(" · headset {}", state.code()));
        }
    }
}

impl Default for StatusBoard {
    fn default() -> Self {
        Self::new()
    }
}
