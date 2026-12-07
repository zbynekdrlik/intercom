//! The observable hub state served at `/api/state` + pushed on `/ws` (issue 1345 M1).
//!
//! Per participant: name/role/adapter/host plus the live counters a dev1 watchdog reads — rx/tx
//! packets, jitter underruns/overruns, the age of the last received packet, and the input level in
//! dBFS. A resampler leg (a VBAN leg, the cutters' card capture) also carries its jitter-buffer
//! facet (fixed target, depth, the resampler's rate and phase, resyncs; issues 1401 + 1461). The
//! whole snapshot is rebuilt each block-status tick from the jitter buffers.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::alsa_card::{AlsaDirFacet, AlsaLegFacet, ALSA_CARD_PERIODS};
use crate::hdmi_audio::{HdmiLegFacet, ALSA_HDMI_BUFFER_FRAMES, ALSA_HDMI_PERIOD_FRAMES};
use crate::local_audio::LocalAudioFacet;
use crate::matrix::Matrix;
use crate::ndi_video::VideoStats;
use crate::return_addr::ReturnAddrState;
use crate::vban_jitter::NetworkFillStats;

/// A resampler leg's jitter buffer as `/api/state` shows it (issues 1401 + 1461): the fixed target
/// and the measured depth in frames (the hub `sample_rate` turns them into ms), the resampler's
/// ratio and phase, and the counted faults.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct JitterFacet {
    /// The target pre-pop depth: fixed from the start (the TOML `target_ms` or the kind's default).
    pub target_frames: usize,
    /// The mean pre-pop depth over the last 1 s window (0 before the first window).
    pub depth_frames: usize,
    /// The lowest pre-pop depth in that window (the underrun margin is this minus one block and
    /// the resampler's 16-frame look-ahead).
    pub depth_min_frames: usize,
    /// The resampler's ratio in ppm off 1 (0.1 ppm resolution): the sender's clock against the
    /// hub's, plus the phase term while the depth sits outside +-1/4 of the target.
    pub rate_ppm: f64,
    /// The last least-squares fit of the sender's rate in ppm (0.1 ppm), null before the first fit
    /// after a (re)start. It differs from `rate_ppm` while the ratio follows it, or past the clamp.
    pub rate_fit_ppm: Option<f64>,
    /// The last second's mean depth minus the target, in frames (0.1 resolution).
    pub asrc_phase_frames: f64,
    /// Times the queue went above its cap and was resynced to the target (each also counts in
    /// `overruns`).
    pub resyncs: u64,
    /// Times the stream stopped for more than 500 ms and came back: a sender outage on a program
    /// feed, simply a mute on a cambox (it sends only while unmuted).
    pub stalls: u64,
    /// Audio is flowing (false while priming: before the first packet or after an underrun).
    pub primed: bool,
}

/// The hub's HDMI audio leg as `/api/state` shows it (issue 1424 part 3): the connector the matrix
/// names, the hw PCM it resolved to (or why it is silent), whether aplay runs, and its xruns. The
/// pipe's fill and depth are in the participant's `local_audio` facet.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HdmiLegState {
    pub connector: String,
    /// The connector matched exactly one HDMI PCM.
    pub resolved: bool,
    /// `hw:<card>,<device>` once resolved, else null.
    pub hw: Option<String>,
    /// The named reason of the last resolve (`matched`, or why the leg is silent).
    pub reason: &'static str,
    /// aplay is playing on `hw` (it has read from the pipe since its spawn).
    pub running: bool,
    /// Resolves since the hub started (one before every aplay spawn).
    pub resolves: u64,
    /// aplay's xruns (`underrun!!!`) since the hub started.
    pub xruns: u64,
    /// The leg's fixed delay after the pipe: aplay's ALSA buffer (kept full) and the period it holds.
    /// The leg's total added delay = `local_audio.pipe_depth_frames` + these two (frames at the hub
    /// rate), on top of the program feed's jitter target.
    pub alsa_buffer_frames: usize,
    pub alsa_period_frames: usize,
}

impl HdmiLegState {
    fn new(connector: String, f: HdmiLegFacet) -> Self {
        let hw = f.hw();
        HdmiLegState {
            connector,
            resolved: hw.is_some(),
            hw,
            reason: f.reason(),
            running: f.running,
            resolves: f.resolves,
            xruns: f.xruns,
            alsa_buffer_frames: ALSA_HDMI_BUFFER_FRAMES,
            alsa_period_frames: ALSA_HDMI_PERIOD_FRAMES,
        }
    }
}

/// One side of a card leg as `/api/state` shows it (issue 1438).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AlsaSideState {
    /// `ready`, `card not present`, the named reason the card cannot be opened, or `not started
    /// yet`.
    pub state: &'static str,
    /// The hw sample format the child speaks with the card (`S16_LE` / `S32_LE` / `S24_3LE`) once
    /// ready, else null.
    pub format: Option<&'static str>,
    /// The card's channel count on this side (the hw PCM opens with exactly this many).
    pub hw_channels: usize,
    /// The child is moving audio (aplay has read from its pipe / arecord delivered a block).
    pub running: bool,
    /// The child's xruns since the hub started (aplay `underrun!!!` / arecord `overrun!!!`).
    pub xruns: u64,
    /// Child spawns since the hub started.
    pub spawns: u64,
}

impl AlsaSideState {
    fn new(f: AlsaDirFacet, hw_channels: usize) -> Self {
        AlsaSideState {
            state: f.state.name(),
            format: f.state.format().map(|f| f.alsa_name()),
            hw_channels,
            running: f.running,
            xruns: f.xruns,
            spawns: f.spawns,
        }
    }
}

/// The card leg as `/api/state` shows it (issue 1438): the card the matrix names, whether it was on
/// the box at the last look, and each side the participant uses (`null` for an unused side). The
/// playback pipe's fill and depth are in the participant's `local_audio` facet.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AlsaLegState {
    /// The ALSA card ID (`M4`, `MGXU`).
    pub card: String,
    /// `hw:CARD=<id>,DEV=<n>`.
    pub pcm: String,
    /// The card was on the box at the last look of either side.
    pub present: bool,
    pub playback: Option<AlsaSideState>,
    pub capture: Option<AlsaSideState>,
    /// The ALSA period and buffer both sides open with (frames at the hub rate).
    pub alsa_period_frames: usize,
    pub alsa_buffer_frames: usize,
}

impl AlsaLegState {
    fn new(spec: &crate::alsa_card::AlsaCardSpec, f: AlsaLegFacet) -> Self {
        AlsaLegState {
            card: spec.card.clone(),
            pcm: crate::alsa_card::pcm_name(&spec.card, spec.device),
            present: f.card_present(),
            playback: (spec.out_channels > 0)
                .then(|| AlsaSideState::new(f.playback, spec.hw_out_channels)),
            capture: (spec.in_channels > 0)
                .then(|| AlsaSideState::new(f.capture, spec.hw_in_channels)),
            alsa_period_frames: spec.period_frames,
            alsa_buffer_frames: spec.period_frames * ALSA_CARD_PERIODS,
        }
    }

    /// Every side the participant uses is moving audio.
    pub fn up(&self) -> bool {
        self.playback.iter().chain(&self.capture).all(|s| s.running)
    }
}

impl From<NetworkFillStats> for JitterFacet {
    fn from(s: NetworkFillStats) -> Self {
        JitterFacet {
            target_frames: s.target_frames,
            depth_frames: s.depth_frames,
            depth_min_frames: s.depth_min_frames,
            rate_ppm: s.rate_ppm,
            rate_fit_ppm: s.rate_fit_ppm,
            asrc_phase_frames: s.asrc_phase_frames,
            resyncs: s.resyncs,
            stalls: s.stalls,
            primed: s.primed,
        }
    }
}

/// Per-participant runtime counters, gathered from its jitter buffer + tx side each tick.
#[derive(Debug, Clone, Default)]
pub struct RuntimeStats {
    pub rx_packets: u64,
    pub tx_packets: u64,
    /// VBAN packets to this participant dropped because its own send socket was backed up (issue
    /// 1401: a NIC or queue stall), instead of blocking the block loop.
    pub tx_dropped: u64,
    pub underruns: u64,
    pub overruns: u64,
    pub last_rx_age_ms: Option<u64>,
    pub level_dbfs: f32,
    /// The peak dBFS of the participant's mixed OUTPUT over the last second (intercom#34: the
    /// cutters see their sliders' result). `None` until the block loop measured it.
    pub out_level_dbfs: Option<f32>,
    /// The sample rate of the participant's last VBAN packet (issue 1345), `None` for a non-VBAN
    /// participant or before its first packet.
    pub sample_rate: Option<u32>,
    /// VBAN packets dropped because their rate is not 1x / 2x / 4x the hub rate (issue 1345).
    pub rate_rejects: u64,
    /// VBAN packets of this participant's stream that could not be decoded (issue 1467: an
    /// unsupported codec, a non-audio sub-protocol, a payload without one whole frame).
    pub decode_rejects: u64,
    /// The local PipeWire facet, present only for a `pipewire`-adapter participant — the
    /// `program_out` sink + the talkback capture (issue 1344).
    pub local_audio: Option<LocalAudioFacet>,
    /// The resampler leg's jitter-buffer facet (issues 1401 + 1461), `None` for the other
    /// participants.
    pub jitter: Option<JitterFacet>,
    /// The HDMI audio leg facet (issue 1424 part 3), `None` for every non-`alsa_hdmi` participant.
    pub hdmi: Option<HdmiLegFacet>,
    /// The card leg facet (issue 1438), `None` for every non-`alsa` participant.
    pub alsa: Option<AlsaLegFacet>,
    /// The hub's own Dante device (intercom#5), `None` for every non-`dlink` participant.
    pub dlink: Option<crate::dlink_leg::DlinkFacet>,
}

/// The `dlink` facet on `/api/state` (intercom#5): the device's config and its counters.
#[derive(Debug, Clone, Serialize)]
pub struct DlinkState {
    /// The device name Dante Controller lists.
    pub device: String,
    pub iface: String,
    /// The latency split's terms (dlink v0.6.106, dstack#244), in ns; null only for a table that
    /// never went through `Matrix::from_toml`.
    pub latency: Option<crate::dlink_leg::DlinkLatency>,
    pub rx_channels: usize,
    #[serde(flatten)]
    pub facet: crate::dlink_leg::DlinkFacet,
    /// The far-end Dante devices of the declared `[[dlink.subscribe]]`, in order, once each
    /// (intercom#69: `/api/status` draws them while the device is down and its live RX channels
    /// are unknown). Not part of `/api/state`.
    #[serde(skip)]
    pub declared_tx_devices: Vec<String>,
}

impl DlinkState {
    fn new(d: &crate::dlink_leg::DlinkConfig, facet: crate::dlink_leg::DlinkFacet) -> Self {
        DlinkState {
            device: d.name.clone(),
            iface: d.iface.clone(),
            latency: d.latency,
            rx_channels: d.rx.len(),
            facet,
            declared_tx_devices: d.subscribe.iter().fold(Vec::new(), |mut acc, sub| {
                if !acc.contains(&sub.tx_device) {
                    acc.push(sub.tx_device.clone());
                }
                acc
            }),
        }
    }
}

/// One participant's serialized state.
#[derive(Debug, Clone, Serialize)]
pub struct ParticipantState {
    pub name: String,
    pub role: String,
    pub adapter: String,
    pub host: Option<String>,
    pub rx_packets: u64,
    pub tx_packets: u64,
    /// VBAN packets to this participant dropped on a backed-up send socket (issue 1401). 0 in a
    /// healthy run; a cambox that is off stays 0 too (the kernel discards its packets, and its
    /// `tx_packets` keeps counting).
    pub tx_dropped: u64,
    pub underruns: u64,
    pub overruns: u64,
    pub last_rx_age_ms: Option<u64>,
    pub level_dbfs: f32,
    /// The peak dBFS of the participant's mixed output over the last second, after the level
    /// sliders (intercom#34). Present only for a participant with output channels, once measured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out_level_dbfs: Option<f32>,
    /// The input stream's VBAN sample rate in Hz (issue 1345: a 96 kHz source is decimated to the hub
    /// rate) — omitted for a non-VBAN participant or before its first packet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    /// VBAN packets dropped because their rate is not 1x / 2x / 4x the hub rate — present for
    /// every VBAN participant, omitted for the others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_rejects: Option<u64>,
    /// VBAN packets of this participant's stream that could not be decoded (issue 1467): the name
    /// is known but the codec / sub-protocol / payload is not, so the leg reads silent. Present for
    /// every VBAN participant, omitted for the others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decode_rejects: Option<u64>,
    /// The local PipeWire facet (tx/rx blocks, pw-cat spawns/exits), present only for a
    /// `pipewire`-adapter participant — omitted from the JSON for every other participant (issue 1344).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_audio: Option<LocalAudioFacet>,
    /// The resampler leg's jitter buffer (target / depth / rate / phase / resyncs, issues 1401 +
    /// 1461), present only for a VBAN participant and the cutters' card capture — omitted from the
    /// JSON for every other participant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jitter: Option<JitterFacet>,
    /// The HDMI audio leg (issue 1424 part 3), present only for an `alsa_hdmi` participant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hdmi: Option<HdmiLegState>,
    /// The card leg (issue 1438), present only for an `alsa` participant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alsa: Option<AlsaLegState>,
    /// The hub's own Dante device (intercom#5): running, starts, ends, blocks, ring depth and
    /// drops. Present only for the `dlink` participant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dlink: Option<DlinkState>,
    /// The VBAN return leg's current address (issue 1431), present only for a participant the hub
    /// sends a VBAN stream to. Set by the daemon after the snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_addr: Option<ReturnAddrState>,
    /// The matrix's input channel count (intercom#69: `/api/status` draws a link's direction from
    /// it). Not part of `/api/state`, whose fields camera-box reads unchanged.
    #[serde(skip)]
    pub in_channels: usize,
    /// The matrix's output channel count (see `in_channels`).
    #[serde(skip)]
    pub out_channels: usize,
    /// The TOML `map_node` (intercom#69): the `/api/status` link's `to`, else the name. Not part
    /// of `/api/state`.
    #[serde(skip)]
    pub map_node: Option<String>,
}

/// The whole hub state (the `/api/state` body + each `/ws` push).
#[derive(Debug, Clone, Serialize)]
pub struct HubState {
    pub version: String,
    pub sample_rate: u32,
    pub block_frames: usize,
    pub participants: Vec<ParticipantState>,
    /// The Interkom picture (MJPEG) facet (source/connected/fps_actual/last_frame_age_ms/frames/
    /// last_error), present only when the hub has a `[video]` config (M3c) — omitted otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoStats>,
    /// Hub block-loop ticks run late since the daemon started (issue 1401, design 5980775411): the
    /// loop woke more than a period late and ran the missed cycles at once, so no output lost a
    /// block. Set by the daemon after the snapshot; the pure snapshot has no tick history.
    pub caught_up_ticks: u64,
    /// Hub block-loop ticks given up since the daemon started: the part of a late wake beyond the
    /// four it runs late. Each one is a block lost on EVERY output, the program sink included (the
    /// VBAN legs give the same block up). Set by the daemon after the snapshot.
    pub lost_ticks: u64,
    /// The hub-mix block loop thread's scheduling class as it read it at start (`SCHED_FIFO 10`,
    /// or `SCHED_OTHER` when the unit's realtime grant is missing): a refused grant is visible
    /// here without ssh. Set by the daemon; omitted from the pure snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mix_thread_sched: Option<String>,
    /// Whether the hub locked its memory in RAM before it started the hub-mix thread (issue 1401,
    /// design 6265012279: `mlockall`, granted by the unit's `LimitMEMLOCK=infinity`). `false` = the
    /// hub runs unlocked and its real-time thread can stall in a page fault under memory pressure
    /// (verify-strih item 16 FAILs it). Set by the daemon; omitted from the pure snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_locked: Option<bool>,
    /// Connections and datagrams refused because they arrived on the Dante leg, per local port
    /// (intercom#25, two-networks §4). Omitted while empty: the box's own layout already keeps
    /// that traffic out, so a count here means that line was not there. Set by the daemon.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub dante_refusals: BTreeMap<u16, u64>,
    /// The cutters' level sliders (intercom#34), read-only here: name, label, dst, sources, dB,
    /// muted, range. Omitted on a hub without `[[level]]`; changed only through the loopback
    /// control listener.
    /// The hub-mix thread only clones the `Arc` into the snapshot; the values are read when the
    /// snapshot is serialized (off the real-time thread).
    #[serde(skip_serializing_if = "crate::levels::Levels::is_empty")]
    pub levels: crate::levels::Levels,
    /// The in-hub WebRTC phone leg (intercom#42): the UDP bind, the host candidates, the room's
    /// counters and every phone (ice_state, rx/tx packets, rx_lost_frames, mic_active). Omitted on
    /// a hub without a `webrtc` participant. Like `levels`, the hub-mix thread only clones the
    /// `Arc`; the numbers are read when the snapshot is serialized.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webrtc: Option<crate::webrtc_leg::WebrtcStateRef>,
    /// The alive pip (intercom#36), additive: `{enabled, interval_s, legs}`. Omitted on a hub with
    /// no listener leg (the stream boxes). Like `levels`, the hub-mix thread only clones the
    /// switch's `Arc`; the flag is read when the snapshot is serialized.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pip: Option<crate::pip::PipSwitch>,
}

impl HubState {
    /// Build a snapshot from the matrix + one [`RuntimeStats`] per participant (id-indexed). A
    /// missing stats entry renders as zeros (a participant that has produced no traffic yet).
    pub fn snapshot(matrix: &Matrix, version: &str, stats: &[RuntimeStats]) -> Self {
        let participants = matrix
            .participants
            .iter()
            .enumerate()
            .map(|(id, p)| {
                let s = stats.get(id).cloned().unwrap_or_default();
                let vban = p.adapter == crate::matrix::ADAPTER_VBAN;
                ParticipantState {
                    name: p.name.clone(),
                    role: p.role.clone(),
                    adapter: p.adapter.clone(),
                    host: p.host.clone(),
                    rx_packets: s.rx_packets,
                    tx_packets: s.tx_packets,
                    tx_dropped: s.tx_dropped,
                    underruns: s.underruns,
                    overruns: s.overruns,
                    last_rx_age_ms: s.last_rx_age_ms,
                    level_dbfs: s.level_dbfs,
                    out_level_dbfs: s.out_level_dbfs.filter(|_| p.out_channels > 0),
                    sample_rate: s.sample_rate.filter(|_| vban),
                    rate_rejects: vban.then_some(s.rate_rejects),
                    decode_rejects: vban.then_some(s.decode_rejects),
                    local_audio: s.local_audio,
                    jitter: s.jitter,
                    hdmi: s
                        .hdmi
                        .filter(|_| p.adapter == crate::matrix::ADAPTER_ALSA_HDMI)
                        .map(|f| {
                            HdmiLegState::new(p.hdmi_connector.clone().unwrap_or_default(), f)
                        }),
                    // the spec was resolved once at load: no parsing on the hub-mix thread
                    alsa: matrix
                        .alsa_spec(id)
                        .map(|spec| AlsaLegState::new(spec, s.alsa.unwrap_or_default())),
                    dlink: (p.adapter == crate::matrix::ADAPTER_DLINK)
                        .then_some(matrix.dlink.as_ref())
                        .flatten()
                        .map(|d| DlinkState::new(d, s.dlink.clone().unwrap_or_default())),
                    return_addr: None,
                    in_channels: p.in_channels,
                    out_channels: p.out_channels,
                    map_node: p.map_node.clone(),
                }
            })
            .collect();
        HubState {
            version: version.to_string(),
            sample_rate: matrix.hub.sample_rate,
            block_frames: matrix.hub.block_frames,
            participants,
            // The video facet is attached by the daemon (main.rs) after the snapshot when a `[video]`
            // config is present; the pure snapshot has no picture state of its own.
            video: None,
            caught_up_ticks: 0,
            lost_ticks: 0,
            mix_thread_sched: None,
            memory_locked: None,
            dante_refusals: BTreeMap::new(),
            levels: matrix.levels.clone(),
            webrtc: None,
            pip: Some(matrix.levels.pip().clone()).filter(|p| p.legs() > 0),
        }
    }

    /// Attach each VBAN return leg's current address (issue 1431), as `(participant id, state)`.
    pub fn attach_return_addrs(&mut self, legs: Vec<(usize, ReturnAddrState)>) {
        for (id, state) in legs {
            if let Some(p) = self.participants.get_mut(id) {
                p.return_addr = Some(state);
            }
        }
    }

    /// A one-line status summary for the periodic log (a dev1 watchdog greps it): the underruns and
    /// overruns summed over every participant, each naming the leg with the most (issue 1401:
    /// `underruns=220(fohabl)`), + the participant levels, so a dead/underrunning leg is visible
    /// between E2E runs. When there are any, it also shows the non-cambox VBAN legs' stalls (a
    /// program feed that stopped for more than 500 ms and came back, `stalls=1(fohabl)`; a cambox
    /// stops on every mute, so it is left out), the block loop's lost ticks as `lost=N` (a block
    /// lost on every output; a tick it caught up is no loss and stays off the line), the VBAN
    /// packets dropped on a backed-up send socket as
    /// `tx_dropped=N(<worst leg>)` (issue 1401: a NIC or queue stall), the resampler legs'
    /// resyncs as `resyncs=N(<worst leg>)` and, for every leg that is playing now, its
    /// resampler as `asrc=<leg>:rate_ppm=..:asrc_phase_frames=..:underruns=..:resyncs=..` (issue
    /// 1461), and dropped wrong-rate VBAN packets as
    /// `rate_rejects=N` (issue 1345), so a rejected stream (which reads as silent) stays explained
    /// after its one warn scrolls away, and a known stream's undecodable packets as
    /// `decode_rejects=N(<worst leg>)` (issue 1467) for the same reason.
    pub fn status_line(&self) -> String {
        let total_rate_rejects: u64 = self
            .participants
            .iter()
            .filter_map(|p| p.rate_rejects)
            .sum();
        let levels: Vec<String> = self
            .participants
            .iter()
            .filter(|p| p.adapter == crate::matrix::ADAPTER_VBAN)
            .map(|p| format!("{}={:.0}dBFS", p.name, p.level_dbfs))
            .collect();
        let rejects = if total_rate_rejects > 0 {
            format!(" rate_rejects={total_rate_rejects}")
        } else {
            String::new()
        };
        let decode_rejects = |p: &ParticipantState| p.decode_rejects.unwrap_or(0);
        let undecodable = if self.participants.iter().map(decode_rejects).sum::<u64>() > 0 {
            format!(
                " decode_rejects={}",
                self.total_naming_worst(decode_rejects)
            )
        } else {
            String::new()
        };
        let leg_resyncs = |p: &ParticipantState| p.jitter.map_or(0, |j| j.resyncs);
        let resyncs = if self.participants.iter().map(leg_resyncs).sum::<u64>() > 0 {
            format!(" resyncs={}", self.total_naming_worst(leg_resyncs))
        } else {
            String::new()
        };
        // Every resampler leg that is playing now (issue 1461): where its clock sits against the
        // hub's and how far its depth is off the target. A muted cambox or a stopped feed is left
        // out (its underruns and resyncs still lead the line as totals).
        let asrc: String = self
            .participants
            .iter()
            .filter(|p| p.rx_packets > 0)
            .filter_map(|p| p.jitter.filter(|j| j.primed).map(|j| (p, j)))
            .map(|(p, j)| {
                format!(
                    " asrc={}:rate_ppm={:+.1}:asrc_phase_frames={:+.1}:underruns={}:resyncs={}",
                    p.name, j.rate_ppm, j.asrc_phase_frames, p.underruns, j.resyncs
                )
            })
            .collect();
        let program_stalls = |p: &ParticipantState| {
            if p.role == crate::matrix::CAMBOX_ROLE {
                0
            } else {
                p.jitter.map_or(0, |j| j.stalls)
            }
        };
        let stalls = if self.participants.iter().map(program_stalls).sum::<u64>() > 0 {
            format!(" stalls={}", self.total_naming_worst(program_stalls))
        } else {
            String::new()
        };
        let lost = if self.lost_ticks > 0 {
            format!(" lost={}", self.lost_ticks)
        } else {
            String::new()
        };
        let tx_dropped = if self.participants.iter().map(|p| p.tx_dropped).sum::<u64>() > 0 {
            format!(" tx_dropped={}", self.total_naming_worst(|p| p.tx_dropped))
        } else {
            String::new()
        };
        // The HDMI audio legs (issue 1424 part 3): where each plays, its pipe depth and its xruns,
        // or that it is silent (the reason is on /api/state and in the leg's own log line).
        let hdmi: String = self
            .participants
            .iter()
            .filter_map(|p| p.hdmi.as_ref().map(|h| (p, h)))
            .map(|(p, h)| match &h.hw {
                Some(hw) => format!(
                    " hdmi={}:{hw}:depth={}:xruns={}",
                    p.name,
                    p.local_audio.map_or(0, |l| l.pipe_depth_frames),
                    h.xruns
                ),
                None => format!(" hdmi={}:silent", p.name),
            })
            .collect();
        // The card legs (issue 1438): the card, the playback pipe depth and each side's xruns
        // (playback/capture) while every side moves audio, else which side is down and why.
        let alsa: String = self
            .participants
            .iter()
            .filter_map(|p| p.alsa.as_ref().map(|a| (p, a)))
            .map(|(p, a)| {
                if a.up() {
                    format!(
                        " alsa={}:{}:depth={}:xruns={}/{}",
                        p.name,
                        a.card,
                        p.local_audio.map_or(0, |l| l.pipe_depth_frames),
                        a.playback.as_ref().map_or(0, |s| s.xruns),
                        a.capture.as_ref().map_or(0, |s| s.xruns)
                    )
                } else {
                    let why = a
                        .playback
                        .iter()
                        .chain(&a.capture)
                        .find(|s| !s.running)
                        .map_or("down", |s| {
                            // The card was found and the child spawned, but it moves no audio
                            // (a PCM another process holds, or it never read yet).
                            if s.state == "ready" {
                                "not running"
                            } else {
                                s.state
                            }
                        });
                    format!(" alsa={}:{}:down({why})", p.name, a.card)
                }
            })
            .collect();
        format!(
            "intercom-hub: status participants={} underruns={} overruns={}{}{}{}{}{}{}{}{}{} {}",
            self.participants.len(),
            self.total_naming_worst(|p| p.underruns),
            self.total_naming_worst(|p| p.overruns),
            stalls,
            lost,
            tx_dropped,
            resyncs,
            rejects,
            undecodable,
            hdmi,
            alsa,
            asrc,
            levels.join(" ")
        )
    }

    /// `N` summed over the participants, followed by `(name)` of the one with the most when `N` > 0
    /// (the first of a tie). The total keeps leading, so a parser of the bare number still works.
    fn total_naming_worst(&self, count: impl Fn(&ParticipantState) -> u64) -> String {
        let total: u64 = self.participants.iter().map(&count).sum();
        // The FIRST participant with the highest count (`max_by_key` would name the last of a tie).
        let mut worst: Option<&ParticipantState> = None;
        for p in &self.participants {
            if worst.is_none_or(|w| count(p) > count(w)) {
                worst = Some(p);
            }
        }
        match worst {
            Some(p) if total > 0 => format!("{total}({})", p.name),
            _ => total.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matrix::Matrix;

    fn matrix() -> Matrix {
        let toml = r#"
[hub]
bind = "0.0.0.0:8790"
vban_bind = "0.0.0.0:6980"
sample_rate = 48000
block_frames = 256

[[participant]]
name = "cam1"
role = "cambox"
adapter = "vban"
host = "cam1.lan"
in_stream = "cam1"
out_stream = "cam1"
in_channels = 2
out_channels = 2

[[participant]]
name = "cutters"
role = "cutters"
adapter = "none"
in_channels = 2
out_channels = 4
"#;
        Matrix::from_toml(toml).unwrap()
    }

    #[test]
    fn snapshot_serializes_expected_fields() {
        let m = matrix();
        let stats = vec![
            RuntimeStats {
                rx_packets: 10,
                tx_packets: 9,
                tx_dropped: 0,
                underruns: 1,
                overruns: 0,
                last_rx_age_ms: Some(5),
                level_dbfs: -12.0,
                out_level_dbfs: None,
                sample_rate: Some(48000),
                rate_rejects: 0,
                decode_rejects: 0,
                local_audio: None,
                jitter: None,
                hdmi: None,
                alsa: None,
                dlink: None,
            },
            RuntimeStats::default(),
        ];
        let hs = HubState::snapshot(&m, "1.7.0-test", &stats);
        let v: serde_json::Value = serde_json::to_value(&hs).unwrap();
        assert_eq!(v["version"], "1.7.0-test");
        assert_eq!(v["sample_rate"], 48000);
        assert_eq!(v["participants"][0]["name"], "cam1");
        assert_eq!(v["participants"][0]["adapter"], "vban");
        assert_eq!(v["participants"][0]["rx_packets"], 10);
        assert_eq!(v["participants"][0]["last_rx_age_ms"], 5);
        assert_eq!(v["participants"][0]["sample_rate"], 48000);
        assert_eq!(v["participants"][1]["name"], "cutters");
        assert_eq!(v["participants"][1]["adapter"], "none");
        // default stats render as zeros / null age.
        assert_eq!(v["participants"][1]["rx_packets"], 0);
        assert!(v["participants"][1]["last_rx_age_ms"].is_null());
    }

    #[test]
    fn status_line_reports_underruns_and_vban_levels() {
        let m = matrix();
        let stats = vec![
            RuntimeStats {
                underruns: 3,
                level_dbfs: -20.0,
                ..Default::default()
            },
            RuntimeStats::default(),
        ];
        let hs = HubState::snapshot(&m, "v", &stats);
        let line = hs.status_line();
        assert!(line.contains("underruns=3"), "got: {line}");
        assert!(line.contains("cam1=-20dBFS"), "got: {line}");
        // The non-vban cutters participant is not a VBAN level line.
        assert!(!line.contains("cutters="), "got: {line}");
    }
}
