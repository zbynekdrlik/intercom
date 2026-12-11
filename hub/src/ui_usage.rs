//! The web UI's usage log (intercom#75, the fleet rule airuleset#1450): which control of which page
//! is used, how often, on how many days, first and last. The pattern is songplayer's #256 (one
//! generic capture listener in the page, a POST to ingest, a GET summary); the design is issue 75
//! comment 7624798507.
//!
//! Everything here but [`local_day`] (which reads the box's time zone through `localtime_r`) is
//! pure (no I/O, no clock): the wire ([`UsageBatch`], [`parse_batch`]), the
//! local calendar ([`days_from_civil`], [`civil_from_days`]), the per-day aggregate
//! ([`Aggregate`]) and the summary ([`Summary`]). The thread that owns the files is
//! [`crate::ui_usage_store`], the routes [`crate::ui_usage_http`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Where a page sends its batches (POST, both listeners).
pub const INGEST_PATH: &str = "/api/ui-usage";

/// The summary (GET `?days=N`, the loopback control listener only).
pub const SUMMARY_PATH: &str = "/api/ui-usage/summary";

/// The largest POST body read (413 beyond). 200 events of the longest names are about 25 KiB.
pub const MAX_BODY_BYTES: usize = 32 * 1024;

/// At most this many events in one batch: the page sends a buffer that reaches it at once.
pub const MAX_EVENTS: usize = 200;

/// A control name is at most this many characters (ASCII only, see [`valid_control`]).
pub const MAX_CONTROL_CHARS: usize = 64;

/// How long the log is kept, in local calendar days: a yearly action still shows.
pub const RETENTION_DAYS: u32 = 400;

/// At most this many events of ONE page are stored for one local day; the rest of that page's day
/// is dropped and counted. Real use is hundreds a day. Per page, so a flood on the public phone
/// listener never takes the cutters' (`levels`, `tray`) quota. With [`MAX_EVENT_AGE_MS`] every
/// event lands on the day it arrives, so the public listener can make the box write at most this
/// many lines a day (about 1 MB of JSON lines).
pub const DAILY_EVENT_CAP: u64 = 10_000;

/// At most this many distinct (control, kind) keys of one page for one local day (the pages have
/// about 60 controls); an event that would add another is dropped and counted.
pub const DAILY_KEY_CAP: usize = 500;

/// An event older than this on arrival refuses its batch. A page sends what it recorded within
/// 10 s (or on hide), the tray at once; without this bound a client could backdate events into
/// every past day of the retention, around the daily cap and into the real history.
pub const MAX_EVENT_AGE_MS: i64 = 3_600_000;

/// The pages the phone listener (`:8790`) takes.
pub const PHONE_PAGES: &[&str] = &["phone"];

/// The pages the loopback control listener (`:8791`) takes: the cutters' level page and the tray's
/// own menu.
pub const CONTROL_PAGES: &[&str] = &["levels", "tray"];

/// The 400 text of a batch the hub does not take (fixed: never the body sent).
pub const BATCH_REFUSAL: &str = "a usage batch is {\"events\": [{\"ts_ms\", \"page\", \"control\", \
     \"kind\"}]}: 1 to 200 events, a page this listener serves, control at most 64 characters of \
     a-z 0-9 _ : < > - (empty only for kind page), kind click, change, submit or page, ts_ms within \
     the last hour";

/// The 400 text of a `days` that is not 1..=400 (fixed).
pub const DAYS_REFUSAL: &str = "days must be a whole number from 1 to 400";

/// What the user did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageKind {
    Click,
    Change,
    Submit,
    /// The page was shown (once per load, once it could be seen).
    Page,
}

impl UsageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::Change => "change",
            Self::Submit => "submit",
            Self::Page => "page",
        }
    }
}

/// One recorded use, as the page sends it and as one line of the store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageEvent {
    /// When, by the browser's clock (UTC unix ms), capped at the hub's clock on arrival.
    pub ts_ms: i64,
    pub page: String,
    /// The control (`cam3:slider`, `mic-toggle`, ...); empty for a [`UsageKind::Page`].
    pub control: String,
    pub kind: UsageKind,
}

/// One POST.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageBatch {
    pub events: Vec<UsageEvent>,
}

/// A control name the hub stores: at most [`MAX_CONTROL_CHARS`] of `a-z 0-9 _ : < > -`. The page
/// builds names from its own `data-role` / `data-name` hooks (a missing hook is `<tag>`), so a
/// valid name never needs more; a phone cannot put arbitrary text into the box's files.
pub fn valid_control(control: &str) -> bool {
    control.len() <= MAX_CONTROL_CHARS
        && control
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_:<>-".contains(&b))
}

/// One event's shape: its page one of `pages`, its control valid and empty exactly for a page
/// view.
fn event_ok(event: &UsageEvent, pages: &[&str]) -> bool {
    pages.contains(&event.page.as_str())
        && valid_control(&event.control)
        && (event.control.is_empty() == (event.kind == UsageKind::Page))
}

/// The hub's read of a POST body at `now_ms` on a listener serving `pages`, whatever its content
/// type (`navigator.sendBeacon` sends `text/plain`): the typed batch (serde skips an unknown field
/// without building a `Value`), 1..=[`MAX_EVENTS`] events, every one [`event_ok`], none older than
/// [`MAX_EVENT_AGE_MS`], each stamp capped at `now_ms` (a use cannot come after its arrival: a clock
/// running ahead would otherwise sit in every window). All or nothing.
pub fn parse_batch(body: &[u8], now_ms: i64, pages: &[&str]) -> Result<UsageBatch, &'static str> {
    let mut batch: UsageBatch = serde_json::from_slice(body).map_err(|_| BATCH_REFUSAL)?;
    let oldest = now_ms - MAX_EVENT_AGE_MS;
    if batch.events.is_empty() || batch.events.len() > MAX_EVENTS {
        return Err(BATCH_REFUSAL);
    }
    if batch
        .events
        .iter()
        .any(|e| !event_ok(e, pages) || e.ts_ms < oldest)
    {
        return Err(BATCH_REFUSAL);
    }
    for event in &mut batch.events {
        event.ts_ms = event.ts_ms.min(now_ms);
    }
    Ok(batch)
}

/// The summary's window: `days` (1..=[`RETENTION_DAYS`], default all of it).
pub fn parse_days(raw: Option<&str>) -> Result<u32, &'static str> {
    let Some(raw) = raw else {
        return Ok(RETENTION_DAYS);
    };
    match raw.parse::<u32>() {
        Ok(d) if (1..=RETENTION_DAYS).contains(&d) && raw.bytes().all(|b| b.is_ascii_digit()) => {
            Ok(d)
        }
        _ => Err(DAYS_REFUSAL),
    }
}

/// Days since 1970-01-01 of the civil date `y-m-d` (proleptic Gregorian; H. Hinnant's
/// `days_from_civil`).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date `(y, m, d)` of `days` since 1970-01-01 (the inverse of [`days_from_civil`]).
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// `YYYY-MM-DD` of a day number.
pub fn day_text(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The store's file of the month a day is in: `YYYY-MM.jsonl`.
pub fn month_file_name(day: i64) -> String {
    let (y, m, _) = civil_from_days(day);
    format!("{y:04}-{m:02}.jsonl")
}

/// The last day of the month a store file `YYYY-MM.jsonl` names; `None` for any other name.
pub fn month_file_last_day(name: &str) -> Option<i64> {
    let stem = name.strip_suffix(".jsonl")?;
    let (y, m) = stem.split_once('-')?;
    if y.len() != 4 || m.len() != 2 {
        return None;
    }
    let y: i64 = y.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    if !(1..=12).contains(&m) {
        return None;
    }
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    Some(days_from_civil(ny, nm, 1) - 1)
}

/// The retention pass a thread owes when the local day is `today` and its last pass ran on
/// `last`: the oldest day to keep, or `None` when the day did not change.
pub fn retention_due(today: i64, last: i64) -> Option<i64> {
    (today != last).then(|| oldest_kept_day(today))
}

/// The oldest local day kept on `today`.
pub fn oldest_kept_day(today: i64) -> i64 {
    today - i64::from(RETENTION_DAYS) + 1
}

/// A summary row's key: page, control, kind.
pub type UsageKey = (String, String, UsageKind);

/// One key's uses on one day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DayUse {
    count: u64,
    first_ms: i64,
    last_ms: i64,
}

/// One local day.
#[derive(Debug, Default)]
struct DayBucket {
    /// Per page: the events and the distinct keys stored (the daily caps are per page).
    pages: BTreeMap<String, (u64, usize)>,
    keys: BTreeMap<UsageKey, DayUse>,
}

/// What [`Aggregate::add`] did with an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    /// Counted; the store writes it.
    Stored,
    /// The day already holds [`DAILY_EVENT_CAP`] events of this page.
    DayFull,
    /// The day already holds [`DAILY_KEY_CAP`] keys of this page and this is a new one.
    TooManyKeys,
    /// Older than the retention on that day.
    TooOld,
}

/// The per-(key, local day) counts of every kept event: what the summary reads. Bounded by
/// [`RETENTION_DAYS`] x [`DAILY_KEY_CAP`] entries.
#[derive(Debug, Default)]
pub struct Aggregate {
    days: BTreeMap<i64, DayBucket>,
    /// The oldest day kept (set by [`Aggregate::prune`]); an older event is [`Added::TooOld`].
    oldest: Option<i64>,
}

impl Aggregate {
    /// Count `event`, which happened on local day `day`, within the daily caps.
    pub fn add(&mut self, event: &UsageEvent, day: i64) -> Added {
        if self.oldest.is_some_and(|o| day < o) {
            return Added::TooOld;
        }
        let bucket = self.days.entry(day).or_default();
        let (events, keys) = bucket.pages.get(&event.page).copied().unwrap_or((0, 0));
        if events >= DAILY_EVENT_CAP {
            return Added::DayFull;
        }
        let key = (event.page.clone(), event.control.clone(), event.kind);
        let new_key = match bucket.keys.entry(key) {
            std::collections::btree_map::Entry::Occupied(mut o) => {
                let u = o.get_mut();
                u.count += 1;
                u.first_ms = u.first_ms.min(event.ts_ms);
                u.last_ms = u.last_ms.max(event.ts_ms);
                false
            }
            std::collections::btree_map::Entry::Vacant(_) if keys >= DAILY_KEY_CAP => {
                return Added::TooManyKeys
            }
            std::collections::btree_map::Entry::Vacant(v) => {
                v.insert(DayUse {
                    count: 1,
                    first_ms: event.ts_ms,
                    last_ms: event.ts_ms,
                });
                true
            }
        };
        bucket.pages.insert(
            event.page.clone(),
            (events + 1, keys + usize::from(new_key)),
        );
        Added::Stored
    }

    /// Forget every day before `oldest` (the retention); later [`add`](Self::add)s of such a day
    /// are refused.
    pub fn prune(&mut self, oldest: i64) {
        self.days = self.days.split_off(&oldest);
        self.oldest = Some(oldest);
    }

    /// The days held (oldest first).
    pub fn days(&self) -> Vec<i64> {
        self.days.keys().copied().collect()
    }

    /// The summary rows of local days `from_day..=to_day`: per key the count, the days it was used
    /// on, the first and the last use. Most used first, then by page, control, kind.
    pub fn rows(&self, from_day: i64, to_day: i64) -> Vec<UsageRow> {
        let mut acc: BTreeMap<&UsageKey, UsageRow> = BTreeMap::new();
        for (_, bucket) in self.days.range(from_day..=to_day) {
            for (key, u) in &bucket.keys {
                let row = acc.entry(key).or_insert_with(|| UsageRow {
                    page: key.0.clone(),
                    control: key.1.clone(),
                    kind: key.2,
                    count: 0,
                    days_used: 0,
                    first_ms: u.first_ms,
                    last_ms: u.last_ms,
                });
                row.count += u.count;
                row.days_used += 1;
                row.first_ms = row.first_ms.min(u.first_ms);
                row.last_ms = row.last_ms.max(u.last_ms);
            }
        }
        let mut rows: Vec<UsageRow> = acc.into_values().collect();
        rows.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| (&a.page, &a.control, a.kind).cmp(&(&b.page, &b.control, b.kind)))
        });
        rows
    }
}

/// One row of the summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRow {
    pub page: String,
    pub control: String,
    pub kind: UsageKind,
    pub count: u64,
    /// Distinct local calendar days with a use.
    pub days_used: u64,
    pub first_ms: i64,
    pub last_ms: i64,
}

/// `GET /api/ui-usage/summary?days=N`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub now_ms: i64,
    /// The window: the last `days` local calendar days, today included.
    pub days: u32,
    /// Its first and last day (`YYYY-MM-DD`, the box's local calendar).
    pub from_day: String,
    pub to_day: String,
    /// The uses in the window (the rows' counts summed).
    pub events: u64,
    /// The store has read its files (false for the first moments after a start).
    pub loaded: bool,
    /// Since the hub started: events dropped by the daily caps, batches refused because the
    /// writer's queue was full, lines of the files that did not parse, failed file writes.
    pub dropped_events: u64,
    pub dropped_batches: u64,
    pub bad_lines: u64,
    pub write_errors: u64,
    pub rows: Vec<UsageRow>,
}

impl Summary {
    /// The summary of `aggregate` over the last `days` days ending on local day `today`.
    pub fn of(aggregate: &Aggregate, now_ms: i64, today: i64, days: u32) -> Summary {
        let from = today - i64::from(days) + 1;
        let rows = aggregate.rows(from, today);
        Summary {
            now_ms,
            days,
            from_day: day_text(from),
            to_day: day_text(today),
            events: rows.iter().map(|r| r.count).sum(),
            loaded: false,
            dropped_events: 0,
            dropped_batches: 0,
            bad_lines: 0,
            write_errors: 0,
            rows,
        }
    }
}

/// The box's local calendar day of a UTC unix ms (`localtime_r`: the box's time zone, as
/// songplayer's SQLite `localtime`). `None` when the C library cannot convert it.
pub fn local_day(ts_ms: i64) -> Option<i64> {
    let secs = ts_ms.div_euclid(1000) as libc::time_t;
    // SAFETY: `tm` is a plain C struct, zero is a valid value; `localtime_r` writes it and reads
    // only `secs`; both live for the call.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let out = unsafe { libc::localtime_r(&secs, &mut tm) };
    if out.is_null() {
        return None;
    }
    Some(days_from_civil(
        i64::from(tm.tm_year) + 1900,
        u32::try_from(tm.tm_mon + 1).ok()?,
        u32::try_from(tm.tm_mday).ok()?,
    ))
}
