//! The per-camera headset proof (intercom#53, owner 29.11.2026: "the system must SHOW per camera
//! whether the headset really plays"). Design: issue 53 comment 7627821497; camera-box's three
//! binding points: comment 7624945129.
//!
//! - **The report.** Once a second an `intercom-cambox` sends its hub one VBAN TEXT packet on its
//!   own mic stream name ([`intercom_vban::HeadsetReport`]): the peak it wrote to the headset card,
//!   the peak of our return audio as it arrived, its own path verdict, mute, starved, card. The
//!   VBAN receive task hands every TEXT packet to [`Proofs::take_text`] BEFORE the audio demux. It
//!   is taken ONLY from the camera's current return address IP ([`ReturnAddrs::current`]: the
//!   learned source of its stream, else the TOML host) with the stream name of that camera's
//!   `in_stream`; a report of a proved camera from another address, or one that does not parse,
//!   counts in `rejected`. A TEXT packet of any other stream goes on to the audio demux unchanged.
//! - **The state** ([`ProofWatch`], once a second from the published snapshot's `out_level_dbfs`):
//!   `no_proof` (grey: never reported since the start, e.g. an in-program camera; never red, never
//!   an alarm), `ok` (green), `silent_while_fed` (red: the box wrote silence for more than
//!   [`RED_SILENT_S`] reported seconds in a row while our own mix for it was above
//!   [`FED_DBFS`] within the last [`FED_WINDOW_S`]), `reports_stopped` (red: it had reported and
//!   nothing came for [`REPORTS_STOPPED_MS`]), `gone` (grey: no report for [`GONE_AFTER_S`], a
//!   camera switched off after the event; the alarm fired when it stopped).
//! - **The test tone** ([`TestTone`]): `POST /api/cambox/{name}/tone` mixes [`TONE_SECONDS`] of a
//!   [`TONE_FREQ_HZ`] tone at [`TONE_LEVEL_DBFS`] into THAT camera's return leg only, after the
//!   trims (`Engine::mix_tick`): one relaxed load per block on hub-mix, no lock, no allocation.
//!   Never into the program, the cutters, the phones or another camera. Its result comes from the
//!   reports that cover it ([`ToneResult`]).

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use intercom_vban::{is_text_packet, HeadsetReport, VbanText};
use serde::Serialize;

use crate::cambox_mute::{cambox_legs, CamboxLeg};
use crate::matrix::Matrix;
use crate::return_addr::ReturnAddrs;
use crate::state::HubState;

/// Our mix for a camera counts as "non-silent" above this (the alive pip alone is -30 dBFS).
pub const FED_DBFS: f32 = -50.0;
/// A reported written peak at or below this is silence (a sample of 1 is -90.3 dBFS).
pub const SILENT_DBFS: f32 = -90.0;
/// A second counts as fed while our mix was non-silent within this many seconds (the pip comes
/// every 10 s).
pub const FED_WINDOW_S: u32 = 12;
/// Red after more silent reported seconds in a row than this while fed. Above the pip interval,
/// so a healthy idle box (silence between two pips) never gets there.
pub const RED_SILENT_S: u32 = 15;
/// A camera that reported and then sent nothing for this long is red.
pub const REPORTS_STOPPED_MS: u64 = 5_000;
/// ... and grey again (`gone`) after this long: switched off after the event.
pub const GONE_AFTER_S: u64 = 600;

/// The test tone: a sine of this frequency (not the pip's 1 kHz), this loud, this long.
pub const TONE_FREQ_HZ: f32 = 660.0;
pub const TONE_LEVEL_DBFS: f32 = -20.0;
pub const TONE_SECONDS: u32 = 2;
/// Raised-cosine fades at both ends (no click).
pub const TONE_FADE_MS: u32 = 20;
/// The tone counts as heard when a report covering it says the box wrote at least this.
pub const TONE_HEARD_DBFS: f32 = -40.0;
/// When the last report before the tone was already at least [`TONE_HEARD_DBFS`], the tone is heard
/// only when a covering report is this much louder than it.
pub const TONE_RISE_DB: f32 = 6.0;
/// Reports this long after the tone's end still cover it (a report covers the second before it,
/// plus the box's queue and lead).
pub const TONE_GRACE_MS: u64 = 2_500;
/// A report this soon after the start does not cover the tone yet.
pub const TONE_LEAD_IN_MS: u64 = 300;

/// What the cutters' page, `/api/status` and the journal call a camera's headset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofState {
    NoProof,
    Ok,
    SilentWhileFed,
    ReportsStopped,
    Gone,
}

impl ProofState {
    pub fn code(self) -> &'static str {
        match self {
            ProofState::NoProof => "no_proof",
            ProofState::Ok => "ok",
            ProofState::SilentWhileFed => "silent_while_fed",
            ProofState::ReportsStopped => "reports_stopped",
            ProofState::Gone => "gone",
        }
    }

    /// `green` / `red` / `grey`.
    pub fn color(self) -> &'static str {
        match self {
            ProofState::Ok => "green",
            ProofState::SilentWhileFed | ProofState::ReportsStopped => "red",
            ProofState::NoProof | ProofState::Gone => "grey",
        }
    }

    pub fn is_red(self) -> bool {
        self.color() == "red"
    }

    /// The problem text in the journal while red (and on `/api/status` for the state that warns
    /// the link, [`ProofState::warns_link`]).
    pub fn problem(self, silent_s: u32) -> Option<String> {
        match self {
            ProofState::SilentWhileFed => Some(format!(
                "headset silent while fed: the box played silence for {silent_s} s while the hub sent it audio"
            )),
            ProofState::ReportsStopped => Some(format!(
                "headset reports stopped: the box sent no report for {} s",
                REPORTS_STOPPED_MS / 1000
            )),
            _ => None,
        }
    }

    /// Whether this state warns the camera's `/api/status` link. Only a box that plays silence
    /// while we feed it: stopped reports are also every camera switched off after an event, and
    /// the owner wants no amber when nothing is wrong (2026-12-10), so they show on the page, in
    /// the journal and in the link's detail only.
    pub fn warns_link(self) -> bool {
        self == ProofState::SilentWhileFed
    }
}

/// A refused report is logged at most once per camera in this long (the rest are counted).
pub const REFUSAL_LOG_FLOOR: Duration = Duration::from_secs(10);

/// The last report taken from a camera.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Latest {
    pub report: HeadsetReport,
    pub at: Instant,
    /// Reports taken so far (the latest's number).
    pub seq: u64,
}

/// A change worth one journal line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    pub warn: bool,
    pub text: String,
}

/// One camera's state machine, ticked once a second (pure).
#[derive(Debug, Clone)]
pub struct ProofWatch {
    state: ProofState,
    /// Seconds since our mix for the camera was above [`FED_DBFS`].
    fed_ago: Option<u32>,
    /// Silent reported seconds in a row while fed.
    silent_s: u32,
    /// The last report counted.
    counted: u64,
}

impl Default for ProofWatch {
    fn default() -> Self {
        ProofWatch {
            state: ProofState::NoProof,
            fed_ago: None,
            silent_s: 0,
            counted: 0,
        }
    }
}

fn is_silent(report: &HeadsetReport) -> bool {
    report.written_dbfs.is_none_or(|w| w <= SILENT_DBFS)
}

impl ProofWatch {
    pub fn state(&self) -> ProofState {
        self.state
    }

    pub fn silent_s(&self) -> u32 {
        self.silent_s
    }

    /// One second: `hub_out_dbfs` = our mix for this camera over the last status second
    /// (`out_level_dbfs`), `latest` = its last report. Returns the journal line of a change into,
    /// out of or between red states.
    pub fn tick(
        &mut self,
        camera: &str,
        now: Instant,
        latest: Option<&Latest>,
        hub_out_dbfs: Option<f32>,
    ) -> Option<Transition> {
        self.fed_ago = if hub_out_dbfs.is_some_and(|d| d > FED_DBFS) {
            Some(0)
        } else {
            self.fed_ago.map(|s| s.saturating_add(1))
        };
        let fed = self.fed_ago.is_some_and(|s| s < FED_WINDOW_S);
        let state = match latest {
            None => ProofState::NoProof,
            Some(l) => {
                if l.seq != self.counted {
                    self.counted = l.seq;
                    self.silent_s = if is_silent(&l.report) && fed {
                        self.silent_s.saturating_add(1)
                    } else {
                        0
                    };
                }
                let age = now.saturating_duration_since(l.at);
                if age >= Duration::from_secs(GONE_AFTER_S) {
                    self.silent_s = 0;
                    ProofState::Gone
                } else if age >= Duration::from_millis(REPORTS_STOPPED_MS) {
                    self.silent_s = 0;
                    ProofState::ReportsStopped
                } else if self.silent_s > RED_SILENT_S {
                    ProofState::SilentWhileFed
                } else {
                    ProofState::Ok
                }
            }
        };
        let before = std::mem::replace(&mut self.state, state);
        if before == state || (!before.is_red() && !state.is_red()) {
            return None;
        }
        Some(if state.is_red() {
            // ONE warning when it turns red; a change between two red states is an info line.
            Transition {
                warn: !before.is_red(),
                text: format!(
                    "headset proof: {camera} RED ({}): {}",
                    state.code(),
                    state.problem(self.silent_s).unwrap_or_default()
                ),
            }
        } else {
            Transition {
                warn: false,
                text: format!(
                    "headset proof: {camera} no longer red (was {}, now {})",
                    before.code(),
                    state.code()
                ),
            }
        })
    }
}

/// The test tone's request slot, shared by the control route and the engine (an `Arc`, inside
/// `Levels` like the pip switch). 0 = no tone; else `(participant id + 1) << 32 | blocks left`.
#[derive(Debug, Clone, Default)]
pub struct TestTone(Arc<AtomicU64>);

/// Why a tone did not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToneBusy;

impl TestTone {
    /// Start `blocks` blocks of the tone into participant `id`; refused while one plays.
    pub fn start(&self, id: usize, blocks: u32) -> Result<(), ToneBusy> {
        let v = ((id as u64 + 1) << 32) | u64::from(blocks.max(1));
        self.0
            .compare_exchange(0, v, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| ToneBusy)
    }

    pub fn is_playing(&self) -> bool {
        self.0.load(Ordering::Relaxed) != 0
    }

    /// The real-time read, once per mixed block: `(participant id, blocks left before this one)`
    /// and the slot moved on by one block. One relaxed load when no tone plays.
    #[inline]
    pub fn take_block(&self) -> Option<(usize, u32)> {
        let v = self.0.load(Ordering::Relaxed);
        if v == 0 {
            return None;
        }
        let left = (v & 0xFFFF_FFFF) as u32;
        let id = ((v >> 32) - 1) as usize;
        let next = if left > 1 { v - 1 } else { 0 };
        // Only this thread moves a running tone; a failed exchange = a new tone was just set.
        let _ = self
            .0
            .compare_exchange(v, next, Ordering::AcqRel, Ordering::Relaxed);
        Some((id, left))
    }
}

/// The tone's samples, built once (never on the real-time thread).
#[derive(Debug, Clone)]
pub struct ToneWave {
    samples: Vec<f32>,
    block_frames: usize,
}

impl ToneWave {
    pub fn new(sample_rate: u32, block_frames: usize) -> Self {
        let block_frames = block_frames.max(1);
        let blocks = tone_blocks(sample_rate, block_frames) as usize;
        let n = blocks * block_frames;
        let fade = (sample_rate as usize * TONE_FADE_MS as usize / 1000).max(1);
        let peak = 32768.0 * 10f32.powf(TONE_LEVEL_DBFS / 20.0);
        let step = 2.0 * std::f32::consts::PI * TONE_FREQ_HZ / sample_rate.max(1) as f32;
        let samples = (0..n)
            .map(|i| {
                let edge = i.min(n - 1 - i);
                let env = if edge < fade {
                    0.5 * (1.0 - (std::f32::consts::PI * edge as f32 / fade as f32).cos())
                } else {
                    1.0
                };
                peak * env * (step * i as f32).sin()
            })
            .collect();
        ToneWave {
            samples,
            block_frames,
        }
    }

    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    /// The samples of the block with `left` blocks left (the first block has all of them left).
    #[inline]
    pub fn block(&self, left: u32) -> &[f32] {
        let blocks = self.samples.len() / self.block_frames;
        let index = blocks.saturating_sub(left as usize);
        let start = index * self.block_frames;
        let end = (start + self.block_frames).min(self.samples.len());
        self.samples.get(start..end).unwrap_or(&[])
    }
}

/// Blocks in one tone.
pub fn tone_blocks(sample_rate: u32, block_frames: usize) -> u32 {
    (u64::from(sample_rate) * u64::from(TONE_SECONDS)).div_ceil(block_frames.max(1) as u64) as u32
}

/// One test tone's run on a camera.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ToneRun {
    started: Instant,
    /// The written peak of the last report before the start: what played without the tone.
    baseline: Option<f32>,
    /// The loudest written peak of a report covering it.
    best: Option<f32>,
    reports: u32,
}

/// The tone's result as the page and verify-strih read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToneResult {
    Playing,
    Heard,
    NotHeard,
    NoReport,
    /// Something else was already as loud as the tone (the cameraman talking, a cutter, the
    /// program): the reports cannot tell the tone apart. Try again in a quiet moment.
    Inconclusive,
}

impl ToneResult {
    pub fn code(self) -> &'static str {
        match self {
            ToneResult::Playing => "playing",
            ToneResult::Heard => "heard",
            ToneResult::NotHeard => "not_heard",
            ToneResult::NoReport => "no_report",
            ToneResult::Inconclusive => "inconclusive",
        }
    }
}

fn tone_window_end(started: Instant) -> Instant {
    started + Duration::from_secs(u64::from(TONE_SECONDS)) + Duration::from_millis(TONE_GRACE_MS)
}

impl ToneRun {
    fn result(&self, now: Instant) -> ToneResult {
        let loud_before = self.baseline.is_some_and(|b| b >= TONE_HEARD_DBFS);
        if now < tone_window_end(self.started) {
            ToneResult::Playing
        } else if loud_before {
            // Heard only as a clear rise over what already played (the tone is -20 dBFS).
            match (self.best, self.baseline) {
                (Some(best), Some(base)) if best >= base + TONE_RISE_DB => ToneResult::Heard,
                _ if self.reports == 0 => ToneResult::NoReport,
                // Nothing as loud as the tone played during it: a clear answer.
                (best, _) if best.is_none_or(|b| b < TONE_HEARD_DBFS) => ToneResult::NotHeard,
                _ => ToneResult::Inconclusive,
            }
        } else if self.best.is_some_and(|b| b >= TONE_HEARD_DBFS) {
            ToneResult::Heard
        } else if self.reports == 0 {
            ToneResult::NoReport
        } else {
            ToneResult::NotHeard
        }
    }

    fn covers(&self, at: Instant) -> bool {
        at >= self.started + Duration::from_millis(TONE_LEAD_IN_MS)
            && at <= tone_window_end(self.started)
    }
}

/// `cameras[].headset.tone` on `GET /api/levels`.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ToneView {
    pub result: &'static str,
    /// Since the tone started.
    pub age_ms: u64,
    /// The loudest written peak a covering report carried.
    pub best_db: Option<f32>,
}

/// `cameras[].headset` on `GET /api/levels` (intercom#53).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HeadsetView {
    /// `no_proof` / `ok` / `silent_while_fed` / `reports_stopped` / `gone`.
    pub state: &'static str,
    /// `green` / `red` / `grey`.
    pub color: &'static str,
    /// The camera has reported since the hub started.
    pub reported: bool,
    /// The last report's written peak (what the headset card got), dBFS.
    pub played_db: Option<f32>,
    /// The last report's received peak (our return audio as it arrived), dBFS.
    pub received_db: Option<f32>,
    /// The box's own verdict (`ok` / `silent_while_fed` / `no_feed`).
    pub box_path: Option<&'static str>,
    pub muted: Option<bool>,
    pub starved: Option<bool>,
    pub card_running: Option<bool>,
    /// Silent reported seconds in a row while the hub fed it.
    pub silent_while_fed_s: u32,
    /// Since the last report.
    pub age_ms: Option<u64>,
    pub reports: u64,
    /// TEXT packets with this camera's stream name refused (wrong source, not a report).
    pub rejected: u64,
    pub tone: Option<ToneView>,
}

#[derive(Debug, Default)]
struct CamState {
    latest: Option<Latest>,
    rejected: u64,
    /// The last LOGGED refusal: its source and whether the source was the camera's (then the body
    /// was the problem). A refusal is logged when this changes; cleared by an accepted report.
    refusal_seen: Option<(IpAddr, bool)>,
    /// A changed refusal the floor held back: the next refusal after the floor logs it.
    refusal_pending: bool,
    /// When a refusal was last logged ([`REFUSAL_LOG_FLOOR`]).
    refusal_logged: Option<Instant>,
    watch: ProofWatch,
    tone: Option<ToneRun>,
}

/// What a datagram was, for the receive task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextOutcome {
    /// Not a TEXT packet: the audio demux takes it.
    NotText,
    Accepted,
    /// Refused; the line to log (after the lock) when the refusal is new.
    Rejected(Option<String>),
}

/// Why a tone did not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToneRefusal {
    Unknown,
    Busy,
    /// The camera does not report now (`no_proof`, `reports_stopped`, `gone`).
    NotReporting,
}

/// Whether a camera in `state` may get the test tone: it reports now.
pub fn tone_allowed(state: ProofState) -> bool {
    matches!(state, ProofState::Ok | ProofState::SilentWhileFed)
}

/// A VBAN header's 16-byte stream name up to its first NUL (the caller checked the length).
fn raw_stream_name(data: &[u8]) -> &[u8] {
    let name = &data[8..24];
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    &name[..end]
}

/// The cameras' proofs, shared by the receive task, the 1 s evaluator, the control routes and
/// `/api/status`. Every lock is held for a copy or a counter only; nothing is logged under it.
#[derive(Debug, Clone, Default)]
pub struct Proofs {
    cameras: Arc<[CamboxLeg]>,
    addrs: Arc<Mutex<ReturnAddrs>>,
    state: Arc<Mutex<Vec<CamState>>>,
    tone: TestTone,
    tone_blocks: u32,
}

impl Proofs {
    /// Every `cambox` participant with a VBAN return leg and an incoming stream, in slot order.
    pub fn from_matrix(matrix: &Matrix, addrs: Arc<Mutex<ReturnAddrs>>) -> Self {
        // A camera proves its headset only with an incoming stream (its reports come on it).
        let cameras: Vec<CamboxLeg> = cambox_legs(matrix)
            .into_iter()
            .filter(|l| l.in_stream.is_some())
            .collect();
        let state = cameras.iter().map(|_| CamState::default()).collect();
        Proofs {
            cameras: cameras.into(),
            addrs,
            state: Arc::new(Mutex::new(state)),
            tone: matrix.levels.test_tone().clone(),
            tone_blocks: tone_blocks(matrix.hub.sample_rate, matrix.hub.block_frames),
        }
    }

    pub fn cameras(&self) -> &[CamboxLeg] {
        &self.cameras
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<CamState>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take a datagram from `from` if it is a TEXT packet: a camera's report is accepted only from
    /// that camera's current return address IP and only when its body parses.
    pub fn take_text(&self, from: SocketAddr, data: &[u8], now: Instant) -> TextOutcome {
        if !is_text_packet(data) {
            return TextOutcome::NotText;
        }
        // The stream name straight from the header: a TEXT packet that is none of our cameras'
        // goes on to the audio demux as before (a known stream's `decode_rejects`, issue 1467).
        let Some(index) = self
            .cameras
            .iter()
            .position(|c| c.in_stream.as_deref().map(str::as_bytes) == Some(raw_stream_name(data)))
        else {
            return TextOutcome::NotText;
        };
        let camera = &self.cameras[index];
        // Copied out of the table's lock (the block loop takes it every block).
        let expected = self
            .addrs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current(camera.slot)
            .map(|a| canonical(a.ip()));
        let from_ip = canonical(from.ip());
        let report = VbanText::decode(data)
            .ok()
            .and_then(|t| HeadsetReport::parse(&t.body));
        let mut state = self.lock();
        let cam = &mut state[index];
        match (expected == Some(from_ip), report) {
            (true, Some(report)) => {
                let seq = cam.latest.map_or(1, |l| l.seq + 1);
                cam.latest = Some(Latest {
                    report,
                    at: now,
                    seq,
                });
                // A refusal after this one is news again.
                cam.refusal_seen = None;
                cam.refusal_pending = false;
                if let Some(run) = cam.tone.as_mut().filter(|r| r.covers(now)) {
                    run.reports += 1;
                    if let Some(w) = report.written_dbfs {
                        run.best = Some(run.best.map_or(w, |b: f32| b.max(w)));
                    }
                }
                TextOutcome::Accepted
            }
            (source_ok, _) => {
                cam.rejected += 1;
                // Logged when the refusal changed (another source, or a body / source problem)
                // since the last LOGGED one, at most once per floor; a change the floor holds
                // back stays pending, so a lasting fault is always named once.
                let changed = cam.refusal_seen != Some((from_ip, source_ok));
                if !(changed || cam.refusal_pending) {
                    return TextOutcome::Rejected(None);
                }
                let floor_passed = cam
                    .refusal_logged
                    .is_none_or(|t| now.saturating_duration_since(t) >= REFUSAL_LOG_FLOOR);
                if !floor_passed {
                    cam.refusal_pending = true;
                    return TextOutcome::Rejected(None);
                }
                cam.refusal_seen = Some((from_ip, source_ok));
                cam.refusal_pending = false;
                cam.refusal_logged = Some(now);
                let why = if source_ok {
                    "it is not a headset report".to_string()
                } else {
                    let want = expected.map_or("no address yet".to_string(), |ip| ip.to_string());
                    format!("it is not from the camera's address ({want})")
                };
                TextOutcome::Rejected(Some(format!(
                    "headset report for {} from {from_ip} refused: {why} ({} refused so far)",
                    camera.name, cam.rejected
                )))
            }
        }
    }

    /// The 1 s evaluation from the hub's latest snapshot: the lines to log (after the lock).
    pub fn tick(&self, snapshot: &HubState, now: Instant) -> Vec<Transition> {
        let levels: Vec<Option<f32>> = self
            .cameras
            .iter()
            .map(|c| {
                snapshot
                    .participants
                    .iter()
                    .find(|p| p.name == c.name)
                    .and_then(|p| p.out_level_dbfs)
            })
            .collect();
        let mut state = self.lock();
        self.cameras
            .iter()
            .zip(state.iter_mut())
            .zip(levels)
            .filter_map(|((c, s), level)| s.watch.tick(&c.name, now, s.latest.as_ref(), level))
            .collect()
    }

    /// Start the test tone into `name`'s headset. Only a camera that reports now (`ok` or
    /// `silent_while_fed`): a tone into a camera that cannot report its result (an in-program
    /// one, a stopped box) proves nothing and goes through audio this hub cannot check.
    pub fn start_tone(&self, name: &str, now: Instant) -> Result<(), ToneRefusal> {
        let index = self
            .cameras
            .iter()
            .position(|c| c.name == name)
            .ok_or(ToneRefusal::Unknown)?;
        let mut state = self.lock();
        let cam = &mut state[index];
        if !tone_allowed(cam.watch.state()) {
            return Err(ToneRefusal::NotReporting);
        }
        self.tone
            .start(self.cameras[index].id, self.tone_blocks)
            .map_err(|_| ToneRefusal::Busy)?;
        cam.tone = Some(ToneRun {
            started: now,
            baseline: cam.latest.map(|l| l.report.written_dbfs.unwrap_or(-120.0)),
            best: None,
            reports: 0,
        });
        Ok(())
    }

    /// The tone's length in seconds (for the route's answer).
    pub fn tone_seconds(&self) -> u32 {
        TONE_SECONDS
    }

    /// Each camera's headset as `GET /api/levels` shows it.
    pub fn views(&self, now: Instant) -> Vec<(String, HeadsetView)> {
        let state = self.lock();
        self.cameras
            .iter()
            .zip(state.iter())
            .map(|(c, s)| (c.name.clone(), view(s, now)))
            .collect()
    }

    /// Whether a TEXT packet came on the camera's stream since the start, accepted or refused.
    pub fn sent_a_report(&self, name: &str) -> bool {
        let index = self.cameras.iter().position(|c| c.name == name);
        index.is_some_and(|i| {
            let cam = &self.lock()[i];
            cam.latest.is_some() || cam.rejected > 0
        })
    }

    /// The camera's state and its problem while red (for `/api/status`).
    pub fn state_of(&self, name: &str) -> Option<(ProofState, u32)> {
        let index = self.cameras.iter().position(|c| c.name == name)?;
        let state = self.lock();
        let w = &state[index].watch;
        Some((w.state(), w.silent_s()))
    }
}

fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}

fn view(s: &CamState, now: Instant) -> HeadsetView {
    let state = s.watch.state();
    let r = s.latest.map(|l| l.report);
    HeadsetView {
        state: state.code(),
        color: state.color(),
        reported: s.latest.is_some(),
        played_db: r.and_then(|r| r.written_dbfs),
        received_db: r.and_then(|r| r.received_dbfs),
        box_path: r.map(|r| r.path.code()),
        muted: r.map(|r| r.muted),
        starved: r.map(|r| r.starved),
        card_running: r.map(|r| r.card_running),
        silent_while_fed_s: s.watch.silent_s(),
        age_ms: s
            .latest
            .map(|l| now.saturating_duration_since(l.at).as_millis() as u64),
        reports: s.latest.map_or(0, |l| l.seq),
        rejected: s.rejected,
        tone: s.tone.map(|t| ToneView {
            result: t.result(now).code(),
            age_ms: now.saturating_duration_since(t.started).as_millis() as u64,
            best_db: t.best,
        }),
    }
}

/// Judge every camera's headset proof once a second, on each snapshot the block loop publishes
/// (its `out_level_dbfs` is the second the proof compares with), and log a change into or out of
/// red after the lock. No task on a hub without a cambox leg.
pub fn spawn_evaluator(proofs: &Proofs, mut live: tokio::sync::watch::Receiver<Arc<HubState>>) {
    if proofs.cameras().is_empty() {
        return;
    }
    let proofs = proofs.clone();
    tokio::spawn(async move {
        while live.changed().await.is_ok() {
            let snap = live.borrow_and_update().clone();
            for t in proofs.tick(&snap, Instant::now()) {
                if t.warn {
                    tracing::warn!("{}", t.text);
                } else {
                    tracing::info!("{}", t.text);
                }
            }
        }
    });
}
