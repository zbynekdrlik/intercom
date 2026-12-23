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
//! page). Every call takes the time, so the tests need no clock. The list is `phones.json` beside
//! `levels_file`, written atomically under the lock: call the changing methods off the async
//! workers. A hub without a `[phone_access]` table has no `PhoneAccess` and lets every phone in.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::levels::write_atomic;
use crate::ui_usage::{civil_from_days, days_from_civil};
use crate::webrtc_signal::PhoneId;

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
/// Refusals of one client address after which its new phones cannot ask either.
pub const MAX_REFUSED_PER_CLIENT: usize = 3;
/// The most phones on the list.
pub const MAX_PHONES: usize = 500;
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
}

impl PhoneAccessConfig {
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
        Ok(DeviceKey(format!(
            "{}{}",
            PhoneId::random()?,
            PhoneId::random()?
        )))
    }

    /// The key in a `Cookie` header, when it has a well-formed one.
    pub fn from_cookies(header: Option<&str>) -> Option<Self> {
        header?.split(';').find_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
            (name == COOKIE && value.len() == 64 && value.bytes().all(hex))
                .then(|| DeviceKey(value.to_string()))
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
}

/// A phone on the list, as `phones.json` keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Phone {
    key_sha256: String,
    pub name: String,
    /// Unix seconds.
    pub approved_s: i64,
    pub last_login_s: i64,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Stored {
    phones: Vec<Phone>,
    /// Key hashes the cutter took off or refused: never approved by the learning days again.
    #[serde(default)]
    removed: Vec<String>,
}

#[derive(Debug)]
struct Question {
    hash: String,
    name: String,
    client: String,
    asked_s: i64,
}

#[derive(Debug)]
struct Refusal {
    hash: String,
    client: String,
    until_s: i64,
}

#[derive(Debug, Default)]
struct Inner {
    stored: Stored,
    waiting: Vec<Question>,
    refused: Vec<Refusal>,
    /// The last session of each phone (by key hash): taking a phone off ends it.
    sessions: HashMap<String, PhoneId>,
}

impl Inner {
    fn expire(&mut self, now: i64) {
        self.waiting.retain(|q| now - q.asked_s <= WAITING_S);
        self.refused.retain(|r| now < r.until_s);
        self.stored
            .phones
            .retain(|p| now - p.last_login_s <= APPROVAL_S);
    }

    fn approved(&self, hash: &str) -> bool {
        self.stored.phones.iter().any(|p| p.key_sha256 == hash)
    }

    fn approve(&mut self, hash: String, name: String, now: i64) {
        self.stored.removed.retain(|h| *h != hash);
        self.stored.phones.push(Phone {
            key_sha256: hash,
            name,
            approved_s: now,
            last_login_s: now,
        });
    }

    fn keep_out(&mut self, hash: String) {
        if !self.stored.removed.contains(&hash) {
            self.stored.removed.push(hash);
            let over = self.stored.removed.len().saturating_sub(MAX_PHONES);
            self.stored.removed.drain(..over);
        }
    }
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
    /// The latest login first.
    pub phones: Vec<PhoneView>,
}

/// The list and its rules; clones share them.
#[derive(Debug, Clone)]
pub struct PhoneAccess {
    file: PathBuf,
    learn_until_s: Option<i64>,
    inner: Arc<Mutex<Inner>>,
}

impl PhoneAccess {
    /// The list kept in `phones.json` beside `levels_file`.
    pub fn beside(levels_file: &Path, learn_until_s: Option<i64>) -> Self {
        Self::load(levels_file.with_file_name("phones.json"), learn_until_s)
    }

    /// The list in `file`; none yet = empty. A file that does not parse is set aside (`.broken`)
    /// and the list starts empty: the phones ask again, the hub runs.
    pub fn load(file: PathBuf, learn_until_s: Option<i64>) -> Self {
        let stored = match std::fs::read_to_string(&file) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                let aside = file.with_extension("json.broken");
                let kept = std::fs::rename(&file, &aside);
                tracing::error!(file = %file.display(), error = %e, set_aside = kept.is_ok(),
                    "phone access: the list cannot be read, every phone asks the cutter again");
                Stored::default()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stored::default(),
            Err(e) => {
                tracing::error!(file = %file.display(), error = %e,
                    "phone access: the list cannot be opened, every phone asks the cutter again");
                Stored::default()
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
        }
    }

    fn lock(&self, now: i64) -> MutexGuard<'_, Inner> {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.expire(now);
        g
    }

    fn learning(&self, inner: &Inner, hash: &str, now: i64) -> bool {
        self.learn_until_s.is_some_and(|until| now < until)
            && !inner.stored.removed.iter().any(|h| h == hash)
    }

    /// Write the list. A failure keeps the change in memory and is logged.
    fn save(&self, inner: &Inner) {
        let written = serde_json::to_string_pretty(&inner.stored)
            .map_err(std::io::Error::other)
            .and_then(|text| write_atomic(&self.file, &text));
        if let Err(e) = written {
            tracing::error!(file = %self.file.display(), error = %e,
                "phone access: the list was not written, a restart forgets the last change");
        }
    }

    /// The page asks whether this phone may join; a newcomer with a name becomes a question for
    /// the cutter. `name` empty = the phone has none yet.
    pub fn ask(&self, key: &DeviceKey, name: &str, client: &str, now: i64) -> Access {
        let hash = key.hash();
        let mut g = self.lock(now);
        if g.approved(&hash) || self.learning(&g, &hash, now) {
            return Access::Approved;
        }
        let from_client = g.refused.iter().filter(|r| r.client == client).count();
        if from_client >= MAX_REFUSED_PER_CLIENT || g.refused.iter().any(|r| r.hash == hash) {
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
        let mine = g.waiting.iter().filter(|q| q.client == client).count();
        if g.waiting.len() < MAX_WAITING && mine < MAX_WAITING_PER_CLIENT {
            tracing::info!(phone = %id_of(&hash), name, client, "phone access: the cutter is asked");
            g.waiting.push(Question {
                hash,
                name: name.to_string(),
                client: client.to_string(),
                asked_s: now,
            });
        }
        Access::Waiting
    }

    /// Whether an offer with this key is taken.
    pub fn may_join(&self, key: Option<&DeviceKey>, now: i64) -> bool {
        // A browser without a key yet is a new phone: only the learning days take it.
        let hash = key.map(DeviceKey::hash).unwrap_or_default();
        let g = self.lock(now);
        g.approved(&hash) || self.learning(&g, &hash, now)
    }

    /// A phone's offer was answered: its year starts again. In the learning days this puts a new
    /// phone on the list.
    pub fn login(&self, key: &DeviceKey, name: &str, session: PhoneId, now: i64) {
        let hash = key.hash();
        let mut g = self.lock(now);
        let mut write = false;
        if let Some(p) = g.stored.phones.iter_mut().find(|p| p.key_sha256 == hash) {
            write = now - p.last_login_s >= LOGIN_WRITE_S || p.name != name;
            p.last_login_s = now;
            p.name = name.to_string();
        } else if self.learning(&g, &hash, now) && g.stored.phones.len() < MAX_PHONES {
            tracing::info!(phone = %id_of(&hash), name, "phone access: a phone learned");
            g.approve(hash.clone(), name.to_string(), now);
            write = true;
        }
        g.sessions.insert(hash, session);
        if g.sessions.len() > 2 * MAX_PHONES {
            let Inner {
                sessions, stored, ..
            } = &mut *g;
            sessions.retain(|h, _| stored.phones.iter().any(|p| p.key_sha256 == *h));
        }
        if write {
            self.save(&g);
        }
    }

    /// The cutter's answer; `false` when nobody with that id waits any more.
    pub fn decide(&self, id: &str, yes: bool, now: i64) -> bool {
        let mut g = self.lock(now);
        let Some(i) = g.waiting.iter().position(|q| id_of(&q.hash) == id) else {
            return false;
        };
        if yes && g.stored.phones.len() >= MAX_PHONES {
            tracing::error!(
                MAX_PHONES,
                "phone access: the list is full, take a phone off first"
            );
            return false;
        }
        let q = g.waiting.remove(i);
        tracing::info!(phone = id, name = %q.name, yes, "phone access: the cutter answered");
        if yes {
            g.approve(q.hash, q.name, now);
        } else {
            g.keep_out(q.hash.clone());
            g.refused.push(Refusal {
                hash: q.hash,
                client: q.client,
                until_s: now + REFUSED_S,
            });
        }
        self.save(&g);
        true
    }

    /// Take a phone off the list: `None` = not on it, `Some(session)` = its last session, to end.
    pub fn remove(&self, id: &str, now: i64) -> Option<Option<PhoneId>> {
        let mut g = self.lock(now);
        let i = g
            .stored
            .phones
            .iter()
            .position(|p| id_of(&p.key_sha256) == id)?;
        let p = g.stored.phones.remove(i);
        tracing::info!(phone = id, name = %p.name, "phone access: the cutter took a phone off");
        let session = g.sessions.remove(&p.key_sha256);
        g.keep_out(p.key_sha256);
        self.save(&g);
        Some(session)
    }

    /// What the cutter sees.
    pub fn view(&self, now: i64) -> AccessView {
        let g = self.lock(now);
        let mut phones: Vec<PhoneView> = g
            .stored
            .phones
            .iter()
            .map(|p| PhoneView {
                id: id_of(&p.key_sha256),
                name: p.name.clone(),
                approved_s: p.approved_s,
                last_login_s: p.last_login_s,
            })
            .collect();
        phones.sort_by_key(|p| std::cmp::Reverse(p.last_login_s));
        AccessView {
            waiting: g
                .waiting
                .iter()
                .map(|q| WaitingView {
                    id: id_of(&q.hash),
                    name: q.name.clone(),
                })
                .collect(),
            phones,
        }
    }
}

/// Now, unix seconds.
pub fn now_s() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
