//! The usage log's store (intercom#75): append-only JSON lines, one file per local month
//! (`<dir>/YYYY-MM.jsonl`, `<dir>` = `ui-usage/` beside `levels_file`, so the unit's
//! `StateDirectory`), owned by ONE `ui-usage` OS thread.
//!
//! - The HTTP handler validates a batch on the async task and hands it over with
//!   [`UsageStore::submit`] (a bounded `sync_channel`, `try_send`: a full queue refuses, never
//!   waits). Nothing here runs on the hub-mix thread or touches the audio path.
//! - The thread first replays the kept files into the in-memory [`Aggregate`] (a line that does not
//!   parse is skipped and counted), deletes the month files past the retention, then takes batches:
//!   each event is counted under the daily caps and the counted ones are appended, one line each,
//!   with one `write_all` per month file per batch. The aggregate's mutex is never held across file
//!   I/O. The retention is applied again when the local day changes.
//! - Usage is statistics: a directory that cannot be created or a failed write is a warning (once
//!   per transition) and the hub runs on.

use std::collections::BTreeMap;
use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::ui_usage::{
    local_day, month_file_last_day, month_file_name, oldest_kept_day, retention_due, Added,
    Aggregate, Summary, UsageBatch, UsageEvent,
};

/// Batches waiting for the thread at most (a full queue refuses the next one with 503).
pub const QUEUE_BATCHES: usize = 64;

/// How often the idle thread looks whether the local day changed (the retention).
const IDLE_CHECK: Duration = Duration::from_secs(60);

/// The store's directory for a hub whose state file is `levels_file`: `ui-usage/` beside it.
pub fn store_dir(levels_file: &Path) -> PathBuf {
    match levels_file.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.join("ui-usage"),
        _ => PathBuf::from("ui-usage"),
    }
}

/// The hub's store, beside `levels_file`; `None` (one error line, the hub runs on without the log)
/// when its thread cannot be spawned.
pub fn start_beside(levels_file: &Path) -> Option<UsageStore> {
    let dir = store_dir(levels_file);
    match UsageStore::start(dir.clone()) {
        Ok(store) => Some(store),
        Err(e) => {
            tracing::error!(dir = %dir.display(), error = %e, "ui usage: the log thread did not start, no usage is recorded");
            None
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// What the thread and the summary share.
#[derive(Debug, Default)]
struct Shared {
    aggregate: Mutex<Aggregate>,
    loaded: AtomicBool,
    dropped_events: AtomicU64,
    dropped_batches: AtomicU64,
    bad_lines: AtomicU64,
    write_errors: AtomicU64,
}

impl Shared {
    fn aggregate(&self) -> MutexGuard<'_, Aggregate> {
        // A poisoned lock only means a panic elsewhere mid-update; the counts are still usable.
        self.aggregate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The handle the routes hold (cheap to clone).
#[derive(Debug, Clone)]
pub struct UsageStore {
    tx: SyncSender<UsageBatch>,
    shared: Arc<Shared>,
}

/// [`UsageStore::submit`] refused the batch: the thread's queue is full (or the thread is gone).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueFull;

impl UsageStore {
    /// Start the `ui-usage` thread on `dir`. A thread that cannot be spawned is an error (the hub
    /// then runs without the log; `main` logs it).
    pub fn start(dir: PathBuf) -> std::io::Result<UsageStore> {
        let (tx, rx) = sync_channel(QUEUE_BATCHES);
        let shared = Arc::new(Shared::default());
        let thread_shared = shared.clone();
        std::thread::Builder::new()
            .name("ui-usage".into())
            .spawn(move || run(&dir, &rx, &thread_shared))?;
        Ok(UsageStore { tx, shared })
    }

    /// Hand a validated batch to the thread; never waits.
    pub fn submit(&self, batch: UsageBatch) -> Result<(), QueueFull> {
        match self.tx.try_send(batch) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.shared.dropped_batches.fetch_add(1, Ordering::Relaxed);
                Err(QueueFull)
            }
        }
    }

    /// The summary of the last `days` local days, now.
    pub fn summary(&self, days: u32) -> Summary {
        let now = now_ms();
        let today = local_day(now).unwrap_or_else(|| now.div_euclid(86_400_000));
        let mut s = Summary::of(&self.shared.aggregate(), now, today, days);
        s.loaded = self.shared.loaded.load(Ordering::Relaxed);
        s.dropped_events = self.shared.dropped_events.load(Ordering::Relaxed);
        s.dropped_batches = self.shared.dropped_batches.load(Ordering::Relaxed);
        s.bad_lines = self.shared.bad_lines.load(Ordering::Relaxed);
        s.write_errors = self.shared.write_errors.load(Ordering::Relaxed);
        s
    }

    /// Whether the thread has read its files (tests wait for it).
    pub fn loaded(&self) -> bool {
        self.shared.loaded.load(Ordering::Relaxed)
    }
}

/// The thread's body.
fn run(dir: &Path, rx: &Receiver<UsageBatch>, shared: &Shared) {
    let mut writer = Writer::new(dir);
    let today = local_day(now_ms()).unwrap_or(0);
    let mut pruned_on = today;
    // Replayed into a local aggregate, swapped in at once: a summary never waits on the files.
    let mut loaded = Aggregate::default();
    loaded.prune(oldest_kept_day(today));
    replay(dir, &mut loaded, shared);
    *shared.aggregate() = loaded;
    delete_old_files(dir, oldest_kept_day(today));
    shared.loaded.store(true, Ordering::Relaxed);
    tracing::info!(
        dir = %dir.display(),
        days = shared.aggregate().days().len(),
        bad_lines = shared.bad_lines.load(Ordering::Relaxed),
        "ui usage: the log is read and recording"
    );
    loop {
        let batch = match rx.recv_timeout(IDLE_CHECK) {
            Ok(b) => Some(b),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let today = local_day(now_ms()).unwrap_or(pruned_on);
        if let Some(oldest) = retention_due(today, pruned_on) {
            pruned_on = today;
            shared.aggregate().prune(oldest);
            delete_old_files(dir, oldest);
        }
        if let Some(batch) = batch {
            record(&batch, shared, &mut writer);
        }
    }
}

/// Count a batch and append what was counted.
fn record(batch: &UsageBatch, shared: &Shared, writer: &mut Writer) {
    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    let mut dropped = 0u64;
    {
        let mut agg = shared.aggregate();
        for event in &batch.events {
            let Some(day) = local_day(event.ts_ms) else {
                dropped += 1;
                continue;
            };
            match agg.add(event, day) {
                Added::Stored => {
                    let Ok(line) = serde_json::to_string(event) else {
                        continue;
                    };
                    let text = lines.entry(month_file_name(day)).or_default();
                    text.push_str(&line);
                    text.push('\n');
                }
                Added::DayFull | Added::TooManyKeys | Added::TooOld => dropped += 1,
            }
        }
    }
    if dropped > 0 {
        let before = shared.dropped_events.fetch_add(dropped, Ordering::Relaxed);
        if before == 0 {
            tracing::warn!(
                dropped,
                "ui usage: events dropped by the daily caps (counted in the summary's dropped_events)"
            );
        } else {
            tracing::debug!(dropped, "ui usage: events dropped by the daily caps");
        }
    }
    for (file, text) in lines {
        if writer.append(&file, &text) {
            continue;
        }
        shared.write_errors.fetch_add(1, Ordering::Relaxed);
    }
}

/// Appends to the month files; logs a failure once per transition.
struct Writer {
    dir: PathBuf,
    failing: bool,
}

impl Writer {
    fn new(dir: &Path) -> Self {
        Writer {
            dir: dir.to_path_buf(),
            failing: false,
        }
    }

    /// Append `text` to `file`; whether it was written.
    fn append(&mut self, file: &str, text: &str) -> bool {
        let path = self.dir.join(file);
        let result = std::fs::create_dir_all(&self.dir).and_then(|()| {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            f.write_all(text.as_bytes())
        });
        match result {
            Ok(()) => {
                if self.failing {
                    self.failing = false;
                    tracing::info!(path = %path.display(), "ui usage: the log is written again");
                }
                true
            }
            Err(e) => {
                if !self.failing {
                    self.failing = true;
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "ui usage: the log cannot be written (the hub runs on; counted in write_errors)"
                    );
                }
                false
            }
        }
    }
}

/// The month files of `dir` with the last day each covers, oldest first.
fn month_files(dir: &Path) -> Vec<(PathBuf, i64)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(PathBuf, i64)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            Some((e.path(), month_file_last_day(&name)?))
        })
        .collect();
    files.sort_by_key(|(_, last)| *last);
    files
}

/// Read every kept month file into `agg` (a line that does not parse counts in `bad_lines`).
fn replay(dir: &Path, agg: &mut Aggregate, shared: &Shared) {
    if !dir.exists() {
        return;
    }
    for (path, _) in month_files(dir) {
        let file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "ui usage: a log file cannot be read");
                continue;
            }
        };
        for line in std::io::BufReader::new(file).lines() {
            let parsed = line
                .ok()
                .and_then(|l| serde_json::from_str::<UsageEvent>(&l).ok())
                .and_then(|e| local_day(e.ts_ms).map(|d| (e, d)));
            match parsed {
                Some((event, day)) => {
                    agg.add(&event, day);
                }
                None => {
                    shared.bad_lines.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
}

/// Delete the month files whose last day is before `oldest`.
fn delete_old_files(dir: &Path, oldest: i64) {
    for (path, last) in month_files(dir) {
        if last >= oldest {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {
                tracing::info!(path = %path.display(), "ui usage: a month past the retention deleted")
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "ui usage: an old month file cannot be deleted")
            }
        }
    }
}
