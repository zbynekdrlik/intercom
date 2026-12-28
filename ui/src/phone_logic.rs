//! The phone page's plain logic (intercom#48 phase B): every constant, text, number format and
//! decision of the old `web/app.js` that needs no browser, tested on the host
//! (`ui/tests/it/phone_logic_48.rs`). The browser half is `phone/`.
//!
//! The values are the old page's, one for one; the comments say where each came from.

use serde::Serialize;
use serde_json::Value;

use crate::logic::{fixed1, js_num, js_round};

/// `/api/state` poll (the settings info lines).
pub const HUB_POLL_MS: u64 = 3000;
/// No new picture for this long: the placeholder instead of a frozen picture.
pub const PICTURE_STALL_MS: f64 = 3000.0;
/// The first retry delay; doubles per failed attempt ...
pub const RECONNECT_BASE_MS: f64 = 1000.0;
/// ... up to this cap. issue 36: 4 s, not 15 s (the measured outages lasted 9-17 s).
pub const RECONNECT_MAX_MS: f64 = 4000.0;
/// A session that never gets media up is rebuilt.
pub const CONNECT_TIMEOUT_MS: u64 = 15000;
/// A "disconnected" ICE state gets this long to recover by itself.
pub const ICE_GRACE_MS: u64 = 5000;
/// An offer the hub has not answered by then rebuilds the session.
pub const ANSWER_TIMEOUT_MS: u64 = 10000;
/// issue 36: the room audio is checked every MEDIA_CHECK_MS; no new inbound packet for
/// MEDIA_STALL_MS while "connected" rebuilds the session (the hub sends 50 packets/s, no DTX).
pub const MEDIA_CHECK_MS: u64 = 1000;
pub const MEDIA_STALL_MS: f64 = 4000.0;
/// intercom#36: after the page was hidden or frozen this long, the audio is checked at once; no
/// new packet within RESUME_PROBE_MS (or no way to tell) rebuilds the session.
pub const RESUME_CHECK_MS: f64 = 5000.0;
pub const RESUME_PROBE_MS: u64 = 1200;
/// issue 1453: the hub's TURN servers bound (longer than the hub's own 5 s mint bound).
pub const ICE_FETCH_TIMEOUT_MS: u64 = 6000;
/// Bound of the request to another venue's hub (intercom#115): the cutter is asked right after.
pub const OTHER_HUB_TIMEOUT_MS: u64 = 3000;
/// intercom#42: the offer goes once ICE gathering completed, or after this long.
pub const ICE_GATHER_MAX_MS: u64 = 3000;
/// The meters' left edge.
pub const METER_FLOOR_DB: f64 = -60.0;
/// Above this the meter counts as "voice present".
pub const VOICE_DB: f64 = -45.0;
/// Keep "hovorí" this long after the level drops.
pub const VOICE_HOLD_MS: f64 = 600.0;
/// The fall-back speed of the displayed level.
pub const METER_RELEASE_DB_PER_S: f64 = 30.0;
/// The silence floor a meter starts at and falls back to.
pub const SILENCE_DB: f64 = -120.0;
/// The analyser's window.
pub const FFT_SIZE: u32 = 1024;
/// intercom#36: longer than the ICE grace plus a normal rebuild, so a loss the page heals by
/// itself never flashes red or sounds (review of PR #61).
pub const LOST_LAYER_DELAY_MS: u64 = 8000;
/// The freeze tick (a gap in it = a frozen page) and the reconnect countdown's redraw.
pub const FREEZE_TICK_MS: u64 = 1000;
pub const COUNTDOWN_MS: u64 = 500;
/// localStorage keys.
pub const NAME_KEY: &str = "interkom.display";
pub const MIC_KEY: &str = "interkom.micDevice";
/// The name when none is stored.
pub const DEFAULT_NAME: &str = "Kameraman";
/// The lost-session alarm: (frequency, start offset s), each tone 0.21 s with 10 ms ramps.
pub const LOST_ALARM: [(f32, f64); 4] = [(880.0, 0.0), (660.0, 0.22), (880.0, 0.44), (660.0, 0.66)];

/// The connection bar's state (`data-state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conn {
    Connecting,
    Connected,
    Reconnecting,
    /// The hub asks the cutter whether this phone may join (intercom#115).
    Waiting,
    /// The cutter said no.
    Refused,
}

impl Conn {
    pub fn as_str(self) -> &'static str {
        match self {
            Conn::Connecting => "connecting",
            Conn::Connected => "connected",
            Conn::Reconnecting => "reconnecting",
            Conn::Waiting => "waiting",
            Conn::Refused => "refused",
        }
    }

    /// The bar's Slovak text.
    pub fn text(self) -> &'static str {
        match self {
            Conn::Connecting => "Pripájam…",
            Conn::Connected => "Pripojené",
            Conn::Reconnecting => "Odpojené – skúšam znova",
            Conn::Waiting => "Čaká na schválenie strihačom",
            Conn::Refused => "Strihač ťa nepustil",
        }
    }
}

/// The hub's answer to "may this phone join" (`POST /api/phone/access`, intercom#115).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Approved,
    Waiting,
    Denied,
    /// The cutter is asked only about a phone with a name.
    Name,
    /// The hub just gave this browser its key; the next question carries it.
    New,
}

/// The bar's detail when the browser never sends the key back.
pub const NO_COOKIES: &str = "prehliadač blokuje cookies, povoľ ich";
/// After this many answers in a row to a phone without a key.
pub const NO_COOKIES_AFTER: u32 = 3;
/// The bar's detail while the hub does not answer a waiting phone.
pub const HUB_SILENT: &str = "hub neodpovedá, skúšam znova";

/// How often a waiting page asks again.
pub const ACCESS_POLL_MS: u64 = 2_000;
/// The bar's detail while the phone has no name to show the cutter.
pub const NAME_FIRST: &str = "najprv napíš svoje meno";
/// The bar's detail after a no.
pub const REFUSED_HINT: &str = "ak je to omyl, ozvi sa mu a otvor stránku znova";

/// The answer's `state`; `None` for anything else.
pub fn parse_access(body: &str) -> Option<Access> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    match v.get("state")?.as_str()? {
        "approved" => Some(Access::Approved),
        "waiting" => Some(Access::Waiting),
        "denied" => Some(Access::Denied),
        "name" => Some(Access::Name),
        "new" => Some(Access::New),
        _ => None,
    }
}

/// `POST /api/phone/access`'s body; `vouchers` = the page can still bring another hub's voucher.
pub fn access_body(name: &str, vouchers: bool) -> String {
    serde_json::json!({ "display": name, "vouchers": vouchers }).to_string()
}

/// The other venues' hubs an [`Access::New`] answer names: one may know this phone.
pub fn other_hubs(body: &str) -> Vec<String> {
    let answer: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let hubs = answer["other_hubs"].as_array().cloned().unwrap_or_default();
    hubs.iter()
        .filter_map(|h| h.as_str().map(str::to_owned))
        .collect()
}

/// The voucher in another hub's answer; `None` = it does not know this phone.
pub fn parse_voucher(body: &str) -> Option<String> {
    let answer: serde_json::Value = serde_json::from_str(body).ok()?;
    answer["voucher"].as_str().map(str::to_owned)
}

/// `POST /api/phone/voucher/bring`'s body.
pub fn bring_body(hub: &str, voucher: &str) -> String {
    serde_json::json!({ "hub": hub, "voucher": voucher }).to_string()
}

/// The phone's name in the own hub's answer to a voucher it took (empty = it gave none there either);
/// `None` = ask the cutter.
pub fn parse_brought(body: &str) -> Option<String> {
    let answer: serde_json::Value = serde_json::from_str(body).ok()?;
    let name = answer["name"].as_str().filter(|n| *n != DEFAULT_NAME);
    (answer["state"] == "approved").then(|| name.unwrap_or_default().to_owned())
}

/// The mic toggle's state (`data-state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mic {
    Off,
    Pending,
    On,
    Denied,
}

/// The hint while the mic is ON but the session is not up.
pub const MIC_ON_OFFLINE_HINT: &str = "Zapnutý — čakám na spojenie";

impl Mic {
    pub fn as_str(self) -> &'static str {
        match self {
            Mic::Off => "off",
            Mic::Pending => "pending",
            Mic::On => "on",
            Mic::Denied => "denied",
        }
    }

    /// The big label.
    pub fn label(self) -> &'static str {
        match self {
            Mic::Off => "Mikrofón vypnutý",
            Mic::Pending => "Povoľ mikrofón…",
            Mic::On => "MIKROFÓN ZAPNUTÝ",
            Mic::Denied => "Mikrofón nie je povolený",
        }
    }

    /// The hint under it: "Počujú ťa" only while the session is really up.
    pub fn hint(self, conn: Conn) -> &'static str {
        match self {
            Mic::On if conn != Conn::Connected => MIC_ON_OFFLINE_HINT,
            Mic::Off => "Ťukni pre zapnutie",
            Mic::Pending => "Prehliadač sa pýta na povolenie",
            Mic::On => "Počujú ťa — ťukni pre vypnutie",
            Mic::Denied => "Povoľ ho v nastaveniach prehliadača a ťukni znova",
        }
    }
}

/// The reconnect delay after `attempt` failed attempts: the capped 1 -> 4 s step times
/// 0.7..1.0 (`rnd` in 0..1), jitter applied AFTER the cap (review rounds 4-5), `Math.round`ed.
pub fn reconnect_delay_ms(attempt: u32, rnd: f64) -> f64 {
    let step = RECONNECT_BASE_MS * 2f64.powi(attempt.min(64) as i32);
    let capped = RECONNECT_MAX_MS.min(step);
    js_round(capped * (0.7 + 0.3 * rnd))
}

/// The countdown's seconds: `Math.max(1, Math.ceil((at - now) / 1000))`.
pub fn countdown_s(at: f64, now: f64) -> f64 {
    ((at - now) / 1000.0).ceil().max(1.0)
}

/// The bar's detail while a retry is scheduled.
pub fn countdown_text(at: f64, now: f64) -> String {
    format!("ďalší pokus o {} s", js_num(countdown_s(at, now)))
}

/// The ICE servers the hub minted (`/api/ice`): `turn` must be "on" and the list non-empty after
/// dropping entries without a string or array `urls`; anything else = `None` (the browser's
/// default ICE servers). The entries are kept as the hub sent them.
pub fn usable_ice_servers(body: &str) -> Option<Vec<Value>> {
    let v: Value = serde_json::from_str(body).ok()?;
    if v.get("turn").and_then(Value::as_str) != Some("on") {
        return None;
    }
    let list = v.get("iceServers")?.as_array()?;
    let servers: Vec<Value> = list
        .iter()
        .filter(|s| matches!(s.get("urls"), Some(Value::String(_) | Value::Array(_))))
        .cloned()
        .collect();
    (!servers.is_empty()).then_some(servers)
}

#[derive(Serialize)]
struct OfferBody<'a> {
    sdp: &'a str,
    display: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    replaces: Option<&'a str>,
    /// intercom#36: why the page was gone (a reconnect's offer only).
    #[serde(skip_serializing_if = "Option::is_none")]
    away: Option<&'a crate::phone_away::AwayReport>,
    /// intercom#36: how the page before this one ended (a fresh page's offers only).
    #[serde(skip_serializing_if = "Option::is_none")]
    last_page: Option<&'a crate::phone_away::LastPageReport>,
}

/// `POST /api/phone/offer`'s body: `{sdp, display, replaces?}` (the last CONNECTED id).
pub fn offer_body(sdp: &str, display: &str, replaces: Option<&str>) -> String {
    offer_body_with_reports(sdp, display, replaces, None, None)
}

/// The offer body with the page's reports (intercom#36):
/// `{sdp, display, replaces?, away?, last_page?}`.
pub fn offer_body_with_reports(
    sdp: &str,
    display: &str,
    replaces: Option<&str>,
    away: Option<&crate::phone_away::AwayReport>,
    last_page: Option<&crate::phone_away::LastPageReport>,
) -> String {
    serde_json::to_string(&OfferBody {
        sdp,
        display,
        replaces,
        away,
        last_page,
    })
    .expect("strings serialize")
}

/// The hub's answer to an offer: `(id, sdp)`.
pub fn parse_offer_answer(body: &str) -> Option<(String, String)> {
    let v: Value = serde_json::from_str(body).ok()?;
    let id = v.get("id")?.as_str()?.to_owned();
    let sdp = v.get("sdp")?.as_str()?.to_owned();
    Some((id, sdp))
}

/// `POST /api/phone/<id>/display`'s body.
pub fn display_body(name: &str) -> String {
    serde_json::json!({ "display": name }).to_string()
}

/// The name shown and offered: the stored one trimmed, else "Kameraman".
pub fn display_name(stored: &str) -> String {
    let t = stored.trim();
    if t.is_empty() {
        DEFAULT_NAME.to_owned()
    } else {
        t.to_owned()
    }
}

/// `/api/state` -> the settings sheet's room line (`"? účastníkov"` without a participant list);
/// `None` = the hub counts as unreachable (no JSON, or `null`, where `st.participants` threw).
pub fn room_text(state_body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(state_body).ok()?;
    if v.is_null() {
        return None;
    }
    let n = match v.get("participants").and_then(Value::as_array) {
        Some(list) => list.len().to_string(),
        None => "?".to_owned(),
    };
    Some(format!("{n} účastníkov"))
}

/// `/api/version` -> the label (`v<version>`), `None` without a version.
pub fn version_text(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    match v.get("version")? {
        Value::String(s) if !s.is_empty() => Some(format!("v{s}")),
        Value::Number(n) if n.as_f64() != Some(0.0) => Some(format!("v{n}")),
        _ => None,
    }
}

/// RMS dBFS of one analyser window, floored at -120.
pub fn rms_db(buf: &[f32]) -> f64 {
    if buf.is_empty() {
        return SILENCE_DB;
    }
    let sum: f64 = buf.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    let rms = (sum / buf.len() as f64).sqrt();
    if rms > 0.0 {
        (20.0 * rms.log10()).max(SILENCE_DB)
    } else {
        SILENCE_DB
    }
}

/// Fast attack, steady release: the level shown after a frame of `dt` seconds.
pub fn meter_release(db: f64, shown: f64, dt: f64) -> f64 {
    if db >= shown {
        db
    } else {
        db.max(shown - METER_RELEASE_DB_PER_S * dt)
    }
}

/// A frame's `dt` from the last frame's timestamp (0 = the first), capped at 0.25 s.
pub fn frame_dt(now: f64, last: f64) -> f64 {
    if last != 0.0 {
        ((now - last) / 1000.0).min(0.25)
    } else {
        0.0
    }
}

/// `toFixed(1)` the way JavaScript rounds (ties away from zero on the exact value).
pub fn to_fixed1(v: f64) -> String {
    fixed1(js_round(v * 10.0) / 10.0)
}

/// A meter's `--level` (the bar's width) for a level.
pub fn meter_level_css(db: f64) -> String {
    let pct = ((db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0) * 100.0;
    format!("--level: {}%", to_fixed1(pct))
}

/// A meter's `data-db`: `String(Math.round(db))`.
pub fn meter_db_attr(db: f64) -> String {
    js_num(js_round(db))
}

/// The incoming card's state line.
pub fn meter_in_state(have_ctx_and_analyser: bool, have_track: bool, voice: bool) -> &'static str {
    match (have_ctx_and_analyser, have_track, voice) {
        (false, true, _) => "ťukni pre zvuk",
        (false, false, _) => "čakám…",
        (true, _, true) => "hovorí",
        (true, _, false) => "ticho",
    }
}

/// One entry of a stats report (the type, `kind` or older WebKit's `mediaType`,
/// `packetsReceived`, a video entry's `framesDecoded`).
#[derive(Debug, Clone, PartialEq)]
pub struct StatEntry {
    pub kind_type: String,
    pub kind: Option<String>,
    pub media_type: Option<String>,
    pub packets: Option<f64>,
    pub frames: Option<f64>,
}

impl StatEntry {
    /// Whether it is what the phone receives of this kind.
    fn inbound(&self, kind: &str) -> bool {
        let own = self.kind.as_deref().filter(|k| !k.is_empty());
        self.kind_type == "inbound-rtp" && own.or(self.media_type.as_deref()) == Some(kind)
    }
}

/// The inbound audio packets of a report: the sum over its inbound audio entries, `None` when
/// there is none (the browser does not report it).
pub fn inbound_audio_packets(entries: &[StatEntry]) -> Option<f64> {
    let mut packets: Option<f64> = None;
    for e in entries {
        if e.inbound("audio") {
            packets = Some(packets.unwrap_or(0.0) + e.packets.unwrap_or(0.0));
        }
    }
    packets
}

/// The pictures this session decoded; `None` = no picture came yet.
pub fn decoded_pictures(entries: &[StatEntry]) -> Option<f64> {
    entries
        .iter()
        .find(|e| e.inbound("video"))
        .and_then(|e| e.frames)
}

/// Whether the picture moves: a new one was decoded within PICTURE_STALL_MS.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PictureSeen {
    frames: f64,
    at: Option<f64>,
}

impl PictureSeen {
    pub fn moves(&mut self, frames: Option<f64>, now: f64) -> bool {
        let frames = frames.unwrap_or(0.0);
        if frames > self.frames {
            self.at = Some(now);
        }
        self.frames = frames;
        self.at.is_some_and(|at| now - at < PICTURE_STALL_MS)
    }
}

/// What the media watchdog saw last: the packet count and when it changed (-1 = none yet).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaSeen {
    pub packets: f64,
    pub at: f64,
}

impl MediaSeen {
    pub fn new(at: f64) -> Self {
        MediaSeen { packets: -1.0, at }
    }
}

/// The watchdog's verdict on one report.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaCheck {
    /// No inbound audio entry: this browser does not report it, the check stays out.
    Blind,
    /// New packets: the new mark, and whether the backoff starts over (audio really flows).
    Moved {
        seen: MediaSeen,
        reset_backoff: bool,
    },
    /// The same count, not yet for MEDIA_STALL_MS.
    Waiting,
    /// The same count for longer than MEDIA_STALL_MS: rebuild.
    Stalled,
}

/// The media watchdog (issue 36): one report's packets against the last mark at `now`.
pub fn media_check(packets: Option<f64>, seen: MediaSeen, now: f64) -> MediaCheck {
    let Some(packets) = packets else {
        return MediaCheck::Blind;
    };
    if packets != seen.packets {
        MediaCheck::Moved {
            seen: MediaSeen { packets, at: now },
            reset_backoff: packets > 0.0,
        }
    } else if now - seen.at > MEDIA_STALL_MS {
        MediaCheck::Stalled
    } else {
        MediaCheck::Waiting
    }
}

/// The resume probe (intercom#36): keep the session only when the second sample grew.
pub fn resume_keeps(first: Option<f64>, second: Option<f64>) -> bool {
    match (first, second) {
        (Some(a), Some(b)) => b > a,
        _ => false,
    }
}

/// What a return to the page (or a freeze) does: away long enough = the media probe, else a plain
/// "try now".
pub fn returns_with_probe(away_ms: f64) -> bool {
    away_ms >= RESUME_CHECK_MS
}

/// `?relay=1` exactly (the forced-relay E2E switch).
pub fn relay_forced(search: &str) -> bool {
    search
        .trim_start_matches('?')
        .split('&')
        .filter_map(|kv| kv.split_once('=').or(Some((kv, ""))))
        .find(|(k, _)| *k == "relay")
        .is_some_and(|(_, v)| v == "1")
}

/// The mic option's label: the device's own, else "Mikrofón <i>".
pub fn mic_option_label(label: &str, i: usize) -> String {
    if label.is_empty() {
        format!("Mikrofón {i}")
    } else {
        label.to_owned()
    }
}

/// Whether a device-enumeration entry is a pickable mic.
pub fn is_pickable_mic(kind: &str, device_id: &str) -> bool {
    kind == "audioinput" && !device_id.is_empty() && device_id != "default"
}

/// A failed getUserMedia with a REMEMBERED device falls back to the default mic once, only when
/// the device is gone.
pub fn mic_falls_back(device_id: &str, error_name: &str) -> bool {
    !device_id.is_empty() && (error_name == "OverconstrainedError" || error_name == "NotFoundError")
}
