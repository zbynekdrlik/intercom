//! Why the phone was gone (intercom#36, owner 7.12.2026: long-term stability measured on real
//! events; every outage classified phone-side vs network / hub instead of guessed).
//!
//! An "away episode" runs from the moment the page was hidden, froze or lost its session until it
//! is connected again. The reconnect's own offer carries the episode as the additive `away` object
//! of `POST /api/phone/offer` (the hub's `phone_away`, which bounds it and logs ONE
//! `webrtc: phone back` line when that session connects). A return that keeps the live session
//! ends the episode without a report: nothing was lost.
//!
//! Plain Rust, no DOM: the times are `Date.now()` ms handed in by `phone/` (host-tested in
//! `ui/tests/it/phone_away_36.rs`).

use serde::{Deserialize, Serialize};

/// A net change (online / offline / connection type) this close before a loss counts as its cause.
pub const NET_RECENT_MS: f64 = 15_000.0;
/// A reload within this long after the previous page's last sign of life is a comeback (the
/// previous page was hidden, killed by iOS, or reloaded); a later open is a fresh join.
pub const RELOAD_WINDOW_MS: f64 = 30.0 * 60.0 * 1000.0;
/// A fresh page reports how its old page ended for this long: one event day.
pub const LAST_PAGE_WINDOW_MS: f64 = 16.0 * 3600.0 * 1000.0;
/// localStorage: the page's last sign of life ([`AliveRecord`]).
pub const ALIVE_KEY: &str = "interkom.alive";

/// The class of an absence, as the hub logs it (`hub/src/phone_away.rs` `CAUSES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwayCause {
    /// The page was hidden (screen locked, another app in front): phone side.
    Hidden,
    /// The page froze while visible (a gap in its own 1 s ticks): phone side.
    Frozen,
    /// Offline, or the connection changed (Wi-Fi <-> mobile data) around the loss.
    Network,
    /// Visible, network unchanged, but an offer's HTTP request to the hub failed.
    HubUnreachable,
    /// Visible, network unchanged, the hub answered: the media path broke (ICE / audio stall).
    LinkLost,
    /// The page was reloaded (or reopened) without a hidden phase before it.
    Reload,
}

impl AwayCause {
    pub fn as_str(self) -> &'static str {
        match self {
            AwayCause::Hidden => "hidden",
            AwayCause::Frozen => "frozen",
            AwayCause::Network => "network",
            AwayCause::HubUnreachable => "hub_unreachable",
            AwayCause::LinkLost => "link_lost",
            AwayCause::Reload => "reload",
        }
    }
}

/// What made the page rebuild its session (`hub/src/phone_away.rs` `TRIGGERS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// The PeerConnection said `failed` / `closed`.
    PcFailed,
    /// `disconnected` for longer than the page's ICE grace.
    IceGrace,
    /// No room-audio packet for MEDIA_STALL_MS while connected.
    MediaStall,
    /// Back on the page, the audio did not move (or the browser could not tell).
    ResumeProbe,
    /// A session that never got its media up.
    ConnectTimeout,
    /// The offer failed (no answer, a refusal, a bad answer).
    OfferFailed,
    /// Back on the page (or online again) with no session up.
    PageReturn,
}

impl Trigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Trigger::PcFailed => "pc_failed",
            Trigger::IceGrace => "ice_grace",
            Trigger::MediaStall => "media_stall",
            Trigger::ResumeProbe => "resume_probe",
            Trigger::ConnectTimeout => "connect_timeout",
            Trigger::OfferFailed => "offer_failed",
            Trigger::PageReturn => "page_return",
        }
    }
}

/// How an episode began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    Hidden,
    Frozen,
    Lost,
}

#[derive(Debug, Clone, PartialEq)]
struct Episode {
    start_ms: f64,
    start: Start,
    hidden_ms: f64,
    frozen_ms: f64,
    offline_ms: f64,
    net_changes: u32,
    failed_offers: u32,
    reload: bool,
    trigger: Option<Trigger>,
}

impl Episode {
    fn new(start_ms: f64, start: Start) -> Self {
        Episode {
            start_ms,
            start,
            hidden_ms: 0.0,
            frozen_ms: 0.0,
            offline_ms: 0.0,
            net_changes: 0,
            failed_offers: 0,
            reload: false,
            trigger: None,
        }
    }
}

/// The report the offer carries (serialized as `away`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AwayReport {
    pub cause: &'static str,
    pub away_ms: u64,
    pub hidden_ms: u64,
    pub frozen_ms: u64,
    pub offline_ms: u64,
    pub net_changes: u32,
    pub failed_offers: u32,
    pub reload: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub net_type: Option<String>,
}

/// The page's away bookkeeping: the open episode and the states that outlive one.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Away {
    episode: Option<Episode>,
    hidden_at: Option<f64>,
    offline_at: Option<f64>,
    last_net_change: Option<f64>,
}

fn ms(x: f64) -> u64 {
    if x.is_finite() && x > 0.0 {
        x.round() as u64
    } else {
        0
    }
}

impl Away {
    /// Whether an episode is open.
    pub fn open(&self) -> bool {
        self.episode.is_some()
    }

    /// Open an episode at `at` unless one runs; a net change shortly before, or an offline
    /// network, is noted on it.
    fn begin(&mut self, at: f64, start: Start) -> &mut Episode {
        let recent_net = self
            .last_net_change
            .is_some_and(|t| at - t <= NET_RECENT_MS);
        // A loss while the page is STILL hidden (it reconnected hidden, then lost it again) is
        // the hidden phase's, never the network's (review round 1). It starts at the loss: the
        // session was up until then.
        let start = if self.hidden_at.is_some() {
            Start::Hidden
        } else {
            start
        };
        self.episode.get_or_insert_with(|| {
            let mut e = Episode::new(at, start);
            if recent_net {
                e.net_changes = 1;
            }
            e
        })
    }

    /// The page went hidden (screen locked, another app in front).
    pub fn hidden(&mut self, now: f64) {
        if self.hidden_at.is_none() {
            self.hidden_at = Some(now);
        }
        self.begin(now, Start::Hidden);
    }

    /// The page was loaded in the background: no absence, but a loss from now on is a hidden one.
    pub fn loaded_hidden(&mut self, now: f64) {
        self.hidden_at = Some(now);
    }

    /// The page is visible again.
    pub fn visible(&mut self, now: f64) {
        if let Some(t) = self.hidden_at.take() {
            if let Some(e) = self.episode.as_mut() {
                e.hidden_ms += (now - t.max(e.start_ms)).max(0.0);
            }
        }
    }

    /// The page froze for `gap` ms while visible (a gap in its own 1 s ticks).
    /// Ignored on a hidden page or a hidden episode: that time is already `hidden_ms`.
    pub fn frozen(&mut self, now: f64, gap: f64) {
        let hidden_episode = self
            .episode
            .as_ref()
            .is_some_and(|e| e.start == Start::Hidden);
        if self.hidden_at.is_some() || hidden_episode {
            return;
        }
        let e = self.begin(now - gap, Start::Frozen);
        e.frozen_ms += gap.max(0.0);
    }

    /// `offline` fired.
    pub fn offline(&mut self, now: f64) {
        self.last_net_change = Some(now);
        if self.offline_at.is_none() {
            self.offline_at = Some(now);
        }
        if let Some(e) = self.episode.as_mut() {
            e.net_changes += 1;
        }
    }

    /// `online` fired.
    pub fn online(&mut self, now: f64) {
        self.last_net_change = Some(now);
        let was = self.offline_at.take();
        if let Some(e) = self.episode.as_mut() {
            e.net_changes += 1;
            if let Some(t) = was {
                e.offline_ms += (now - t.max(e.start_ms)).max(0.0);
            }
        }
    }

    /// `navigator.connection` changed (type or quality).
    pub fn net_change(&mut self, now: f64) {
        self.last_net_change = Some(now);
        if let Some(e) = self.episode.as_mut() {
            e.net_changes += 1;
        }
    }

    /// The page decided its session is lost and rebuilds it (`trigger`); the first trigger of an
    /// episode is the one kept.
    pub fn lost(&mut self, now: f64, trigger: Trigger) {
        let offline = self.offline_at.is_some();
        let e = self.begin(now, Start::Lost);
        if offline && e.net_changes == 0 {
            e.net_changes = 1;
        }
        e.trigger.get_or_insert(trigger);
    }

    /// The hub did not take an offer: the session is lost (it opens the episode when none runs);
    /// counted while the page is visible (a hidden page's failures are the browser's suspension,
    /// not the hub).
    pub fn offer_failed(&mut self, now: f64, visible: bool) {
        self.lost(now, Trigger::OfferFailed);
        if visible {
            if let Some(e) = self.episode.as_mut() {
                e.failed_offers += 1;
            }
        }
    }

    /// A page loaded after a previous page of this phone was alive at `alive_at` (hidden since
    /// `hidden_since`): a comeback when within [`RELOAD_WINDOW_MS`] AND either the previous page
    /// was hidden (iOS killed it in the background) or this load is a reload (`nav_reload`, the
    /// navigation timing's type). A page closed on purpose and opened again is neither.
    pub fn reloaded(
        &mut self,
        now: f64,
        alive_at: f64,
        hidden_since: Option<f64>,
        nav_reload: bool,
    ) {
        if !(alive_at > 0.0 && now >= alive_at && now - alive_at <= RELOAD_WINDOW_MS) {
            return;
        }
        if hidden_since.is_none() && !nav_reload {
            return;
        }
        let e = match hidden_since {
            Some(h) if h <= alive_at => {
                let mut e = Episode::new(h, Start::Hidden);
                e.hidden_ms = (now - h).max(0.0);
                e
            }
            _ => Episode::new(alive_at, Start::Lost),
        };
        self.episode = Some(Episode { reload: true, ..e });
    }

    /// The old page a fresh one found: opens the episode of a comeback ([`Away::reloaded`]). A page
    /// that was closed is a comeback only after a reload, hidden or not.
    pub fn found(&mut self, now: f64, old: &PageLife) {
        if old.closed && !old.reload {
            return;
        }
        self.reloaded(now, old.t, old.hidden, old.reload);
    }

    /// The episode's report as of `now` (the open hidden / offline spans counted up to now);
    /// `None` without an episode.
    pub fn report(&self, now: f64, net_type: Option<&str>) -> Option<AwayReport> {
        let e = self.episode.as_ref()?;
        // An open span counts from the episode's start at the earliest (the page may have been
        // offline before it lost its session).
        let open = |at: Option<f64>| at.map_or(0.0, |t| (now - t.max(e.start_ms)).max(0.0));
        let hidden = e.hidden_ms + open(self.hidden_at);
        let offline = e.offline_ms + open(self.offline_at);
        let cause = classify(e, offline);
        Some(AwayReport {
            cause: cause.as_str(),
            away_ms: ms(now - e.start_ms),
            hidden_ms: ms(hidden),
            frozen_ms: ms(e.frozen_ms),
            offline_ms: ms(offline),
            net_changes: e.net_changes,
            failed_offers: e.failed_offers,
            reload: e.reload,
            trigger: e.trigger.map(Trigger::as_str),
            net_type: net_type.filter(|t| !t.is_empty()).map(str::to_owned),
        })
    }

    /// The session is up again (connected) or a return kept it: the episode is over.
    pub fn end(&mut self) {
        self.episode = None;
    }
}

/// The episode's class: how it began first (a hidden or frozen page is the phone's side), then the
/// network, then the hub, then a reload, else the media path itself.
fn classify(e: &Episode, offline_ms: f64) -> AwayCause {
    match e.start {
        Start::Hidden => return AwayCause::Hidden,
        Start::Frozen => return AwayCause::Frozen,
        Start::Lost => {}
    }
    if offline_ms > 0.0 || e.net_changes > 0 {
        AwayCause::Network
    } else if e.failed_offers > 0 {
        AwayCause::HubUnreachable
    } else if e.reload {
        AwayCause::Reload
    } else {
        AwayCause::LinkLost
    }
}

/// A page's last sign of life: plain facts, no cause.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageLife {
    /// When (ms).
    pub t: f64,
    /// Since when it had been hidden; `None` = visible.
    #[serde(default)]
    pub hidden: Option<f64>,
    /// The browser had a network.
    #[serde(default)]
    pub online: bool,
    /// Its session was up.
    #[serde(default)]
    pub connected: bool,
    /// The browser took it down in order (`pagehide`): closed, left or reloaded.
    #[serde(default)]
    pub closed: bool,
    /// The short id of its last connected session; `None` = it never connected.
    #[serde(default)]
    pub phone: Option<String>,
    /// The load right after it was a reload (noted by the page that found it).
    #[serde(default)]
    pub reload: bool,
}

/// The value stored under [`ALIVE_KEY`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AliveRecord {
    #[serde(flatten)]
    pub page: PageLife,
    /// The old page this one found and could not report yet (it has not connected).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<PageLife>,
}

impl AliveRecord {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// `None` when missing or broken; a record of a page before 2.0.9 has only `t` and `hidden`.
    pub fn parse(raw: &str) -> Option<Self> {
        serde_json::from_str(raw).ok()
    }

    /// The old page a fresh one answers for: the one that left this record, or the one it found
    /// itself when it never connected (its own end explains nothing, and a second reload must not
    /// lose the first page's facts). `nav_reload`: this load is a reload.
    pub fn old_page(self, nav_reload: bool) -> PageLife {
        match self.last {
            Some(last) if self.page.phone.is_none() => last,
            _ => PageLife {
                reload: nav_reload,
                ..self.page
            },
        }
    }
}

/// How the old page ended, for a fresh page's offers (serialized as `last_page`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LastPageReport {
    pub phone: String,
    pub age_ms: u64,
    /// How long it had been hidden at its last sign of life; `None` = visible.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden_ms: Option<u64>,
    pub online: bool,
    pub connected: bool,
    pub closed: bool,
}

impl PageLife {
    /// The facts as of `now`; `None` for a page that never connected, one older than
    /// [`LAST_PAGE_WINDOW_MS`], or one from the future (the clock went back).
    pub fn report(&self, now: f64) -> Option<LastPageReport> {
        let age = now - self.t;
        if !(self.t > 0.0 && (0.0..=LAST_PAGE_WINDOW_MS).contains(&age)) {
            return None;
        }
        Some(LastPageReport {
            phone: self.phone.clone()?,
            age_ms: ms(age),
            hidden_ms: self.hidden.map(|h| ms(self.t - h)),
            online: self.online,
            connected: self.connected,
            closed: self.closed,
        })
    }
}
