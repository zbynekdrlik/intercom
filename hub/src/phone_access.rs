//! Which phones may join the intercom (intercom#115, owner 23.12.2026: the cutter approves a new
//! cameraman; an approval ends after a year without a login).
//!
//! A phone is its browser's key: 32 random bytes the hub hands out in an `HttpOnly` cookie
//! ([`COOKIE`]); the hub keeps only the key's SHA-256. Not `localStorage`: Safari deletes
//! script-written storage after 7 days without a visit, a cookie the server set stays.
//!
//! The rules live here, without HTTP: [`PhoneAccess::ask`] (the page, every 2 s while it waits),
//! [`PhoneAccess::may_join`] / [`PhoneAccess::login`] (the offer route), [`PhoneAccess::decide`] /
//! [`PhoneAccess::remove`] / [`PhoneAccess::view`] (the cutter: the tray's window and the level
//! page). Every call takes the time, so the tests need no clock.
//!
//! One approval counts at every venue: a listed phone gets a voucher from its hub
//! ([`PhoneAccess::issue_voucher`]), the other venue's hub has it confirmed there
//! ([`PhoneAccess::redeem_voucher`]) and lists the phone itself ([`PhoneAccess::admit`]). The
//! requests are in [`crate::phone_voucher_http`].
//!
//! The clock can be wrong (a box that starts before NTP): nothing is deleted for its age, an age is
//! only judged, and a stored login never moves back. The list is `phones.json` beside
//! `levels_file`. A change happens in memory under a short lock and returns a [`Save`]; writing
//! that syncs the disk, so it goes to a blocking thread, and a join never waits for it. A hub without a `[phone_access]` table has no `PhoneAccess` and lets every phone in.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::levels::write_atomic;
use crate::ui_usage::{civil_from_days, days_from_civil};
use crate::webrtc_signal::{clean_display, PhoneId, DEFAULT_DISPLAY};

/// The cookie holding a browser's key.
pub const COOKIE: &str = "interkom_device";
/// The cookie's life, renewed at each visit: 400 days, the most a browser keeps one.
pub const COOKIE_MAX_AGE_S: i64 = 400 * DAY_S;
const DAY_S: i64 = 86_400;
/// An approval ends this long after the phone's last login (the owner's year).
pub const APPROVAL_S: i64 = 365 * DAY_S;
/// A question goes when its phone has not asked for this long (it may only be locked).
pub const WAITING_S: i64 = 600;
/// How long a refused phone cannot ask again.
pub const REFUSED_S: i64 = 600;
/// Questions open at once, in all and from one client address.
pub const MAX_WAITING: usize = 5;
pub const MAX_WAITING_PER_CLIENT: usize = 2;
/// Of those, open to phones from the internet: the rest stay free for the venue's own network.
pub const MAX_WAITING_REMOTE: usize = 3;
/// New questions from the internet per [`WAITING_S`], in all.
pub const MAX_REMOTE_QUESTIONS: usize = 20;
/// Phones one address may put on the list in the learning days.
pub const MAX_LEARNED_PER_CLIENT: usize = 20;
/// Refusals of one client address after which its new phones cannot ask either.
pub const MAX_REFUSED_PER_CLIENT: usize = 5;
/// The most phones on the list; past it a yes takes the place of the longest unused one.
pub const MAX_PHONES: usize = 500;
/// Phones that wait for room, in all and per address: strangers do not inflate the number.
const MAX_QUEUED: usize = 20;
const MAX_QUEUED_PER_CLIENT: usize = 5;
/// How far back a clock may step without forgetting a question.
const CLOCK_SLACK_S: i64 = 5;
/// The clock must say this long that the learning days are over before that is final.
pub const LEARNED_AFTER_S: i64 = 3600;
/// The sessions remembered per phone (tabs, a reconnect beside the old one); the oldest over it
/// is ended.
const MAX_SESSIONS: usize = 8;
/// How long a voucher for another venue's hub can be redeemed.
pub const VOUCHER_S: i64 = 60;
/// Vouchers open at once, one per phone.
pub const MAX_VOUCHERS: usize = 50;
/// A login of a listed phone is written to the disk at most this often.
const LOGIN_WRITE_S: i64 = 3600;

/// The `[phone_access]` table.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneAccessConfig {
    /// `YYYY-MM-DD`: before this day (UTC) every phone that connects is approved by itself, so
    /// the crew is on the list before the hub starts to ask. Absent = the hub asks at once.
    #[serde(default)]
    pub learn_until: Option<String>,
    /// The other venues' hubs, as the origin their phones open (`https://<host>`): a phone approved
    /// there is let in here, and one approved here gets a voucher for them.
    #[serde(default)]
    pub other_hubs: Vec<String>,
}

impl PhoneAccessConfig {
    /// `Err` unless every one of `other_hubs` is an origin as a browser writes it, on https (plain
    /// http only on this machine: the tests' hubs).
    pub fn check_other_hubs(&self) -> Result<(), String> {
        for (i, text) in self.other_hubs.iter().enumerate() {
            let url = reqwest::Url::parse(text)
                .ok()
                .filter(|u| u.origin().ascii_serialization() == *text);
            let encrypted = |u: &reqwest::Url| {
                let host = u.host_str().unwrap_or_default();
                let here = host == "127.0.0.1" || host.ends_with(".localhost");
                u.scheme() == "https" || (u.scheme() == "http" && here)
            };
            if !url.is_some_and(|u| encrypted(&u)) {
                return Err(format!(
                    "[phone_access] other_hubs: {text:?} is not an origin https://<host>"
                ));
            }
            if self.other_hubs[..i].contains(text) {
                return Err(format!(
                    "[phone_access] other_hubs: {text:?} is there twice"
                ));
            }
        }
        Ok(())
    }

    /// `learn_until` in unix seconds; `Err` for anything but a real date.
    pub fn learn_until_s(&self) -> Result<Option<i64>, String> {
        let Some(text) = &self.learn_until else {
            return Ok(None);
        };
        let bad = || format!("[phone_access] learn_until = {text:?} is not a date YYYY-MM-DD");
        let parts: Vec<&str> = text.split('-').collect();
        let [y, m, d] = parts[..] else {
            return Err(bad());
        };
        if (y.len(), m.len(), d.len()) != (4, 2, 2) {
            return Err(bad());
        }
        let y: i64 = y.parse().map_err(|_| bad())?;
        let (m, d): (u32, u32) = (m.parse().map_err(|_| bad())?, d.parse().map_err(|_| bad())?);
        if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
            return Err(bad());
        }
        let days = days_from_civil(y, m, d);
        if civil_from_days(days) != (y, m, d) {
            return Err(bad());
        }
        Ok(Some(days * DAY_S))
    }
}

/// 32 random bytes in hex, from the kernel's random source.
fn random_hex() -> std::io::Result<String> {
    Ok(format!("{}{}", PhoneId::random()?, PhoneId::random()?))
}

fn is_hex(text: &str, len: usize) -> bool {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    text.len() == len && text.bytes().all(hex)
}

/// A one-time word for another venue's hub that this phone is approved here.
#[derive(Clone, PartialEq, Eq)]
pub struct Voucher(String);

/// Never the voucher itself in a log.
impl std::fmt::Debug for Voucher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Voucher(..)")
    }
}

impl Voucher {
    pub fn parse(text: &str) -> Option<Self> {
        is_hex(text, 64).then(|| Voucher(text.to_string()))
    }

    /// The text to hand over.
    pub fn code(&self) -> &str {
        &self.0
    }
}

/// What the hub that issued a voucher says about its phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vouched {
    /// The phone's id on that hub's list ([`id_of`]).
    pub id: String,
    pub name: String,
}

/// A browser's key.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceKey(String);

/// Never the key itself in a log.
impl std::fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DeviceKey({})", &self.hash()[..8])
    }
}

impl DeviceKey {
    /// A new key from the kernel's random source.
    pub fn random() -> std::io::Result<Self> {
        random_hex().map(DeviceKey)
    }

    /// The key in a `Cookie` header, when it has a well-formed one.
    pub fn from_cookies(header: Option<&str>) -> Option<Self> {
        header?.split(';').find_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            (name == COOKIE && is_hex(value, 64)).then(|| DeviceKey(value.to_string()))
        })
    }

    /// The `Set-Cookie` value. `secure` on an https page; plain http would drop such a cookie.
    pub fn set_cookie(&self, secure: bool) -> String {
        format!(
            "{COOKIE}={}; Path=/; Max-Age={COOKIE_MAX_AGE_S}; HttpOnly; SameSite=Lax{}",
            self.0,
            if secure { "; Secure" } else { "" }
        )
    }

    fn hash(&self) -> String {
        Sha256::digest(self.0.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// The public id of a phone on the list: the start of its key's hash. It names the phone to the
/// cutter's side and opens nothing.
fn id_of(hash: &str) -> String {
    hash[..16].to_string()
}

/// Whether `client` (the offer route's rate-limit key) is on the venue's own network.
fn is_local(client: &str) -> bool {
    match client.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        Ok(std::net::IpAddr::V6(ip)) => ip.is_loopback(),
        Err(_) => false,
    }
}

/// What the page is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    /// Join.
    Approved,
    /// The cutter was asked (or will be, once there is room).
    Waiting,
    /// The cutter said no; ask again later.
    Denied,
    /// Nobody is asked about a phone without a name.
    Name,
    /// The browser sent no key: it just got one, and the cutter is asked when it sends it back.
    New,
}

/// A phone on the list, as `phones.json` keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Phone {
    key_sha256: String,
    pub name: String,
    /// Unix seconds.
    pub approved_s: i64,
    pub last_login_s: i64,
    /// `<origin> <id>` of the phone on the list of the hub whose approval let it in; `None` =
    /// approved here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    via: Option<String>,
}

impl Phone {
    /// Within its year (a login after `now` = the clock went back, not an old phone).
    fn valid(&self, now: i64) -> bool {
        now - self.last_login_s <= APPROVAL_S
    }
}

impl Phone {
    /// Take a new name; a phone that lost its own (Safari clears `localStorage`) keeps the one
    /// the cutter knows. `true` = it changed.
    fn rename(&mut self, name: &str) -> bool {
        if name.is_empty() || name == DEFAULT_DISPLAY || name == self.name {
            return false;
        }
        self.name = name.to_string();
        true
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Stored {
    phones: Vec<Phone>,
    /// Key hashes the cutter took off or refused, and the `via` of the ones taken off: never
    /// approved by the learning days or by another hub's approval again.
    #[serde(default)]
    removed: Vec<String>,
    /// The `learn_until` that is over: a clock set back does not open it again.
    #[serde(default)]
    learned_until_s: Option<i64>,
}

#[derive(Debug, Clone)]
struct Question {
    hash: String,
    name: String,
    client: String,
    asked_s: i64,
}

#[derive(Debug)]
struct OpenVoucher {
    voucher: Voucher,
    hash: String,
    issued_s: i64,
}

#[derive(Debug)]
struct Refusal {
    question: Question,
    until_s: i64,
}

/// Whether a session is still up ([`crate::webrtc_leg::WebrtcShared::connected_name`]).
pub type Live<'a> = &'a dyn Fn(&PhoneId) -> bool;

#[derive(Debug, Default)]
struct Inner {
    stored: Stored,
    /// Counts the changes: an older [`Save`] never replaces a newer file.
    version: u64,
    waiting: Vec<Question>,
    /// Phones that ask while there is no room.
    queued: Vec<Question>,
    refused: Vec<Refusal>,
    vouchers: Vec<OpenVoucher>,
    /// Since when the clock says that the learning days are over.
    over_since: Option<i64>,
    /// When the internet's questions were opened.
    remote_asked: Vec<i64>,
    /// Phones learned per address since the start.
    learned: HashMap<String, usize>,
    /// The sessions of each phone (by key hash): taking a phone off ends them.
    sessions: HashMap<String, Vec<PhoneId>>,
}

impl Inner {
    /// Forget what is only in memory and over (never an approval).
    fn tidy(&mut self, now: i64) {
        // Two requests around a second can come in the other order.
        let fresh = |t: i64| (-CLOCK_SLACK_S..=WAITING_S).contains(&(now - t));
        self.waiting.retain(|q| fresh(q.asked_s));
        self.queued
            .retain(|q| (-CLOCK_SLACK_S..=10).contains(&(now - q.asked_s)));
        self.remote_asked.retain(|t| fresh(*t));
        self.vouchers
            .retain(|v| (-CLOCK_SLACK_S..VOUCHER_S).contains(&(now - v.issued_s)));
        self.refused
            .retain(|r| (1..=REFUSED_S + CLOCK_SLACK_S).contains(&(r.until_s - now)));
    }

    fn approved(&self, hash: &str, now: i64) -> bool {
        self.stored
            .phones
            .iter()
            .any(|p| p.key_sha256 == hash && p.valid(now))
    }

    /// Whether the cutter took this phone off or refused it.
    fn turned_away(&self, hash: &str) -> bool {
        self.stored.removed.iter().any(|h| h == hash)
            || self.refused.iter().any(|r| r.question.hash == hash)
    }

    /// The phone `hash` when another hub may take its approval from here: valid now and given
    /// here. An approval that came from another hub is not passed on, or a phone taken off there
    /// would come back through this one.
    fn vouchable(&self, hash: &str, now: i64) -> Option<&Phone> {
        self.stored
            .phones
            .iter()
            .find(|p| p.key_sha256 == hash && p.valid(now) && p.via.is_none())
    }

    fn approve(&mut self, hash: String, name: String, via: Option<String>, now: i64) {
        self.stored.removed.retain(|h| *h != hash);
        self.stored.phones.retain(|p| p.key_sha256 != hash);
        while self.stored.phones.len() >= MAX_PHONES {
            let oldest = (0..self.stored.phones.len())
                .min_by_key(|&i| self.stored.phones[i].last_login_s)
                .unwrap_or_default();
            self.stored.phones.remove(oldest);
        }
        self.stored.phones.push(Phone {
            key_sha256: hash,
            name,
            approved_s: now,
            last_login_s: now,
            via,
        });
    }

    fn keep_out(&mut self, hash: String) {
        if !self.stored.removed.contains(&hash) {
            self.stored.removed.push(hash);
            let over = self.stored.removed.len().saturating_sub(MAX_PHONES);
            self.stored.removed.drain(..over);
        }
    }

    /// Remember `session`. Over the limit one that is not `live` any more is forgotten; when all
    /// are, the oldest is handed back for the caller to end.
    fn note_session(&mut self, hash: &str, session: PhoneId, live: Live) -> Option<PhoneId> {
        let s = self.sessions.entry(hash.to_string()).or_default();
        if s.len() >= MAX_SESSIONS {
            if let Some(i) = s.iter().position(|id| !live(id)) {
                s.remove(i);
            }
        }
        s.push(session);
        (s.len() > MAX_SESSIONS).then(|| s.remove(0))
    }

    fn save(&mut self) -> Save {
        self.version += 1;
        Save {
            version: self.version,
            stored: self.stored.clone(),
        }
    }
}

/// A changed list on its way to the disk ([`PhoneAccess::write`]).
#[derive(Debug)]
#[must_use = "the change is only in memory until it is written"]
pub struct Save {
    version: u64,
    stored: Stored,
}

/// One line of the cutter's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WaitingView {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhoneView {
    pub id: String,
    pub name: String,
    pub approved_s: i64,
    pub last_login_s: i64,
}

/// `GET /api/access`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccessView {
    /// The oldest question first.
    pub waiting: Vec<WaitingView>,
    /// How many more ask while there is no room.
    pub more: usize,
    /// Refused within [`REFUSED_S`]: a yes still takes the no back.
    pub refused: Vec<WaitingView>,
    /// The latest login first.
    pub phones: Vec<PhoneView>,
}

/// The list and its rules; clones share them.
#[derive(Debug, Clone)]
pub struct PhoneAccess {
    file: PathBuf,
    learn_until_s: Option<i64>,
    inner: Arc<Mutex<Inner>>,
    /// The version on the disk; `None` = never write (the old file could not be set aside).
    written: Arc<Mutex<Option<u64>>>,
}

impl PhoneAccess {
    /// The list kept in `phones.json` beside `levels_file`.
    pub fn beside(levels_file: &Path, learn_until_s: Option<i64>) -> Self {
        Self::load(levels_file.with_file_name("phones.json"), learn_until_s)
    }

    /// The list in `file`; none yet = empty. A file that cannot be read is set aside (`.broken`)
    /// and the list starts empty: the phones ask again, the hub runs. When even that fails the
    /// file is never written over.
    pub fn load(file: PathBuf, learn_until_s: Option<i64>) -> Self {
        let read = std::fs::read_to_string(&file)
            .and_then(|text| serde_json::from_str(&text).map_err(std::io::Error::other));
        let (stored, written) = match read {
            Ok(stored) => (stored, Some(0)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Stored::default(), Some(0)),
            Err(e) => {
                let kept = std::fs::rename(&file, file.with_extension("json.broken"));
                tracing::error!(file = %file.display(), error = %e, set_aside = kept.is_ok(),
                    "phone access: the list cannot be read, every phone asks the cutter again");
                (Stored::default(), kept.is_ok().then_some(0))
            }
        };
        tracing::info!(file = %file.display(), phones = stored.phones.len(), ?learn_until_s,
            "phone access: the cutter approves new phones");
        PhoneAccess {
            file,
            learn_until_s,
            inner: Arc::new(Mutex::new(Inner {
                stored,
                ..Inner::default()
            })),
            written: Arc::new(Mutex::new(written)),
        }
    }

    fn lock(&self, now: i64) -> MutexGuard<'_, Inner> {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.tidy(now);
        g
    }

    /// Whether the learning days run.
    fn learning_days(&self, inner: &Inner, now: i64) -> bool {
        let over = inner.stored.learned_until_s;
        self.learn_until_s
            .is_some_and(|until| now < until && over.is_none_or(|o| o < until))
    }

    /// The learning days, for a phone the cutter did not turn away and while there is room: a
    /// phone that could not be listed is a question for the cutter like any other.
    fn learning(&self, inner: &Inner, hash: &str, client: &str, now: i64) -> bool {
        self.learning_days(inner, now)
            && !inner.stored.removed.iter().any(|h| h == hash)
            && inner.learned.get(client).copied().unwrap_or_default() < MAX_LEARNED_PER_CLIENT
            && inner.stored.phones.len() < MAX_PHONES
    }

    /// Make the end of the learning days final once the clock has said so for
    /// [`LEARNED_AFTER_S`] (a clock that jumped ahead and was corrected ends nothing). The hub
    /// asks every minute.
    pub fn end_learning(&self, now: i64) -> Option<Save> {
        let until = self.learn_until_s?;
        let mut g = self.lock(now);
        if now < until {
            g.over_since = None;
            return None;
        }
        let since = *g.over_since.get_or_insert(now);
        if now - since < LEARNED_AFTER_S || g.stored.learned_until_s >= Some(until) {
            return None;
        }
        g.stored.learned_until_s = Some(until);
        tracing::info!("phone access: the learning days are over");
        Some(g.save())
    }

    fn version(&self) -> u64 {
        let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.version
    }

    /// Write a changed list (it syncs the disk: never on an async worker). A failure keeps the
    /// change in memory and is logged.
    pub fn write(&self, save: Save) {
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        let done = match *written {
            None => Err(std::io::Error::other(
                "the unreadable old list is in the way",
            )),
            // Older than the file, or a newer change is already on its way here.
            Some(v) if v >= save.version || self.version() > save.version => return,
            Some(_) => serde_json::to_string_pretty(&save.stored)
                .map_err(std::io::Error::other)
                .and_then(|text| write_atomic(&self.file, &text)),
        };
        match done {
            Ok(()) => *written = Some(save.version),
            Err(e) => tracing::error!(file = %self.file.display(), error = %e,
                "phone access: the list was not written, a restart forgets the last change"),
        }
    }

    /// The page asks whether this phone may join; a newcomer with a name becomes a question for
    /// the cutter. `name` empty = the phone has none yet.
    pub fn ask(&self, key: &DeviceKey, name: &str, client: &str, now: i64) -> Access {
        let hash = key.hash();
        let mut g = self.lock(now);
        if g.approved(&hash, now) || self.learning(&g, &hash, client, now) {
            return Access::Approved;
        }
        let refused = |r: &&Refusal| r.question.client == client;
        if g.refused.iter().any(|r| r.question.hash == hash)
            || g.refused.iter().filter(refused).count() >= MAX_REFUSED_PER_CLIENT
        {
            return Access::Denied;
        }
        if name.is_empty() {
            return Access::Name;
        }
        if let Some(q) = g.waiting.iter_mut().find(|q| q.hash == hash) {
            q.asked_s = now;
            q.name = name.to_string();
            return Access::Waiting;
        }
        let remote = !is_local(client);
        let mine = g.waiting.iter().filter(|q| q.client == client).count();
        let remotes = g.waiting.iter().filter(|q| !is_local(&q.client)).count();
        let room = g.waiting.len() < MAX_WAITING
            && mine < MAX_WAITING_PER_CLIENT
            && (!remote
                || (remotes < MAX_WAITING_REMOTE && g.remote_asked.len() < MAX_REMOTE_QUESTIONS));
        g.queued.retain(|q| q.hash != hash);
        let queued = g.queued.iter().filter(|q| q.client == client).count();
        let question = Question {
            hash: hash.clone(),
            name: name.to_string(),
            client: client.to_string(),
            asked_s: now,
        };
        if room {
            tracing::info!(phone = %id_of(&hash), name, client, "phone access: the cutter is asked");
            if remote {
                g.remote_asked.push(now);
            }
            g.waiting.push(question);
        } else if g.queued.len() < MAX_QUEUED && queued < MAX_QUEUED_PER_CLIENT {
            g.queued.push(question);
        }
        Access::Waiting
    }

    /// Whether an offer with this key from `client` is taken.
    pub fn may_join(&self, key: Option<&DeviceKey>, client: &str, now: i64) -> bool {
        // A browser without a key yet is a new phone: only the learning days take it.
        let hash = key.map(DeviceKey::hash).unwrap_or_default();
        let g = self.lock(now);
        g.approved(&hash, now) || self.learning(&g, &hash, client, now)
    }

    /// A phone's offer was answered: its year starts again. `Err` = the cutter took it off
    /// meanwhile, so the caller ends `session`. A phone met in the learning days is let in here
    /// and put on the list by [`Self::learn`] once it is connected.
    pub fn login(
        &self,
        key: &DeviceKey,
        name: &str,
        client: &str,
        session: PhoneId,
        live: Live,
        now: i64,
    ) -> Result<Login, TakenOff> {
        let hash = key.hash();
        let mut g = self.lock(now);
        if !g.approved(&hash, now) {
            return if self.learning(&g, &hash, client, now) {
                Ok(Login::ToLearn)
            } else {
                Err(TakenOff)
            };
        }
        let end = g.note_session(&hash, session, live);
        let changed = g
            .stored
            .phones
            .iter_mut()
            .filter(|p| p.key_sha256 == hash)
            .any(|p| {
                let due = (now - p.last_login_s).abs() >= LOGIN_WRITE_S;
                // Never back, unless it lies so far ahead that the clock was wrong then.
                let ahead = p.last_login_s - now > APPROVAL_S;
                p.last_login_s = if ahead { now } else { p.last_login_s.max(now) };
                p.rename(name) || due
            });
        let save = changed.then(|| g.save());
        Ok(Login::Known(Joined { save, end }))
    }

    /// The learning days: a connected phone goes on the list. `Err` = not any more (the cutter
    /// took it off, the days are over, no room): the caller ends `session`.
    pub fn learn(
        &self,
        key: &DeviceKey,
        name: &str,
        client: &str,
        session: PhoneId,
        live: Live,
        now: i64,
    ) -> Result<Joined, TakenOff> {
        let hash = key.hash();
        let mut g = self.lock(now);
        if g.approved(&hash, now) {
            let end = g.note_session(&hash, session, live);
            return Ok(Joined { save: None, end });
        }
        if !self.learning(&g, &hash, client, now) {
            tracing::warn!(phone = %id_of(&hash), name, client, "phone access: a phone not learned");
            return Err(TakenOff);
        }
        tracing::info!(phone = %id_of(&hash), name, client, "phone access: a phone learned");
        *g.learned.entry(client.to_string()).or_default() += 1;
        g.approve(hash.clone(), name.to_string(), None, now);
        let end = g.note_session(&hash, session, live);
        let save = Some(g.save());
        Ok(Joined { save, end })
    }

    /// The phone of `session` has a new name.
    pub fn rename(&self, session: PhoneId, name: &str, now: i64) -> Option<Save> {
        let mut g = self.lock(now);
        let hash = g
            .sessions
            .iter()
            .find(|(_, s)| s.contains(&session))
            .map(|(h, _)| h.clone())?;
        let p = g.stored.phones.iter_mut().find(|p| p.key_sha256 == hash)?;
        p.rename(name).then(|| g.save())
    }

    /// The cutter's answer, also to a phone he refused a moment ago; `None` when nobody with that
    /// id is there any more.
    pub fn decide(&self, id: &str, yes: bool, now: i64) -> Option<Save> {
        let mut g = self.lock(now);
        let q = if let Some(i) = g.waiting.iter().position(|q| id_of(&q.hash) == id) {
            g.waiting.remove(i)
        } else {
            let i = g
                .refused
                .iter()
                .position(|r| yes && id_of(&r.question.hash) == id)?;
            g.refused.remove(i).question
        };
        tracing::info!(phone = id, name = %q.name, yes, "phone access: the cutter answered");
        if yes {
            g.approve(q.hash, q.name, None, now);
        } else {
            g.keep_out(q.hash.clone());
            g.refused.push(Refusal {
                question: q,
                until_s: now + REFUSED_S,
            });
        }
        Some(g.save())
    }

    /// Take a phone off the list: its sessions, for the caller to end; `None` = not on it.
    pub fn remove(&self, id: &str, now: i64) -> Option<(Vec<PhoneId>, Save)> {
        let mut g = self.lock(now);
        let i = g
            .stored
            .phones
            .iter()
            .position(|p| id_of(&p.key_sha256) == id)?;
        let p = g.stored.phones.remove(i);
        tracing::info!(phone = id, name = %p.name, "phone access: the cutter took a phone off");
        let sessions = g.sessions.remove(&p.key_sha256).unwrap_or_default();
        g.keep_out(p.key_sha256);
        if let Some(via) = p.via {
            g.keep_out(via);
        }
        Some((sessions, g.save()))
    }

    /// A voucher for another venue's hub, for a phone whose approval here is valid now; it takes
    /// the place of the phone's last one. None in the learning days: they let every phone in, and
    /// that must not open the other venue too.
    pub fn issue_voucher(&self, key: &DeviceKey, now: i64) -> Option<Voucher> {
        let hash = key.hash();
        let mut g = self.lock(now);
        if self.learning_days(&g, now) {
            return None;
        }
        let name = g.vouchable(&hash, now)?.name.clone();
        g.vouchers.retain(|v| v.hash != hash);
        if g.vouchers.len() >= MAX_VOUCHERS {
            tracing::warn!("phone access: too many open vouchers, none given");
            return None;
        }
        let voucher = match random_hex() {
            Ok(code) => Voucher(code),
            Err(e) => {
                tracing::error!(error = %e, "phone access: no random voucher");
                return None;
            }
        };
        tracing::info!(phone = %id_of(&hash), %name, "phone access: a voucher for the other hub");
        g.vouchers.push(OpenVoucher {
            voucher: voucher.clone(),
            hash,
            issued_s: now,
        });
        Some(voucher)
    }

    /// The phone of a voucher, once; `None` = unknown, used, too old, or its approval ended
    /// meanwhile.
    pub fn redeem_voucher(&self, voucher: &Voucher, now: i64) -> Option<Vouched> {
        let mut g = self.lock(now);
        let i = g.vouchers.iter().position(|v| v.voucher == *voucher)?;
        let hash = g.vouchers.remove(i).hash;
        let name = g.vouchable(&hash, now)?.name.clone();
        Some(Vouched {
            id: id_of(&hash),
            name,
        })
    }

    /// Whether another hub's approval could let this phone in: it is not let in anyway, and the
    /// cutter here did not turn it away.
    pub fn may_bring(&self, key: Option<&DeviceKey>, client: &str, now: i64) -> bool {
        let hash = key.map(DeviceKey::hash).unwrap_or_default();
        let g = self.lock(now);
        !g.approved(&hash, now) && !self.learning(&g, &hash, client, now) && !g.turned_away(&hash)
    }

    /// The hub at `origin` confirmed this phone's voucher: it goes on the list. One approval there
    /// is one phone here, so an earlier one that came by the same goes off. `None` = the cutter
    /// here turned the phone away, or the list is full.
    pub fn admit(
        &self,
        key: &DeviceKey,
        origin: &str,
        vouched: &Vouched,
        now: i64,
    ) -> Option<Admitted> {
        let hash = key.hash();
        let via = format!("{origin} {}", vouched.id);
        let mut g = self.lock(now);
        if g.approved(&hash, now) {
            return Some(Admitted::default());
        }
        if !is_hex(&vouched.id, id_of(&hash).len()) || g.turned_away(&hash) || g.turned_away(&via) {
            return None;
        }
        let earlier = |p: &Phone| p.via.as_ref() == Some(&via);
        let old = g.stored.phones.iter().position(earlier);
        if old.is_none() && g.stored.phones.len() >= MAX_PHONES {
            return None;
        }
        let end = old
            .map(|i| g.stored.phones.remove(i).key_sha256)
            .filter(|h| *h != hash)
            .and_then(|h| g.sessions.remove(&h))
            .unwrap_or_default();
        g.waiting.retain(|q| q.hash != hash);
        g.queued.retain(|q| q.hash != hash);
        let name = clean_display(&vouched.name);
        tracing::info!(phone = %id_of(&hash), %name, origin,
            "phone access: a phone let in by its approval at the other hub");
        g.approve(hash, name, Some(via), now);
        Some(Admitted {
            save: Some(g.save()),
            end,
        })
    }

    /// What the cutter sees.
    pub fn view(&self, now: i64) -> AccessView {
        let g = self.lock(now);
        let line = |q: &Question| WaitingView {
            id: id_of(&q.hash),
            name: q.name.clone(),
        };
        let mut phones: Vec<PhoneView> = g
            .stored
            .phones
            .iter()
            .filter(|p| p.valid(now))
            .map(|p| PhoneView {
                id: id_of(&p.key_sha256),
                name: p.name.clone(),
                approved_s: p.approved_s,
                last_login_s: p.last_login_s,
            })
            .collect();
        phones.sort_by_key(|p| std::cmp::Reverse(p.last_login_s));
        AccessView {
            waiting: g.waiting.iter().map(line).collect(),
            more: g.queued.len(),
            refused: g.refused.iter().map(|r| line(&r.question)).collect(),
            phones,
        }
    }
}

/// What is left to do after a phone on the list joined.
#[derive(Debug)]
pub struct Joined {
    /// The change to write, when there is one.
    pub save: Option<Save>,
    /// An old session of the same phone to end.
    pub end: Option<PhoneId>,
}

/// What is left to do after another hub's approval let a phone in.
#[derive(Debug, Default)]
pub struct Admitted {
    /// The change to write, when there is one.
    pub save: Option<Save>,
    /// The sessions of the phone it took the place of, to end.
    pub end: Vec<PhoneId>,
}

/// [`PhoneAccess::login`] of a phone that may stay.
#[derive(Debug)]
pub enum Login {
    /// On the list.
    Known(Joined),
    /// A learning day: [`PhoneAccess::learn`] it once it is connected.
    ToLearn,
}

/// The phone may not stay: the cutter took it off while it was joining, or the learning days ended.
#[derive(Debug, PartialEq, Eq)]
pub struct TakenOff;

/// Now, unix seconds. A box that starts without a clock counts on from the hub's build.
pub fn now_s() -> i64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let up = START.get_or_init(std::time::Instant::now).elapsed();
    let built: i64 = env!("HUB_BUILT_S").parse().unwrap_or_default();
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
        .max(built + up.as_secs() as i64)
}
