//! The cutters' level controls (intercom#34): a second HTTP listener, loopback only.
//!
//! The box's nginx and the public phone front proxy only the main listener (`:8790`), so this one
//! (`[hub] control_bind`, default `127.0.0.1:8791`) is reachable only from the strih notebook
//! itself, where the cutter's cans hang on the card: the cutter opens `http://127.0.0.1:8791/`.
//! It is served by the same accept loop as the main listener ([`crate::http_serve::serve`], the
//! Dante guard included).
//!
//! Routes: `GET /` (the Leptos UI's shell with `data-page="levels"` and the hub version,
//! intercom#48) and its files (`/intercom-ui.js`, `/intercom-ui_bg.wasm`, `/levels.css`, embedded
//! from `ui/dist` by `hub/build.rs`, see [`crate::ui_assets`]), `GET /favicon.svg`,
//! `GET /api/version`, `GET /api/levels` (every slider + the trimmed outputs' meters),
//! `PUT /api/levels/{name}` with `{"db": <f32>, "muted": <bool>}`, and the alive pip's switch
//! (intercom#36): `GET /api/pip`, `POST /api/pip` with `{"enabled": <bool>}`, and the cutter's
//! remote mic OFF (intercom#80): `POST /api/cambox/{name}/mute` with `{}` ([`crate::cambox_mute`]),
//! and the UI usage log (intercom#75): `POST /api/ui-usage` (the level page and the tray) and
//! `GET /api/ui-usage/summary` ([`crate::ui_usage_http`]).
//! `POST /api/page-trap` (intercom#111): the page's WASM module died; one log line keeps the trap.
//! `/api/access` (intercom#115): the phones the cutter approves ([`crate::phone_access_http`]).
//! A change takes effect on the next mix block (an atomic store) and is written to `levels_file`
//! atomically off the async runtime.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use std::future::Future;

use anyhow::Context as _;
use axum::{
    extract::{ConnectInfo, Path, Request, State},
    http::{header, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Json, Response},
    routing::get,
    Router,
};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::cambox_mute::{self, CameraMic, Cameras, MuteRefusal};
use crate::dante_guard::{check_bind, DanteGuard};
use crate::headset_proof::ToneRefusal;
use crate::levels::{is_loopback_host, LevelState, Levels};
use crate::matrix::Matrix;
use crate::pip::PipState;
use crate::state::HubState;
use crate::ui_usage_http::UsageApi;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const FAVICON_SVG: &str = include_str!("../../web/favicon.svg");

pub const SVG_CONTENT_TYPE: &str = "image/svg+xml";

/// The mixer page: the Leptos UI's shell naming the `levels` page, with the hub version (read
/// from the DOM after a deploy).
pub fn levels_index() -> String {
    crate::ui_assets::ui_shell(crate::ui_assets::PAGE_LEVELS)
}

/// What the control routes share.
#[derive(Clone)]
pub struct ControlState {
    pub levels: Levels,
    /// The latest hub snapshot (the outputs' `out_level_dbfs` meters).
    pub live: watch::Receiver<Arc<HubState>>,
    /// Where every change is saved.
    pub levels_file: PathBuf,
    /// The cameras the cutter can mute (intercom#80); none = no mute route answers but 404.
    pub cameras: Cameras,
}

/// One trimmed output's meter.
#[derive(Debug, Serialize)]
pub struct OutputMeter {
    pub participant: String,
    /// Peak dBFS of its mix over the last second, null before the first second.
    pub out_level_dbfs: Option<f32>,
}

/// `GET /api/levels`.
#[derive(Debug, Serialize)]
pub struct LevelsBody {
    pub version: &'static str,
    pub levels: Vec<LevelState>,
    pub outputs: Vec<OutputMeter>,
    /// The alive pip (intercom#36), additive; omitted on a hub with no listener leg.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pip: Option<PipState>,
    /// Each camera's mic (intercom#80), additive; omitted on a hub with no cambox leg.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cameras: Vec<CameraMic>,
}

/// `POST /api/cambox/{name}/mute` body: exactly `{}`. A JSON body (and so a CORS preflight the
/// routes never answer) keeps a plain cross-site form POST out, like the other routes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostMute {}

/// `POST /api/cambox/{name}/mute` answer: where the command went.
#[derive(Debug, Serialize)]
pub struct MuteAnswer {
    pub camera: String,
    pub stream: String,
    pub to: SocketAddr,
    pub sent: usize,
}

/// `POST /api/cambox/{name}/tone` answer (intercom#53): the tone started into that camera.
#[derive(Debug, Serialize)]
pub struct ToneAnswer {
    pub camera: String,
    pub seconds: u32,
}

/// `POST /api/pip` body: exactly `{"enabled": <bool>}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostPip {
    pub enabled: bool,
}

/// `GET` / `POST /api/pip` answer: the switch as it now is, and (POST) whether the state file took
/// it.
#[derive(Debug, Serialize)]
pub struct PipAnswer {
    #[serde(flatten)]
    pub pip: PipState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved: Option<bool>,
}

/// `PUT /api/levels/{name}` body. Both fields, nothing else.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutLevel {
    pub db: f32,
    pub muted: bool,
}

/// `PUT` answer: the slider as it now is, and whether the state file took it.
#[derive(Debug, Serialize)]
pub struct PutAnswer {
    #[serde(flatten)]
    pub level: LevelState,
    pub saved: bool,
}

/// `POST /api/page-trap` body (`ui/head/levels.html`).
#[derive(Debug, Deserialize)]
pub struct PageTrap {
    pub message: String,
    /// The page reloads itself now; false = it gave up after 3 reloads in 60 s.
    pub reloading: bool,
}

/// The longest trap text (error + stack) the log keeps.
const MAX_TRAP_CHARS: usize = 500;

/// Log the level page's WASM trap: the reload removes the only other evidence.
async fn post_page_trap(Json(t): Json<PageTrap>) -> StatusCode {
    let words: Vec<&str> = t.message.split_whitespace().collect();
    let message: String = words
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TRAP_CHARS)
        .collect();
    tracing::warn!(
        reloading = t.reloading,
        %message,
        "level controls: the page's WASM module trapped"
    );
    StatusCode::NO_CONTENT
}

pub fn control_router(state: ControlState) -> Router {
    control_router_with_usage(state, None)
}

/// [`control_router`] plus the usage log's ingest and summary (intercom#75,
/// [`crate::ui_usage_http`]), under the same loopback guard.
pub fn control_router_with_usage(state: ControlState, usage: Option<UsageApi>) -> Router {
    control_router_with(state, usage, None)
}

/// The phones the cutter approves, and the leg their sessions run on (intercom#115).
pub type CutterAccess = (
    crate::phone_access::PhoneAccess,
    Option<crate::webrtc_leg::WebrtcHandle>,
);

/// Everything the control listener can carry, under the same loopback guard.
pub fn control_router_with(
    state: ControlState,
    usage: Option<UsageApi>,
    access: Option<CutterAccess>,
) -> Router {
    let access_routes = access
        .map_or_else(crate::phone_access_http::no_access_router, |(a, leg)| {
            crate::phone_access_http::control_access_router(a, leg)
        });
    let usage_routes = usage.map_or_else(Router::new, crate::ui_usage_http::control_usage_router);
    crate::ui_assets::ui_routes(crate::ui_assets::PAGE_LEVELS)
        .merge(usage_routes)
        .merge(access_routes)
        .route("/favicon.svg", get(favicon))
        .route("/api/version", get(version))
        .route("/api/levels", get(get_levels))
        .route("/api/levels/:name", axum::routing::put(put_level))
        .route("/api/pip", get(get_pip).post(post_pip))
        .route(
            "/api/cambox/:name/mute",
            axum::routing::post(post_cambox_mute),
        )
        .route(
            "/api/cambox/:name/tone",
            axum::routing::post(post_cambox_tone),
        )
        .route("/api/page-trap", axum::routing::post(post_page_trap))
        .layer(middleware::from_fn(loopback_host_only))
        .with_state(state)
}

/// Refuse (403) a request whose `Host` / authority, or `Origin` when it has one, is not the
/// loopback itself. Loopback binding keeps other machines out; this keeps out a web page in the
/// notebook's own browser that re-binds its DNS name to 127.0.0.1 (DNS rebinding) and would
/// otherwise be same-origin with the sliders.
async fn loopback_host_only(req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_string)
        .or_else(|| req.uri().authority().map(|a| a.as_str().to_string()));
    let host_ok = host.as_deref().is_some_and(is_loopback_host);
    let origin_ok = match req.headers().get(header::ORIGIN) {
        None => true,
        Some(o) => o
            .to_str()
            .ok()
            .and_then(|o| o.strip_prefix("http://"))
            .is_some_and(is_loopback_host),
    };
    if host_ok && origin_ok {
        return next.run(req).await;
    }
    tracing::warn!(
        host = host.as_deref().unwrap_or("-"),
        origin = ?req.headers().get(header::ORIGIN),
        path = %req.uri().path(),
        "level controls: refused a request not addressed to the loopback"
    );
    (
        StatusCode::FORBIDDEN,
        "the level controls answer only http://127.0.0.1 / localhost",
    )
        .into_response()
}

/// Start the loopback level controls. A wrong `control_bind` (not loopback, or refused by the Dante
/// guard) is a config error and stops the hub at start, like every other bind's; a failed bind
/// (e.g. a port another process holds) is logged and the hub runs on without sliders: the sliders
/// are a convenience, the audio is not (review finding, intercom#34). `Ok(Some(addr))` serving,
/// `Ok(None)` not started.
#[allow(clippy::too_many_arguments)]
pub async fn start_level_controls(
    matrix: &Matrix,
    dante_guard: &Arc<DanteGuard>,
    live: watch::Receiver<Arc<HubState>>,
    levels_file: PathBuf,
    cameras: Cameras,
    usage: Option<UsageApi>,
    access: Option<CutterAccess>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<Option<SocketAddr>> {
    let addr = crate::levels::check_control_bind(&matrix.hub.control_bind)?;
    check_bind(dante_guard, "control_bind", addr)?;
    let state = ControlState {
        levels: matrix.levels.clone(),
        live,
        levels_file,
        cameras,
    };
    match spawn_level_controls(addr, dante_guard, state, usage, access, shutdown).await {
        Ok(()) => Ok(Some(addr)),
        Err(e) => {
            tracing::error!(
                error = format!("{e:#}"),
                "level controls NOT started: the hub runs on without the cutters' sliders"
            );
            Ok(None)
        }
    }
}

/// Bind `addr` and serve the loopback level controls beside the main listener, through the same
/// Dante-guarded accept loop. [`start_level_controls`] checks the address first and keeps the hub
/// running when the bind fails.
async fn spawn_level_controls(
    addr: SocketAddr,
    dante_guard: &Arc<DanteGuard>,
    state: ControlState,
    usage: Option<UsageApi>,
    access: Option<CutterAccess>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind the level controls {addr}"))?;
    tracing::info!(
        %addr,
        sliders = state.levels.len(),
        cameras = state.cameras.legs().len(),
        levels_file = %state.levels_file.display(),
        usage_log = usage.is_some(),
        "level controls listening (loopback only)"
    );
    let router = control_router_with(state, usage, access);
    let guard = dante_guard.clone();
    tokio::spawn(async move {
        if let Err(e) = crate::http_serve::serve(listener, router, guard, shutdown).await {
            tracing::warn!(error = %e, "level controls: the listener ended");
        }
    });
    Ok(())
}

async fn favicon() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, SVG_CONTENT_TYPE)], FAVICON_SVG)
}

async fn version() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "version": VERSION }))
}

/// The body of `GET /api/levels` for the current values and snapshot.
pub fn levels_body(levels: &Levels, snapshot: &HubState) -> LevelsBody {
    let outputs = levels
        .specs()
        .iter()
        .map(|s| s.dst_name.clone())
        .fold(Vec::<String>::new(), |mut acc, n| {
            if !acc.contains(&n) {
                acc.push(n);
            }
            acc
        })
        .into_iter()
        .map(|participant| {
            let out_level_dbfs = snapshot
                .participants
                .iter()
                .find(|p| p.name == participant)
                .and_then(|p| p.out_level_dbfs);
            OutputMeter {
                participant,
                out_level_dbfs,
            }
        })
        .collect();
    LevelsBody {
        version: VERSION,
        levels: levels.states(),
        outputs,
        pip: pip_state(levels),
        cameras: Vec::new(),
    }
}

async fn get_levels(State(state): State<ControlState>) -> Response {
    let snapshot = state.live.borrow().clone();
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(LevelsBody {
            cameras: state.cameras.mics(&snapshot),
            ..levels_body(&state.levels, &snapshot)
        }),
    )
        .into_response()
}

async fn put_level(
    State(state): State<ControlState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    Path(name): Path<String>,
    body: Result<Json<PutLevel>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let peer = peer.map_or_else(|| "unknown".to_string(), |ConnectInfo(a)| a.to_string());
    let Some(i) = state.levels.index_of(&name) else {
        tracing::warn!(level = %name, %peer, "level change refused: no such slider");
        return (StatusCode::NOT_FOUND, format!("no level slider '{name}'")).into_response();
    };
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(level = %name, %peer, error = %e.body_text(), "level change refused: bad body");
            return (
                StatusCode::BAD_REQUEST,
                format!(
                    "level '{name}': body must be {{\"db\": <number>, \"muted\": <bool>}}: {}",
                    e.body_text()
                ),
            )
                .into_response();
        }
    };
    let levels = state.levels.clone();
    let path = state.levels_file.clone();
    // The store and its file write happen under the writer lock, off the async runtime: two
    // changes land in the file in the order they took effect.
    let done = tokio::task::spawn_blocking(move || {
        let _w = levels.writer();
        let change = levels.set(i, req.db, req.muted)?;
        let saved = levels.save_after_change(&path);
        let level = levels.states().swap_remove(i);
        anyhow::Ok((change, level, saved))
    })
    .await;
    match done {
        Ok(Ok((change, level, saved))) => {
            tracing::info!(
                "level {name} {:+.1} -> {:+.1} dB (muted={}) from {peer}",
                change.old_db,
                change.db,
                change.muted
            );
            Json(PutAnswer { level, saved }).into_response()
        }
        Ok(Err(e)) => {
            tracing::warn!(level = %name, %peer, error = %e, "level change refused");
            (StatusCode::BAD_REQUEST, e.to_string()).into_response()
        }
        Err(e) => {
            tracing::warn!(level = %name, error = %e, "level change task failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "level change failed").into_response()
        }
    }
}

/// The pip's state, `None` on a hub with no listener leg (nothing to switch).
pub fn pip_state(levels: &Levels) -> Option<PipState> {
    let pip = levels.pip();
    (pip.legs() > 0).then(|| pip.state())
}

fn no_pip() -> Response {
    (
        StatusCode::NOT_FOUND,
        "this hub has no listener leg, so no alive pip",
    )
        .into_response()
}

async fn get_pip(State(state): State<ControlState>) -> Response {
    match pip_state(&state.levels) {
        Some(pip) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(PipAnswer { pip, saved: None }),
        )
            .into_response(),
        None => no_pip(),
    }
}

/// Turn the alive pip on or off for every listener at once (intercom#36): it takes effect on the
/// next mix block, is stored in `levels_file` beside the sliders, and is logged once per change
/// with the peer, like a slider.
async fn post_pip(
    State(state): State<ControlState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    body: Result<Json<PostPip>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let peer = peer.map_or_else(|| "unknown".to_string(), |ConnectInfo(a)| a.to_string());
    if pip_state(&state.levels).is_none() {
        tracing::warn!(%peer, "alive pip change refused: this hub has no listener leg");
        return no_pip();
    }
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(%peer, error = %e.body_text(), "alive pip change refused: bad body");
            return (
                StatusCode::BAD_REQUEST,
                format!(
                    "pip: body must be {{\"enabled\": <bool>}}: {}",
                    e.body_text()
                ),
            )
                .into_response();
        }
    };
    let levels = state.levels.clone();
    let path = state.levels_file.clone();
    // The store and its file write under the writer lock, off the async runtime (like a slider).
    let done = tokio::task::spawn_blocking(move || {
        let _w = levels.writer();
        let old = levels.set_pip(req.enabled);
        let saved = levels.save_after_change(&path);
        (old, levels.pip().state(), saved)
    })
    .await;
    match done {
        Ok((old, pip, saved)) => {
            let word = |on: bool| if on { "on" } else { "off" };
            if old == pip.enabled {
                tracing::debug!(enabled = pip.enabled, %peer, "alive pip unchanged");
            } else {
                tracing::info!(
                    legs = pip.legs,
                    saved,
                    "alive pip {} -> {} from {peer}",
                    word(old),
                    word(pip.enabled)
                );
            }
            Json(PipAnswer {
                pip,
                saved: Some(saved),
            })
            .into_response()
        }
        Err(e) => {
            tracing::warn!(error = %e, "alive pip change task failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "pip change failed").into_response()
        }
    }
}

/// The cutter switches one cameraman's mic OFF (intercom#80): the TEXT `mute` command to the
/// camera's current return address, [`cambox_mute::MUTE_REPEATS`] copies. 404 for an unknown
/// camera, 503 while its address is unknown, 400 for a body other than `{}`, 502 when the send
/// fails. Every use is logged at info with the peer, the camera and where it went.
async fn post_cambox_mute(
    State(state): State<ControlState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    Path(name): Path<String>,
    body: Result<Json<PostMute>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let peer = peer.map_or_else(|| "unknown".to_string(), |ConnectInfo(a)| a.to_string());
    if let Err(e) = body {
        tracing::warn!(camera = %name, %peer, error = %e.body_text(), "cambox mute refused: bad body");
        return (
            StatusCode::BAD_REQUEST,
            format!("mute '{name}': body must be {{}}: {}", e.body_text()),
        )
            .into_response();
    }
    let target = match state.cameras.target(&name) {
        Ok(t) => t,
        Err(MuteRefusal::Unknown) => {
            tracing::warn!(camera = %name, %peer, "cambox mute refused: no such camera");
            return (
                StatusCode::NOT_FOUND,
                format!("no camera '{name}' on this hub"),
            )
                .into_response();
        }
        Err(MuteRefusal::Unresolved) => {
            tracing::warn!(camera = %name, %peer, "cambox mute refused: the camera's address is unknown");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("camera '{name}': its address is unknown (it never sent and its host does not resolve)"),
            )
                .into_response();
        }
    };
    let id = cambox_mute::command_id();
    match cambox_mute::send_mute(
        &target,
        id,
        cambox_mute::MUTE_REPEATS,
        cambox_mute::MUTE_GAP,
    )
    .await
    {
        Ok(sent) => {
            tracing::info!(
                camera = %target.name,
                to = %target.addr,
                stream = %target.stream,
                id,
                sent,
                "cambox mic switched OFF by the cutter from {peer}"
            );
            Json(MuteAnswer {
                camera: target.name,
                stream: target.stream,
                to: target.addr,
                sent,
            })
            .into_response()
        }
        Err(e) => {
            tracing::warn!(camera = %target.name, to = %target.addr, %peer, error = %e, "cambox mute: the send failed");
            (
                StatusCode::BAD_GATEWAY,
                format!("camera '{name}': the mute command could not be sent: {e}"),
            )
                .into_response()
        }
    }
}

/// The headset test tone (intercom#53, camera-box's point 3): [`crate::headset_proof::TONE_SECONDS`]
/// of a tone into THIS camera's headset only, never into any program, phone or other camera; only
/// on this request (the operator's button or the pre-event check). 200 `{camera, seconds}`, 404 an
/// unknown camera, 409 while another tone plays, 400 a body other than `{}`. Logged at info with
/// the peer. The result shows on `GET /api/levels` `cameras[].headset.tone`.
async fn post_cambox_tone(
    State(state): State<ControlState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    Path(name): Path<String>,
    body: Result<Json<PostMute>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let peer = peer.map_or_else(|| "unknown".to_string(), |ConnectInfo(a)| a.to_string());
    if let Err(e) = body {
        tracing::warn!(camera = %name, %peer, error = %e.body_text(), "headset test tone refused: bad body");
        return (
            StatusCode::BAD_REQUEST,
            format!("tone '{name}': body must be {{}}: {}", e.body_text()),
        )
            .into_response();
    }
    let proofs = state.cameras.proofs();
    match proofs.start_tone(&name, std::time::Instant::now()) {
        Ok(()) => {
            tracing::info!(
                camera = %name,
                seconds = proofs.tone_seconds(),
                "headset test tone into {name}'s headset only, from {peer}"
            );
            Json(ToneAnswer {
                camera: name,
                seconds: proofs.tone_seconds(),
            })
            .into_response()
        }
        Err(ToneRefusal::Unknown) => {
            tracing::warn!(camera = %name, %peer, "headset test tone refused: no such camera");
            (
                StatusCode::NOT_FOUND,
                format!("no camera '{name}' on this hub"),
            )
                .into_response()
        }
        Err(ToneRefusal::NotReporting) => (
            StatusCode::CONFLICT,
            format!("camera '{name}' sends no headset report now (an in-program camera, or its box stopped): a test tone would prove nothing"),
        )
            .into_response(),
        Err(ToneRefusal::Busy) => (
            StatusCode::CONFLICT,
            "another headset test tone is playing; try again in a few seconds".to_string(),
        )
            .into_response(),
    }
}
