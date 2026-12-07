//! Why a phone was gone (intercom#36, owner 7.12.2026: long-term stability measured on real
//! events, every outage classified phone-side vs network / hub instead of guessed).
//!
//! The phone page keeps an "away episode" from the moment it lost its session (or was hidden /
//! frozen) until it is connected again, and sends what it saw with the reconnect's own offer, as
//! the additive `away` object of `POST /api/phone/offer` (no new route, no new port). The hub keeps
//! it on the phone and logs ONE `webrtc: phone back` line when that session connects
//! (`webrtc_leg`); `scripts/phone_report.py` reads that line from the journal.
//!
//! The offer route is public, so the report is bounded here: the cause, the trigger and the
//! connection type come from fixed lists (anything else = `other`), every duration is clamped to
//! [`MAX_AWAY_MS`], every count to [`MAX_COUNT`]. A malformed report is dropped, never a refused
//! offer: a reconnect must never fail on its diagnostics.

use serde::Deserialize;
use serde_json::Value;

/// The longest duration a report may claim (a week); anything longer is clamped.
pub const MAX_AWAY_MS: u64 = 7 * 24 * 3600 * 1000;
/// The largest count a report may claim.
pub const MAX_COUNT: u64 = 10_000;

/// The causes the page names (`ui/src/phone_away.rs` `AwayCause::as_str`), one for one.
pub const CAUSES: [&str; 6] = [
    "hidden",
    "frozen",
    "network",
    "hub_unreachable",
    "link_lost",
    "reload",
];
/// What made the page rebuild its session (`ui/src/phone_away.rs` `Trigger::as_str`).
pub const TRIGGERS: [&str; 7] = [
    "pc_failed",
    "ice_grace",
    "media_stall",
    "resume_probe",
    "connect_timeout",
    "offer_failed",
    "page_return",
];
/// `navigator.connection.type` values worth keeping (Android Chromium; iOS has none).
pub const NET_TYPES: [&str; 9] = [
    "wifi",
    "cellular",
    "ethernet",
    "bluetooth",
    "wimax",
    "mixed",
    "none",
    "other",
    "unknown",
];

/// A phone's report of its absence, bounded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwayReport {
    pub cause: &'static str,
    pub away_ms: u64,
    pub hidden_ms: u64,
    pub frozen_ms: u64,
    pub offline_ms: u64,
    pub net_changes: u64,
    pub failed_offers: u64,
    pub reload: bool,
    pub trigger: Option<&'static str>,
    pub net_type: Option<&'static str>,
}

#[derive(Deserialize)]
struct RawAway {
    cause: String,
    #[serde(default)]
    away_ms: Option<f64>,
    #[serde(default)]
    hidden_ms: Option<f64>,
    #[serde(default)]
    frozen_ms: Option<f64>,
    #[serde(default)]
    offline_ms: Option<f64>,
    #[serde(default)]
    net_changes: Option<f64>,
    #[serde(default)]
    failed_offers: Option<f64>,
    #[serde(default)]
    reload: Option<bool>,
    #[serde(default)]
    trigger: Option<String>,
    #[serde(default)]
    net_type: Option<String>,
}

/// One of `list`, else `other`.
fn pick(list: &[&'static str], value: &str) -> &'static str {
    list.iter()
        .copied()
        .find(|c| *c == value)
        .unwrap_or("other")
}

/// A JSON number as a bounded whole count (negative, NaN, missing = 0).
fn bounded(v: Option<f64>, max: u64) -> u64 {
    match v {
        Some(x) if x.is_finite() && x > 0.0 => (x.round() as u64).min(max),
        _ => 0,
    }
}

/// The offer's `away` object, bounded; `None` when absent or not a report.
pub fn parse_away(v: Option<&Value>) -> Option<AwayReport> {
    let raw: RawAway = serde_json::from_value(v?.clone()).ok()?;
    Some(AwayReport {
        cause: pick(&CAUSES, &raw.cause),
        away_ms: bounded(raw.away_ms, MAX_AWAY_MS),
        hidden_ms: bounded(raw.hidden_ms, MAX_AWAY_MS),
        frozen_ms: bounded(raw.frozen_ms, MAX_AWAY_MS),
        offline_ms: bounded(raw.offline_ms, MAX_AWAY_MS),
        net_changes: bounded(raw.net_changes, MAX_COUNT),
        failed_offers: bounded(raw.failed_offers, MAX_COUNT),
        reload: raw.reload.unwrap_or(false),
        trigger: raw.trigger.as_deref().map(|t| pick(&TRIGGERS, t)),
        net_type: raw.net_type.as_deref().map(|t| pick(&NET_TYPES, t)),
    })
}
