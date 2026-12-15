//! `PUT /api/state` of the rig-service contract v2 (intercom#86, dcontroller's
//! `docs/rig-service-contract.md` §3) on the cambox status listener.
//!
//! Like the hub, a change is applied by a restart: the new state is written to the config's
//! `state_file`, the answer is 202 with the status (its `state` the new one), then the service
//! exits with [`intercom_rig::RESTART_EXIT_CODE`] and the unit's `Restart=on-failure` starts it
//! again; an off service starts only its status listener (`service::run_off`), so it holds no
//! card, no UDP 6980 and no button.
//!
//! Who may write: the box itself (loopback, or the status listener's own address: mediabox's
//! machine service relays dcontroller's call) and the config's `controllers`. A request
//! through a proxy header is refused. Without a writable `state_file` every PUT is refused (400,
//! `switchable: false`). Every applied change is logged with its caller (§5).

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::put;
use axum::{Json, Router};
use intercom_rig::{parse_state_request, ChangeGate, ServiceState, StateFile};
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::config::Config;

/// How long the answer has to leave before the service exits into the new state.
pub const RESTART_DELAY: Duration = Duration::from_millis(300);
/// The largest body read.
pub const MAX_PUT_BYTES: usize = 4096;
/// Headers a proxy adds; a request carrying one is refused.
pub const PROXY_HEADERS: [&str; 5] = [
    "forwarded",
    "x-forwarded-for",
    "x-real-ip",
    "via",
    "cf-connecting-ip",
];
/// dcontroller's user, logged with each change.
pub const USER_HEADER: &str = "x-dcontroller-user";

/// The status as it is now, as JSON.
pub type StatusJson = Arc<dyn Fn() -> Value + Send + Sync>;

#[derive(Clone)]
pub struct StateApi {
    current: ServiceState,
    file: Option<StateFile>,
    controllers: Vec<IpAddr>,
    status: StatusJson,
    restart: Arc<Notify>,
    gate: Arc<ChangeGate>,
}

impl StateApi {
    pub fn new(
        config: &Config,
        current: ServiceState,
        status: StatusJson,
        restart: Arc<Notify>,
    ) -> Self {
        let mut controllers = config.controllers.clone();
        // A relay on the box that reaches the status on its own address (not loopback).
        controllers.push(config.status_bind.ip());
        Self::with(
            current,
            config.writable_state_file().map(Path::to_path_buf),
            controllers,
            status,
            restart,
        )
    }

    /// `file` = a state file the service can write (`None`: not switchable).
    pub fn with(
        current: ServiceState,
        file: Option<PathBuf>,
        controllers: Vec<IpAddr>,
        status: StatusJson,
        restart: Arc<Notify>,
    ) -> Self {
        StateApi {
            current,
            file: file.map(StateFile::new),
            controllers: controllers
                .into_iter()
                .map(|ip| ip.to_canonical())
                .collect(),
            status,
            restart,
            gate: Arc::new(ChangeGate::new()),
        }
    }

    fn allows(&self, ip: IpAddr) -> bool {
        ip.is_loopback() || self.controllers.contains(&ip)
    }
}

/// `PUT /api/state`, merged into the status listener (on and off alike).
pub fn state_router(api: StateApi) -> Router {
    Router::new()
        .route("/api/state", put(put_state))
        .with_state(api)
}

fn error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
}

fn accepted(mut status: Value, state: ServiceState) -> Response {
    if let Some(map) = status.as_object_mut() {
        map.insert("state".into(), json!(state.as_str()));
    }
    (
        StatusCode::ACCEPTED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(status),
    )
        .into_response()
}

async fn put_state(
    State(api): State<StateApi>,
    peer: Option<ConnectInfo<SocketAddr>>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let headers = parts.headers;
    let agent = header_str(&headers, header::USER_AGENT.as_str()).to_string();
    let user = header_str(&headers, USER_HEADER).to_string();
    let Some(ConnectInfo(peer)) = peer else {
        tracing::warn!("state: PUT refused, no peer address (user_agent {agent}, user {user})");
        return error(StatusCode::FORBIDDEN, "PUT /api/state: unknown peer");
    };
    let ip = peer.ip().to_canonical();
    if let Some(h) = PROXY_HEADERS.iter().find(|h| headers.contains_key(**h)) {
        tracing::warn!(
            "state: PUT from {peer} refused, proxy header {h} (user_agent {agent}, user {user})"
        );
        return error(
            StatusCode::FORBIDDEN,
            format!("PUT /api/state is refused through a proxy ({h})"),
        );
    }
    if !api.allows(ip) {
        tracing::warn!("state: PUT from {peer} refused, not the box or a configured controller (user_agent {agent}, user {user})");
        return error(
            StatusCode::FORBIDDEN,
            format!("PUT /api/state is allowed only from the box and its controllers, not {ip}"),
        );
    }
    let body = match axum::body::to_bytes(Body::new(body), MAX_PUT_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!("body: larger than {MAX_PUT_BYTES} bytes or unreadable"),
            )
        }
    };
    let want = match parse_state_request(&body) {
        Ok(w) => w,
        Err(msg) => {
            tracing::warn!("state: PUT from {peer} refused: {msg} (user {user})");
            return error(StatusCode::BAD_REQUEST, msg);
        }
    };
    let Some(file) = api.file.clone() else {
        tracing::warn!("state: PUT from {peer} refused, no state_file: the service is not switchable (user {user})");
        return error(
            StatusCode::BAD_REQUEST,
            "this service is not switchable: its config has no writable state_file",
        );
    };
    if !api.gate.try_begin() {
        tracing::warn!("state: PUT from {peer} refused, another change is applying (user {user})");
        return error(
            StatusCode::CONFLICT,
            "another state change is applying; read /api/status after the restart",
        );
    }
    if want == api.current {
        api.gate.end();
        tracing::info!(
            "state: PUT from {peer} asked {} the service already runs in, nothing to apply (user {user})",
            want.as_str()
        );
        return accepted((api.status)(), want);
    }
    let path = file.path().display().to_string();
    match tokio::task::spawn_blocking(move || file.save(want)).await {
        Ok(Ok(None)) => {}
        Ok(Ok(Some(warning))) => tracing::warn!("state: {warning}"),
        Ok(Err(e)) => {
            api.gate.end();
            tracing::error!("state: PUT from {peer} failed, {path} not written: {e}; the service keeps running as before (user {user})");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the state file was not written: {e}"),
            );
        }
        Err(e) => {
            api.gate.end();
            tracing::error!("state: PUT from {peer} failed, the write task ended: {e}");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the state write did not finish",
            );
        }
    }
    tracing::info!(
        "state: change applied {} -> {} by {peer} (user {user}, user_agent {agent}), written to {path}; the service restarts into it",
        api.current.as_str(),
        want.as_str()
    );
    let restart = api.restart.clone();
    tokio::spawn(async move {
        tokio::time::sleep(RESTART_DELAY).await;
        restart.notify_one();
    });
    accepted((api.status)(), want)
}
