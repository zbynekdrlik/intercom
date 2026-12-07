//! The hub's settings on the av-rig contract (intercom#69, airuleset `rules/av-rig-services.md`):
//! `GET` / `PUT /api/config`, `GET /api/schema`, `GET /api/sources` on the main listener (`:8790`),
//! so dcontroller sets the cutters' level sliders and the alive pip from its Map.
//!
//! - `GET /api/config` = `{levels: {<slider>: {db, muted}}, pip: {enabled}}` with an `ETag` (a
//!   hash of that body). `pip` is absent on a hub with no listener leg (nothing to switch).
//! - `PUT /api/config` takes the WHOLE object. Allowed only from a peer address listed in the
//!   site file's `[control] controllers` (the TCP peer, never a forwarding header: the box's own
//!   nginx and cloudflared reach the hub from loopback, so a header would let the internet in);
//!   anyone else gets 403. Then `If-Match` is required (428 without, 412 when it is not the
//!   current ETag), the body is checked field by field (400 `{"error": "<field> ..."}`, nothing
//!   changes), and the values are set through the same [`Levels`] calls and the same state file
//!   as the loopback sliders ([`crate::levels_http`]), under the same writer lock. It answers the
//!   applied config and its new ETag. Each applied change is logged at info with `User-Agent`,
//!   `X-Dcontroller-User`, the peer and the config before and after.
//! - `GET /api/schema` = the config's JSON Schema: each slider a number with its label, unit dB and
//!   its range; `muted` and `pip.enabled` booleans.
//! - `GET /api/sources` = `{"errors": []}` (no pickers).
//!
//! Accepted: a GET reads the values one atomic at a time without the writer lock, so a GET during
//! a PUT can show a mix of both (its ETag then matches neither, and the next PUT gets a 412 and
//! reads again); a PUT sets the sliders one by one, so one mix block may carry half of it.
//! A PUT carrying a proxy header ([`PROXY_HEADERS`]) is refused even from a controller.
//! The answer's [`SAVED_HEADER`] says whether the state file took the change.
//!
//! The allowlist lives in a SITE file (`[hub] site_file`, default [`DEFAULT_SITE_FILE`]), never in
//! the routing TOML: this repository is public. camera-box writes the file per site; a missing
//! file = no controller = every PUT 403.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::get,
    Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::levels::Levels;
use crate::levels_http::pip_state;

/// Where camera-box puts the site's facts.
pub const DEFAULT_SITE_FILE: &str = "/etc/intercom-hub/site.toml";

/// The header dcontroller names its signed-in user with.
pub const USER_HEADER: &str = "x-dcontroller-user";

/// A refused PUT is logged once per address within this window.
pub const REFUSAL_LOG_WINDOW: Duration = Duration::from_secs(60);

/// At most this many addresses are remembered for the refusal log (the oldest go first).
const REFUSAL_LOG_MAX: usize = 1024;

/// The largest PUT body read (strih-snv's whole config is ~0.6 KB). The body is read only after
/// the peer passed the allowlist, so a stranger never makes the hub buffer anything.
pub const MAX_PUT_BYTES: usize = 64 * 1024;

/// Headers a proxy adds. dcontroller's server connects to the hub directly, so a PUT that carries
/// one came through a proxy and is refused even from a listed address: a proxy on a controller's
/// host would otherwise hand the PUT to everyone it forwards.
pub const PROXY_HEADERS: [&str; 5] = [
    "forwarded",
    "x-forwarded-for",
    "x-real-ip",
    "via",
    "cf-connecting-ip",
];

/// The header a PUT answer says whether the state file took the change in (`true` / `false`; a
/// `false` change holds until the hub restarts).
pub const SAVED_HEADER: &str = "x-intercom-saved";

/// The key a refusal is logged under: an IPv4 address, or an IPv6 /64 (one host holds a whole
/// /64, so per-address keys would not bound the log).
pub fn refusal_key(peer: IpAddr) -> IpAddr {
    match peer.to_canonical() {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
        v4 => v4,
    }
}

/// The site file: `[control] controllers = ["10.77.x.y", ...]`. Other tables are camera-box's
/// business and ignored here.
#[derive(Debug, Deserialize)]
struct SiteToml {
    #[serde(default)]
    control: Option<SiteControl>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SiteControl {
    #[serde(default)]
    controllers: Vec<String>,
}

/// The addresses allowed to `PUT /api/config`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Controllers {
    addrs: Vec<IpAddr>,
}

impl Controllers {
    /// No controller: every PUT is refused.
    pub fn none() -> Self {
        Self::default()
    }

    /// Exactly these addresses (canonical: `::ffff:a.b.c.d` is `a.b.c.d`). No loopback check:
    /// [`Controllers::parse_site`] makes it for the site file; in-process tests use loopback.
    pub fn from_ips(addrs: impl IntoIterator<Item = IpAddr>) -> Self {
        Controllers {
            addrs: addrs.into_iter().map(|a| a.to_canonical()).collect(),
        }
    }

    pub fn addrs(&self) -> &[IpAddr] {
        &self.addrs
    }

    pub fn is_empty(&self) -> bool {
        self.addrs.is_empty()
    }

    /// May `peer` (the TCP peer of the request) PUT?
    pub fn allows(&self, peer: IpAddr) -> bool {
        self.addrs.contains(&peer.to_canonical())
    }

    /// Parse a site file's text. Every entry must be one IP address (no name, no range); a
    /// loopback or unspecified address is refused, because the box's nginx and cloudflared reach
    /// the hub from loopback: listing it would open the PUT to everyone they forward. One bad
    /// entry refuses the whole file (the caller then allows no one).
    pub fn parse_site(text: &str) -> anyhow::Result<Self> {
        let site: SiteToml =
            toml::from_str(text).map_err(|e| anyhow::anyhow!("parse the site file: {e}"))?;
        let mut addrs = Vec::new();
        for entry in site.control.map(|c| c.controllers).unwrap_or_default() {
            let ip: IpAddr = entry.trim().parse().map_err(|_| {
                anyhow::anyhow!("control.controllers: {entry:?} is not an IP address")
            })?;
            let ip = ip.to_canonical();
            if ip.is_loopback() || ip.is_unspecified() {
                anyhow::bail!(
                    "control.controllers: {ip} is refused (the box's own proxies reach the hub from loopback)"
                );
            }
            if !addrs.contains(&ip) {
                addrs.push(ip);
            }
        }
        Ok(Controllers { addrs })
    }

    /// Read the site file at start and log once what was read. A missing file = no controller
    /// (info); an unreadable or invalid one = no controller (error, so a typo never opens it).
    pub fn load_site(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => match Self::parse_site(&text) {
                Ok(c) => {
                    tracing::info!(
                        site_file = %path.display(),
                        controllers = c.addrs.len(),
                        addrs = ?c.addrs,
                        "config: site file read, PUT /api/config allowed from {} controller(s)",
                        c.addrs.len()
                    );
                    c
                }
                Err(e) => {
                    tracing::error!(site_file = %path.display(), error = format!("{e:#}"), "config: site file refused, PUT /api/config is refused for everyone");
                    Self::none()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!(site_file = %path.display(), controllers = 0, "config: no site file, PUT /api/config is refused for everyone");
                Self::none()
            }
            Err(e) => {
                tracing::error!(site_file = %path.display(), error = %e, "config: site file unreadable, PUT /api/config is refused for everyone");
                Self::none()
            }
        }
    }
}

/// Logs a refused address at most once per [`REFUSAL_LOG_WINDOW`] (a client retrying in a loop
/// never floods the journal).
#[derive(Debug, Default)]
pub struct RefusalLog {
    last: Mutex<HashMap<IpAddr, Instant>>,
}

impl RefusalLog {
    /// Should a refusal of `peer` at `now` be logged? Yes the first time and once the window
    /// passed since the last logged one.
    pub fn should_log(&self, peer: IpAddr, now: Instant) -> bool {
        let peer = refusal_key(peer);
        let mut last = self.last.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(t) = last.get(&peer) {
            if now.saturating_duration_since(*t) < REFUSAL_LOG_WINDOW {
                return false;
            }
        }
        if last.len() >= REFUSAL_LOG_MAX && !last.contains_key(&peer) {
            last.retain(|_, t| now.saturating_duration_since(*t) < REFUSAL_LOG_WINDOW);
            if last.len() >= REFUSAL_LOG_MAX {
                if let Some(oldest) = last.iter().min_by_key(|(_, t)| **t).map(|(a, _)| *a) {
                    last.remove(&oldest);
                }
            }
        }
        last.insert(peer, now);
        true
    }
}

/// One slider in the config.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct LevelSetting {
    pub db: f32,
    pub muted: bool,
}

/// The pip in the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PipSetting {
    pub enabled: bool,
}

/// The `/api/config` body.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RigConfig {
    pub levels: BTreeMap<String, LevelSetting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pip: Option<PipSetting>,
}

/// The current config.
pub fn current_config(levels: &Levels) -> RigConfig {
    RigConfig {
        levels: levels
            .states()
            .into_iter()
            .map(|s| {
                (
                    s.name,
                    LevelSetting {
                        db: s.db,
                        muted: s.muted,
                    },
                )
            })
            .collect(),
        pip: config_pip(levels).map(|p| PipSetting { enabled: p.enabled }),
    }
}

/// The pip as a config field: only on a hub with listener legs AND sliders. A hub without sliders
/// never reads a stored pip at start (`main.rs` loads `levels_file` only with sliders) and has no
/// live switch on the loopback either, so a PUT there would silently revert at the next restart.
fn config_pip(levels: &Levels) -> Option<crate::pip::PipState> {
    pip_state(levels).filter(|_| !levels.is_empty())
}

/// The ETag of a config: a quoted FNV-1a 64 of its JSON (stable across builds and restarts, so
/// the same values have the same tag).
pub fn etag(config: &RigConfig) -> String {
    let body = serde_json::to_vec(config).unwrap_or_default();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in body {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("\"{h:016x}\"")
}

/// Does an `If-Match` value name `current`? A list is allowed; weak tags (`W/`) and `*` never
/// match: the contract wants the reader to have seen THIS config.
pub fn if_match_matches(if_match: &str, current: &str) -> bool {
    if_match.split(',').map(str::trim).any(|t| t == current)
}

/// A refused field: the contract's 400 `{"error": "<field> ..."}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError(pub String);

/// Check a PUT body against the hub's sliders and pip; `Ok` = what to set, every value valid.
/// Nothing is set here.
pub fn parse_put(levels: &Levels, body: &[u8]) -> Result<RigConfig, FieldError> {
    let v: Value =
        serde_json::from_slice(body).map_err(|e| FieldError(format!("body is not JSON: {e}")))?;
    let Value::Object(top) = v else {
        return Err(FieldError("body must be an object {levels, pip}".into()));
    };
    for k in top.keys() {
        if k != "levels" && k != "pip" {
            return Err(FieldError(format!("{k} is not a config field")));
        }
    }
    let Some(Value::Object(given)) = top.get("levels") else {
        return Err(FieldError(
            "levels must be an object {<slider>: {db, muted}} (PUT takes the whole config)".into(),
        ));
    };
    for name in given.keys() {
        if levels.index_of(name).is_none() {
            return Err(FieldError(format!(
                "levels.{name} is not a slider of this hub"
            )));
        }
    }
    let mut out = BTreeMap::new();
    for spec in levels.specs() {
        let name = &spec.name;
        let Some(item) = given.get(name) else {
            return Err(FieldError(format!(
                "levels.{name} is missing (PUT takes the whole config)"
            )));
        };
        let Value::Object(item) = item else {
            return Err(FieldError(format!("levels.{name} must be {{db, muted}}")));
        };
        if let Some(k) = item.keys().find(|k| *k != "db" && *k != "muted") {
            return Err(FieldError(format!(
                "levels.{name}.{k} is not a slider field"
            )));
        }
        let db = item
            .get("db")
            .and_then(Value::as_f64)
            .ok_or_else(|| FieldError(format!("levels.{name}.db must be a number (dB)")))?;
        let muted = item
            .get("muted")
            .and_then(Value::as_bool)
            .ok_or_else(|| FieldError(format!("levels.{name}.muted must be true or false")))?;
        // The range on the f64 first: a value a hair outside would round onto the edge as f32.
        let i = levels.index_of(name).unwrap_or_default();
        let in_range = db >= f64::from(spec.min_db) && db <= f64::from(spec.max_db);
        let db = db as f32;
        if !in_range || levels.check(i, db).is_err() {
            return Err(FieldError(format!(
                "levels.{name}.db {db} is outside {} .. {} dB",
                spec.min_db, spec.max_db
            )));
        }
        out.insert(name.clone(), LevelSetting { db, muted });
    }
    let has_pip = config_pip(levels).is_some();
    let pip = match (top.get("pip"), has_pip) {
        (None, false) => None,
        (Some(_), false) => return Err(FieldError(
            "pip is not a field of this hub (no alive pip switch: no listener leg or no sliders)"
                .into(),
        )),
        (None, true) => {
            return Err(FieldError(
                "pip is missing (PUT takes the whole config)".into(),
            ))
        }
        (Some(Value::Object(p)), true) => {
            if let Some(k) = p.keys().find(|k| *k != "enabled") {
                return Err(FieldError(format!("pip.{k} is not a pip field")));
            }
            let enabled = p
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| FieldError("pip.enabled must be true or false".into()))?;
            Some(PipSetting { enabled })
        }
        (Some(_), true) => return Err(FieldError("pip must be {enabled}".into())),
    };
    Ok(RigConfig { levels: out, pip })
}

/// What [`apply`] did.
#[derive(Debug)]
pub enum Applied {
    /// Set and saved (`saved` = the state file took it). `refused` names a slider `Levels::set`
    /// refused although `parse_put` had checked it (never expected: the ranges are fixed at
    /// load); the rest is applied and saved, and the answer is a 500.
    Done {
        before: RigConfig,
        after: RigConfig,
        saved: bool,
        refused: Vec<String>,
    },
    /// The `If-Match` was not the current ETag: nothing set.
    Stale { current: String },
}

/// Set a checked config if `if_match` names the current one: the ETag compared, every slider
/// set, the pip set and the state file written, all under [`Levels::writer`] (so a loopback
/// change cannot land between the check and the set), through the same calls the loopback
/// controls use. Blocking (the file write): call it off the async runtime.
pub fn apply(levels: &Levels, want: &RigConfig, if_match: &str, path: &Path) -> Applied {
    let _w = levels.writer();
    let before = current_config(levels);
    let current = etag(&before);
    if !if_match_matches(if_match, &current) {
        return Applied::Stale { current };
    }
    let mut refused = Vec::new();
    for (name, s) in &want.levels {
        // Checked in `parse_put` against the same ranges, which never change while running.
        let set = levels
            .index_of(name)
            .ok_or_else(|| anyhow::anyhow!("no slider {name}"))
            .and_then(|i| levels.set(i, s.db, s.muted));
        if let Err(e) = set {
            tracing::error!(level = %name, error = %e, "config: a checked slider value was refused");
            refused.push(name.clone());
        }
    }
    if let Some(p) = want.pip {
        levels.set_pip(p.enabled);
    }
    let saved = levels.save_after_change(path);
    Applied::Done {
        before,
        after: current_config(levels),
        saved,
        refused,
    }
}

/// The config's JSON Schema (draft 2020-12): each slider an object with its label, a `db` number
/// (unit dB, the slider's range) and a `muted` boolean; the pip's `enabled` boolean.
pub fn schema(levels: &Levels) -> Value {
    let mut props = Map::new();
    for s in levels.specs() {
        props.insert(
            s.name.clone(),
            json!({
                "type": "object",
                "title": s.label,
                "additionalProperties": false,
                "required": ["db", "muted"],
                "properties": {
                    "db": {
                        "type": "number",
                        "title": s.label,
                        "unit": "dB",
                        "minimum": s.min_db,
                        "maximum": s.max_db,
                    },
                    "muted": {"type": "boolean", "title": "Stlmené"},
                },
            }),
        );
    }
    let names: Vec<&str> = levels.specs().iter().map(|s| s.name.as_str()).collect();
    let mut top = Map::new();
    top.insert(
        "levels".into(),
        json!({
            "type": "object",
            "title": "Hlasitosti v slúchadlách strihačov",
            "additionalProperties": false,
            "required": names,
            "properties": props,
        }),
    );
    let mut required = vec!["levels"];
    if config_pip(levels).is_some() {
        required.push("pip");
        top.insert(
            "pip".into(),
            json!({
                "type": "object",
                "title": "Pípanie v slúchadlách",
                "additionalProperties": false,
                "required": ["enabled"],
                "properties": {
                    "enabled": {
                        "type": "boolean",
                        "title": "Pípanie v slúchadlách (každých 10 s)",
                    },
                },
            }),
        );
    }
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "intercom-hub",
        "type": "object",
        "additionalProperties": false,
        "required": required,
        "properties": top,
    })
}

/// What the config routes share.
#[derive(Clone)]
pub struct ConfigState {
    pub levels: Levels,
    /// Where every change is saved (the loopback controls' file).
    pub levels_file: PathBuf,
    pub controllers: Arc<Controllers>,
    pub refusals: Arc<RefusalLog>,
}

impl ConfigState {
    pub fn new(levels: Levels, levels_file: PathBuf, controllers: Controllers) -> Self {
        ConfigState {
            levels,
            levels_file,
            controllers: Arc::new(controllers),
            refusals: Arc::new(RefusalLog::default()),
        }
    }
}

/// `/api/config` (GET, PUT), `/api/schema`, `/api/sources`, merged into the main listener's router.
pub fn config_router(state: ConfigState) -> Router {
    Router::new()
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/schema", get(get_schema))
        .route("/api/sources", get(get_sources))
        .with_state(state)
}

fn error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

fn config_response(config: &RigConfig) -> Response {
    let tag = etag(config);
    let mut r = ([(header::CACHE_CONTROL, "no-store")], Json(config.clone())).into_response();
    if let Ok(v) = HeaderValue::from_str(&tag) {
        r.headers_mut().insert(header::ETAG, v);
    }
    r
}

async fn get_config(State(state): State<ConfigState>) -> Response {
    config_response(&current_config(&state.levels))
}

async fn get_schema(State(state): State<ConfigState>) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(schema(&state.levels)),
    )
        .into_response()
}

async fn get_sources() -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "errors": [] })),
    )
        .into_response()
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
}

async fn put_config(
    State(state): State<ConfigState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let headers = parts.headers;
    let agent = header_str(&headers, header::USER_AGENT.as_str()).to_string();
    let user = header_str(&headers, USER_HEADER).to_string();
    // The TCP peer only: a forwarding header is never trusted here.
    let Some(ConnectInfo(peer)) = peer else {
        tracing::warn!(user_agent = %agent, dcontroller_user = %user, "config: PUT refused, no peer address");
        return error(StatusCode::FORBIDDEN, "PUT /api/config: unknown peer");
    };
    let peer_ip = peer.ip().to_canonical();
    let proxied = PROXY_HEADERS.iter().find(|h| headers.contains_key(**h));
    if !state.controllers.allows(peer_ip) || proxied.is_some() {
        if state.refusals.should_log(peer_ip, Instant::now()) {
            tracing::warn!(
                %peer,
                user_agent = %agent,
                dcontroller_user = %user,
                controllers = state.controllers.addrs().len(),
                proxy_header = proxied.copied().unwrap_or("-"),
                "config: PUT refused, not a direct request from a controller of the site file (logged once a minute per address)"
            );
        }
        let why = match proxied {
            Some(h) => format!("PUT /api/config is refused through a proxy ({h})"),
            None => format!(
                "PUT /api/config is allowed only from the site's controllers, not {peer_ip}"
            ),
        };
        return error(StatusCode::FORBIDDEN, why);
    }
    let Some(if_match) = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
    else {
        tracing::warn!(%peer, user_agent = %agent, dcontroller_user = %user, "config: PUT refused, no If-Match");
        return error(
            StatusCode::PRECONDITION_REQUIRED,
            "If-Match is required: GET /api/config and send its ETag",
        );
    };
    // Read only now, from a controller, and bounded.
    let body = match axum::body::to_bytes(Body::new(body), MAX_PUT_BYTES).await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(%peer, user_agent = %agent, dcontroller_user = %user, error = %e, "config: PUT refused, body unreadable or too large");
            return error(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("body: larger than {MAX_PUT_BYTES} bytes or unreadable"),
            );
        }
    };
    let want = match parse_put(&state.levels, &body) {
        Ok(w) => w,
        Err(FieldError(msg)) => {
            tracing::warn!(%peer, user_agent = %agent, dcontroller_user = %user, error = %msg, "config: PUT refused");
            return error(StatusCode::BAD_REQUEST, msg);
        }
    };
    let levels = state.levels.clone();
    let path = state.levels_file.clone();
    let done = tokio::task::spawn_blocking(move || apply(&levels, &want, &if_match, &path)).await;
    match done {
        Ok(Applied::Done {
            before,
            after,
            saved,
            refused,
        }) => {
            let fmt = |c: &RigConfig| serde_json::to_string(c).unwrap_or_default();
            tracing::info!(
                %peer,
                user_agent = %agent,
                dcontroller_user = %user,
                saved,
                before = %fmt(&before),
                after = %fmt(&after),
                "config: PUT applied"
            );
            if !refused.is_empty() {
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!(
                        "levels.{} was refused after its check; the rest is applied",
                        refused.join(", levels.")
                    ),
                );
            }
            let mut r = config_response(&after);
            r.headers_mut().insert(
                SAVED_HEADER,
                HeaderValue::from_static(if saved { "true" } else { "false" }),
            );
            r
        }
        Ok(Applied::Stale { current }) => {
            tracing::info!(%peer, user_agent = %agent, dcontroller_user = %user, %current, "config: PUT refused, If-Match is stale");
            let mut r = error(
                StatusCode::PRECONDITION_FAILED,
                "If-Match is not the current ETag: the config changed, GET it again",
            );
            if let Ok(v) = HeaderValue::from_str(&current) {
                r.headers_mut().insert(header::ETAG, v);
            }
            r
        }
        Err(e) => {
            tracing::warn!(error = %e, "config: the PUT task failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "config change failed")
        }
    }
}
