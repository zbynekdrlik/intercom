//! The cutters' level sliders (intercom#34): a trim on top of the matrix's fixed `gain_db`.
//!
//! A `[[level]]` table in the routing TOML names one slider: an id (`name`), the Slovak label the
//! page shows, the output participant it trims (`dst`, the cutters), and its `sources` — a
//! participant (`"lv1"`, every channel) or one input channel of it (`"foh_dante:3"`). At load
//! ([`resolve`]) each slider takes every existing point from its sources into `dst`; the TOML's
//! `gain_db` stays the base and the slider multiplies it (0 dB = today's mix, bit for bit).
//!
//! The real-time side is one relaxed atomic load per point per block ([`Levels::linear`]): an
//! `AtomicU32` holding the f32 linear factor (0 when muted). Everything else (the HTTP control
//! routes, `/api/state`, the state file) runs off the hub-mix thread; a writer lock orders the
//! changes and their file writes, and the real-time thread never takes it.
//!
//! The values survive a restart in `levels_file` ([`Levels::load_file`], [`Levels::save_file`]):
//! read once at start (known names clamped into their range; an unknown name or a broken file is
//! logged and ignored, never fatal), written atomically (a temp file + rename) on every change.

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::headset_proof::TestTone;
use crate::matrix::{gain_linear, Participant, Point};
use crate::pip::PipSwitch;

/// The state file the unit's `StateDirectory=intercom-hub` holds, beside dlink's `dlink.toml`.
pub const DEFAULT_LEVELS_FILE: &str = "/var/lib/intercom-hub/levels.toml";
/// The loopback-only control listener (the box's nginx and the public phone front proxy only
/// `:8790`, so nothing outside the box reaches the sliders).
pub const DEFAULT_CONTROL_BIND: &str = "127.0.0.1:8791";
/// A slider's range when the TOML gives none.
pub const DEFAULT_MIN_DB: f32 = -60.0;
pub const DEFAULT_MAX_DB: f32 = 12.0;
/// The widest range a slider may declare: below -120 dB is silence anyway, above +24 dB clips.
const RANGE_FLOOR_DB: f32 = -120.0;
const RANGE_CEIL_DB: f32 = 24.0;
/// A slider name is a URL path segment (`PUT /api/levels/{name}`).
const MAX_NAME_LEN: usize = 32;

fn default_min_db() -> f32 {
    DEFAULT_MIN_DB
}
fn default_max_db() -> f32 {
    DEFAULT_MAX_DB
}

/// The wire shape of a `[[level]]` table.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LevelToml {
    pub name: String,
    pub label: String,
    pub dst: String,
    /// The trimmed sources; empty (omitted) on a master.
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default = "default_min_db")]
    pub min_db: f32,
    #[serde(default = "default_max_db")]
    pub max_db: f32,
    /// intercom#38: a master trims the whole `dst` output (every point into it) on top of the
    /// per-source sliders. It takes no `sources` and claims no point; one per `dst`.
    #[serde(default)]
    pub master: bool,
    /// intercom#38: the old slider (a #34 group) whose stored value this slider starts at when
    /// the state file has none of its own (`program` -> `foh`, `kamery` -> `cam1`).
    #[serde(default)]
    pub from: Option<String>,
}

/// One resolved slider.
#[derive(Debug, Clone)]
pub struct LevelSpec {
    pub name: String,
    pub label: String,
    /// The output participant's id and name.
    pub dst: usize,
    pub dst_name: String,
    /// The sources as authored (`"lv1"`, `"foh_dante:3"`).
    pub sources: Vec<String>,
    pub min_db: f32,
    pub max_db: f32,
    /// How many matrix points the slider trims (a master: every point into `dst`).
    pub points: usize,
    /// A master trims the whole `dst` output after the point sum ([`Levels::master_of`]).
    pub master: bool,
    /// The old slider whose stored value this one starts at (the #34 migration).
    pub from: Option<String>,
}

/// One slider's live value. `linear` is all the real-time thread reads.
#[derive(Debug)]
struct LevelValue {
    /// f32 bits: `10^(db/20)`, or 0 while muted.
    linear: AtomicU32,
    /// The dB the cutter set (f32 bits, low 32) and the mute (bit 32), in ONE atomic so a reader
    /// never sees a new mute with an old dB.
    setting: AtomicU64,
}

const MUTED_BIT: u64 = 1 << 32;

fn pack(db: f32, muted: bool) -> u64 {
    u64::from(db.to_bits()) | if muted { MUTED_BIT } else { 0 }
}

fn unpack(v: u64) -> (f32, bool) {
    (f32::from_bits(v as u32), v & MUTED_BIT != 0)
}

impl LevelValue {
    fn unity() -> Self {
        LevelValue {
            linear: AtomicU32::new(1f32.to_bits()),
            setting: AtomicU64::new(pack(0.0, false)),
        }
    }
}

/// The slider set: the specs + their live values, shared (an `Arc`) by the engine, `/api/state`
/// and the control routes. A clone shares the same values.
#[derive(Debug, Clone, Default)]
pub struct Levels {
    specs: Arc<[LevelSpec]>,
    values: Arc<[LevelValue]>,
    /// Orders the changes and their file writes. Never taken on the hub-mix thread.
    writer: Arc<Mutex<()>>,
    /// The alive pip's live switch (intercom#36): stored in the same state file, changed through
    /// the same control listener, ON when nothing is stored.
    pip: PipSwitch,
    /// The headset test tone's request slot (intercom#53): the control route sets it, the engine
    /// reads it once per block. Never stored.
    tone: TestTone,
}

/// Serialized as its sliders' [`LevelState`]s, read when serde runs: a snapshot built on the
/// hub-mix thread carries only this `Arc` clone (no allocation there), and the HTTP side renders
/// the values when it serves `/api/state` or a `/ws` push.
impl Serialize for Levels {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        self.states().serialize(serializer)
    }
}

/// A slider's value as the API and `/api/state` show it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LevelState {
    pub name: String,
    pub label: String,
    pub dst: String,
    pub sources: Vec<String>,
    pub db: f32,
    pub muted: bool,
    pub min_db: f32,
    pub max_db: f32,
    pub points: usize,
    /// intercom#38, additive: the whole-output master (no sources).
    pub master: bool,
}

/// What one change did (for the log line and the response).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LevelChange {
    pub old_db: f32,
    pub old_muted: bool,
    pub db: f32,
    pub muted: bool,
}

/// A source as authored: a participant, or one 1-based input channel of it.
fn parse_source(s: &str) -> Result<(&str, Option<usize>)> {
    match s.split_once(':') {
        None => Ok((s, None)),
        Some((name, ch)) => {
            let ch: usize = ch
                .parse()
                .map_err(|_| anyhow!("source '{s}': the channel after ':' must be a number"))?;
            Ok((name, Some(ch)))
        }
    }
}

fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= MAX_NAME_LEN
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Resolve the `[[level]]` tables onto the loaded points: each slider claims every point from its
/// sources into its `dst` (sets `Point::level`). Refuses a bad or repeated name, an empty label,
/// an unknown participant or channel, a `dst` with no output, a source with no point into `dst`, a
/// point two sliders claim, and a bad range.
pub fn resolve(
    raw: Vec<LevelToml>,
    participants: &[Participant],
    index: &HashMap<String, usize>,
    points: &mut [Point],
) -> Result<Levels> {
    let mut specs: Vec<LevelSpec> = Vec::with_capacity(raw.len());
    let mut names = std::collections::HashSet::new();
    // Every slider of this config: a `from` must name an OLD slider, never one of these.
    let current: std::collections::HashSet<String> = raw.iter().map(|l| l.name.clone()).collect();
    for (slot, l) in raw.into_iter().enumerate() {
        let who = format!("level '{}'", l.name);
        if !valid_name(&l.name) {
            bail!("{who}: the name must be 1..={MAX_NAME_LEN} of a-z 0-9 _ - (it is a URL path)");
        }
        if !names.insert(l.name.clone()) {
            bail!("{who}: declared twice");
        }
        if l.label.trim().is_empty() {
            bail!("{who}: the label must not be empty");
        }
        if !(l.min_db.is_finite() && l.max_db.is_finite())
            || l.min_db < RANGE_FLOOR_DB
            || l.max_db > RANGE_CEIL_DB
            || l.min_db > 0.0
            || l.max_db < 0.0
            || l.min_db >= l.max_db
        {
            bail!(
                "{who}: range {} .. {} dB must hold 0 dB inside {RANGE_FLOOR_DB} .. {RANGE_CEIL_DB}",
                l.min_db,
                l.max_db
            );
        }
        let dst = *index
            .get(&l.dst)
            .ok_or_else(|| anyhow!("{who}: unknown dst participant '{}'", l.dst))?;
        if participants[dst].out_channels == 0 {
            bail!("{who}: dst '{}' has no output channels", l.dst);
        }
        if let Some(f) = &l.from {
            if !valid_name(f) {
                bail!("{who}: 'from' must be 1..={MAX_NAME_LEN} of a-z 0-9 _ - (an old slider's name)");
            }
            if current.contains(f) {
                bail!("{who}: 'from' names '{f}', a slider of this config (it carries over an OLD slider's stored value only)");
            }
        }
        let claimed = if l.master {
            resolve_master(&l, &who, dst, &specs, points)?
        } else {
            claim_sources(&l, &who, (slot, dst), (participants, index), &specs, points)?
        };
        specs.push(LevelSpec {
            name: l.name,
            label: l.label,
            dst,
            dst_name: participants[dst].name.clone(),
            sources: l.sources,
            min_db: l.min_db,
            max_db: l.max_db,
            points: claimed,
            master: l.master,
            from: l.from,
        });
    }
    let values: Vec<LevelValue> = specs.iter().map(|_| LevelValue::unity()).collect();
    Ok(Levels {
        specs: specs.into(),
        values: values.into(),
        writer: Arc::new(Mutex::new(())),
        pip: PipSwitch::default(),
        tone: TestTone::default(),
    })
}

/// A master: no sources, at most one per `dst`, and `dst` must have points. Claims no point (the
/// engine trims the whole output after the sum); returns how many points it covers.
fn resolve_master(
    l: &LevelToml,
    who: &str,
    dst: usize,
    specs: &[LevelSpec],
    points: &[Point],
) -> Result<usize> {
    if !l.sources.is_empty() {
        bail!(
            "{who}: a master takes no sources (it trims every point into '{}')",
            l.dst
        );
    }
    if let Some(other) = specs.iter().find(|s| s.master && s.dst == dst) {
        bail!("{who}: '{}' already has a master ('{}')", l.dst, other.name);
    }
    let n = points.iter().filter(|p| p.dst == dst).count();
    if n == 0 {
        bail!("{who}: no point into '{}'", l.dst);
    }
    Ok(n)
}

/// A source slider: claim every point from its sources into `dst` (`Point::level = slot`).
fn claim_sources(
    l: &LevelToml,
    who: &str,
    (slot, dst): (usize, usize),
    (participants, index): (&[Participant], &HashMap<String, usize>),
    specs: &[LevelSpec],
    points: &mut [Point],
) -> Result<usize> {
    {
        if l.sources.is_empty() {
            bail!("{who}: needs at least one source");
        }
        let mut claimed = 0usize;
        for s in &l.sources {
            let (name, ch) = parse_source(s).map_err(|e| anyhow!("{who}: {e}"))?;
            let src = *index
                .get(name)
                .ok_or_else(|| anyhow!("{who}: unknown source participant '{name}'"))?;
            if let Some(ch) = ch {
                let n = participants[src].in_channels;
                if ch < 1 || ch > n {
                    bail!("{who}: source '{s}' channel {ch} out of range 1..={n}");
                }
            }
            let mut hits = 0usize;
            for p in points
                .iter_mut()
                .filter(|p| p.src == src && p.dst == dst && ch.is_none_or(|c| p.in_ch == c))
            {
                if let Some(other) = p.level {
                    let other = specs
                        .get(other)
                        .map_or(l.name.as_str(), |o: &LevelSpec| o.name.as_str());
                    bail!(
                        "{who}: point {}:{} -> {}:{} is already trimmed by level '{other}'",
                        participants[p.src].name,
                        p.in_ch,
                        l.dst,
                        p.out_ch
                    );
                }
                p.level = Some(slot);
                hits += 1;
            }
            if hits == 0 {
                bail!("{who}: source '{s}' has no point into '{}'", l.dst);
            }
            claimed += hits;
        }
        Ok(claimed)
    }
}

impl Levels {
    /// The real-time read: slider `i`'s linear factor (1.0 at 0 dB, 0.0 muted). One relaxed load.
    #[inline]
    pub fn linear(&self, i: usize) -> f32 {
        self.values
            .get(i)
            .map_or(1.0, |v| f32::from_bits(v.linear.load(Ordering::Relaxed)))
    }

    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }

    /// The alive pip's switch (intercom#36).
    pub fn pip(&self) -> &PipSwitch {
        &self.pip
    }

    /// The headset test tone's slot (intercom#53).
    pub fn test_tone(&self) -> &TestTone {
        &self.tone
    }

    /// Record how many listener legs get the pip (`Matrix::from_toml`, before the matrix is
    /// shared).
    pub fn set_pip_legs(&mut self, legs: usize) {
        self.pip.set_legs(legs);
    }

    /// Turn the pip on or off; returns the value before. The caller holds [`Levels::writer`] when
    /// it also saves the file.
    pub fn set_pip(&self, on: bool) -> bool {
        self.pip.set(on)
    }

    pub fn len(&self) -> usize {
        self.specs.len()
    }

    pub fn specs(&self) -> &[LevelSpec] {
        &self.specs
    }

    /// The slider's index by name.
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.specs.iter().position(|s| s.name == name)
    }

    /// Take the writer lock that orders changes and their file writes (poison is recovered: the
    /// values are atomics, a panicked holder cannot leave them half-written).
    pub fn writer(&self) -> MutexGuard<'_, ()> {
        self.writer.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn store(&self, i: usize, db: f32, muted: bool) {
        let v = &self.values[i];
        v.setting.store(pack(db, muted), Ordering::Relaxed);
        let lin = if muted { 0.0 } else { gain_linear(db) };
        v.linear.store(lin.to_bits(), Ordering::Relaxed);
    }

    fn current(&self, i: usize) -> (f32, bool) {
        unpack(self.values[i].setting.load(Ordering::Relaxed))
    }

    /// Set slider `i`. Refuses a value that is not finite or lies outside the slider's range. The
    /// caller holds [`Levels::writer`] when it also saves the file.
    pub fn set(&self, i: usize, db: f32, muted: bool) -> Result<LevelChange> {
        self.check(i, db)?;
        let (old_db, old_muted) = self.current(i);
        self.store(i, db, muted);
        Ok(LevelChange {
            old_db,
            old_muted,
            db,
            muted,
        })
    }

    /// Would [`Levels::set`] take `db` for slider `i`? (Not finite or outside the range: no.)
    /// `PUT /api/config` checks every slider before it sets any (intercom#69).
    pub fn check(&self, i: usize, db: f32) -> Result<()> {
        let spec = self
            .specs
            .get(i)
            .ok_or_else(|| anyhow!("no level slot {i}"))?;
        if !db.is_finite() || db < spec.min_db || db > spec.max_db {
            bail!(
                "level '{}': {db} dB is outside {} .. {} dB",
                spec.name,
                spec.min_db,
                spec.max_db
            );
        }
        Ok(())
    }

    /// Every slider's current value.
    pub fn states(&self) -> Vec<LevelState> {
        self.specs
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let (db, muted) = self.current(i);
                LevelState {
                    name: s.name.clone(),
                    label: s.label.clone(),
                    dst: s.dst_name.clone(),
                    sources: s.sources.clone(),
                    db,
                    muted,
                    min_db: s.min_db,
                    max_db: s.max_db,
                    points: s.points,
                    master: s.master,
                }
            })
            .collect()
    }

    /// One info line per slider: what it trims (the load log).
    pub fn log_resolved(&self) {
        for s in self.specs.iter() {
            tracing::info!(
                level = %s.name,
                label = %s.label,
                dst = %s.dst_name,
                sources = ?s.sources,
                points = s.points,
                min_db = s.min_db,
                max_db = s.max_db,
                "level slider resolved"
            );
        }
    }

    /// Apply a stored state file's text: known names take their value clamped into the slider's
    /// range; a slider the file does not name takes its `from` slider's stored value (the #34
    /// groups -> the #38 per-source sliders), clamped the same way; names that are neither a
    /// slider nor any slider's `from` are reported. A text that does not parse changes nothing.
    pub fn apply_stored(&self, text: &str) -> Result<StoredReport> {
        let stored: StoredFile = toml::from_str(text).context("parse the levels state file")?;
        let mut report = StoredReport::default();
        if let Some(pip) = &stored.pip {
            self.pip.set(pip.enabled);
            report.pip = Some(pip.enabled);
        }
        let take = |i: usize, v: &StoredLevel, report: &mut StoredReport| {
            let spec = &self.specs[i];
            let raw = v.db as f32;
            let db = if raw.is_finite() { raw } else { 0.0 };
            let clamped = db.clamp(spec.min_db, spec.max_db);
            if clamped != raw {
                report.clamped.push(spec.name.clone());
            }
            self.store(i, clamped, v.muted);
            report.taken.push((spec.name.clone(), clamped, v.muted));
        };
        for (name, v) in &stored.levels {
            match self.index_of(name) {
                Some(i) => take(i, v, &mut report),
                None if self.specs.iter().any(|s| s.from.as_deref() == Some(name)) => {}
                None => report.unknown.push(name.clone()),
            }
        }
        for (i, spec) in self.specs.iter().enumerate() {
            if stored.levels.contains_key(&spec.name) {
                continue;
            }
            let Some((from, v)) = spec
                .from
                .as_ref()
                .and_then(|f| stored.levels.get(f).map(|v| (f, v)))
            else {
                continue;
            };
            take(i, v, &mut report);
            report.migrated.push((spec.name.clone(), from.clone()));
        }
        Ok(report)
    }

    /// Per participant id (`participants` long), the master slider trimming that output, if any.
    /// Built once (the engine's constructor), never on the real-time thread.
    pub fn master_of(&self, participants: usize) -> Vec<Option<usize>> {
        let mut out = vec![None; participants];
        for (i, s) in self.specs.iter().enumerate() {
            if s.master {
                if let Some(slot) = out.get_mut(s.dst) {
                    *slot = Some(i);
                }
            }
        }
        out
    }

    /// Read the state file at start. A missing file keeps every slider at 0 dB; an unreadable or
    /// broken one is logged and ignored. Never fatal.
    pub fn load_file(&self, path: &Path) {
        if self.is_empty() {
            return;
        }
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!(path = %path.display(), "levels: no state file yet, every slider at 0 dB");
                return;
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "levels: state file unreadable, every slider at 0 dB");
                return;
            }
        };
        match self.apply_stored(&text) {
            Ok(r) => {
                for (name, db, muted) in &r.taken {
                    tracing::info!(level = %name, db, muted, "levels: stored value taken");
                }
                for name in &r.clamped {
                    tracing::warn!(level = %name, "levels: stored value outside the slider's range, clamped");
                }
                for (name, from) in &r.migrated {
                    tracing::info!(level = %name, from = %from, "levels: no stored value of its own, started at its old slider's value (intercom#38)");
                }
                if let Some(on) = r.pip {
                    tracing::info!(
                        enabled = on,
                        "levels: stored alive pip switch taken (intercom#36)"
                    );
                }
                if !r.unknown.is_empty() {
                    tracing::warn!(names = ?r.unknown, path = %path.display(), "levels: the state file names sliders this config has not (and no slider takes over), ignored");
                }
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %format!("{e:#}"), "levels: state file ignored, every slider at 0 dB");
            }
        }
    }

    /// The state file's text for the current values.
    pub fn render_stored(&self) -> Result<String> {
        let mut levels = BTreeMap::new();
        for (i, s) in self.specs.iter().enumerate() {
            let (db, muted) = self.current(i);
            // The f32's shortest decimal (`-7.3`, not toml's f64 widening `-7.300000190734863`);
            // it parses back to the same f32.
            let db: f64 = format!("{db}").parse().unwrap_or(0.0);
            levels.insert(s.name.clone(), StoredLevel { db, muted });
        }
        let pip = Some(StoredPip {
            enabled: self.pip.is_on(),
        });
        let body =
            toml::to_string(&StoredFile { levels, pip }).context("render the levels state")?;
        Ok(format!(
            "# intercom-hub level sliders (intercom#34) and the alive pip (intercom#36); written by the hub on every change.\n{body}"
        ))
    }

    /// After a change (the caller holds [`Levels::writer`]): write the state file; a failure is
    /// a warn naming the path and `false` (the value holds until the hub restarts). The one save
    /// path of every control: the loopback sliders and pip, and `PUT /api/config` (intercom#69).
    pub fn save_after_change(&self, path: &Path) -> bool {
        match self.save_file(path) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "levels: the state file write failed; the change holds until the hub restarts");
                false
            }
        }
    }

    /// Write the state file atomically: a temp file beside it, fsync, rename over it, fsync the
    /// directory.
    pub fn save_file(&self, path: &Path) -> std::io::Result<()> {
        let text = self
            .render_stored()
            .map_err(|e| std::io::Error::other(format!("{e:#}")))?;
        write_atomic(path, &text)
    }
}

/// What a stored file did at load.
#[derive(Debug, Default, PartialEq)]
pub struct StoredReport {
    pub taken: Vec<(String, f32, bool)>,
    pub clamped: Vec<String>,
    pub unknown: Vec<String>,
    /// (slider, the old name it took its value from) — intercom#38.
    pub migrated: Vec<(String, String)>,
    /// The stored alive pip switch, when the file has one (intercom#36).
    pub pip: Option<bool>,
}

/// `[pip] enabled = ..` (intercom#36). An older hub ignores the table.
#[derive(Debug, Serialize, Deserialize)]
struct StoredPip {
    enabled: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredLevel {
    db: f64,
    #[serde(default)]
    muted: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredFile {
    #[serde(default)]
    levels: BTreeMap<String, StoredLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pip: Option<StoredPip>,
}

/// Write `text` to `path` so a reader sees the old file or the new one, never half of one.
pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other(format!("{} has no file name", path.display())))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    // The rename itself survives a power cut only once the directory is on disk.
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    std::fs::File::open(dir)?.sync_all()
}

/// Whether a request's `Host` (or HTTP/2 authority) names the loopback itself: `127.0.0.1`,
/// `localhost` or `[::1]`, any port. The control listener refuses every other name, so a web page
/// that re-binds its own DNS name to 127.0.0.1 (DNS rebinding) never reaches the sliders.
pub fn is_loopback_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((inner, tail)) if tail.is_empty() || tail.starts_with(':') => inner,
            _ => return false,
        }
    } else {
        match host.rsplit_once(':') {
            Some((n, port)) if port.bytes().all(|b| b.is_ascii_digit()) => n,
            Some(_) => return false,
            None => host,
        }
    };
    matches!(
        name.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

/// Check `[hub] control_bind` at load: a `host:port` on the loopback (the controls have no login).
pub fn check_control_bind(bind: &str) -> Result<std::net::SocketAddr> {
    let addr: std::net::SocketAddr = bind
        .parse()
        .map_err(|_| anyhow!("hub.control_bind '{bind}' is not host:port"))?;
    if !addr.ip().is_loopback() {
        bail!("hub.control_bind '{bind}' must be a loopback address (the level controls have no login)");
    }
    Ok(addr)
}
