//! `PUT /api/state` of the rig-service contract v2 (intercom#86, dcontroller's
//! `docs/rig-service-contract.md` §3): dcontroller switches the hub on or off.
//!
//! The hub applies a change by a restart (design: intercom#86 comment 7739851150): the new state is
//! written to `[hub] state_file`, the answer is 202 with the status read back (its `state` the new
//! one), and the process then exits with [`intercom_rig::RESTART_EXIT_CODE`]; the unit's
//! `Restart=on-failure` starts it again, and a hub that reads `off` starts only its API (`main.rs`
//! `run_off`). Nothing in the running hub is torn down in place, so an off hub provably holds no
//! Dante device, socket or card.
//!
//! Who may write is the same as for `PUT /api/config` (intercom#69): a direct request from one of
//! the site file's controllers, never through a proxy. Every applied change is logged with its
//! caller (§5).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::put;
use axum::{Json, Router};
use intercom_rig::{parse_state_request, ChangeGate, ServiceState, StateFile};
use serde_json::json;

use crate::config_api::{Controllers, RefusalLog, MAX_PUT_BYTES, PROXY_HEADERS, USER_HEADER};
use crate::status::HubStatus;

/// How long the answer has to leave before the process exits into the new state.
pub const RESTART_DELAY: Duration = Duration::from_millis(300);
/// The longest a requested restart waits for the server to drain: a client holding a connection
/// open (a phone's `/ws`, the endless `/interkom.mjpeg`) must never keep the hub from switching.
pub const RESTART_DEADLINE: Duration = Duration::from_secs(3);
/// The last resort after a requested restart: the drain's deadline plus the Dante device's own
/// goodbye wait (`dlink::STOP_WAIT`, 5 s) plus a margin. Only a hang past both ends it here.
pub const RESTART_BACKSTOP: Duration = Duration::from_secs(10);

/// The status as it is now (on: the live board, off: [`crate::status::off_status`]).
pub type StatusFn = Arc<dyn Fn() -> HubStatus + Send + Sync>;
/// Ends the process into the new state (`main.rs`: exit 75; tests: a counter).
pub type RestartFn = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct StateApi {
    /// The state this process runs in.
    pub current: ServiceState,
    pub file: StateFile,
    pub controllers: Controllers,
    pub status: StatusFn,
    pub restart: RestartFn,
    /// The state file's directory was writable at start (`intercom_rig::state_dir_writable`);
    /// false = every PUT 400, like a cambox without a writable `state_file`.
    pub switchable: bool,
    gate: Arc<ChangeGate>,
    refusals: Arc<RefusalLog>,
}

impl StateApi {
    /// `switchable` = the state file's directory was writable at start (`ContractConfig::switchable`,
    /// the same value `/api/status` reports): no default, so the two can never disagree.
    pub fn new(
        current: ServiceState,
        file: StateFile,
        switchable: bool,
        controllers: Controllers,
        status: StatusFn,
        restart: RestartFn,
    ) -> Self {
        StateApi {
            current,
            file,
            controllers,
            status,
            restart,
            switchable,
            gate: Arc::new(ChangeGate::new()),
            refusals: Arc::new(RefusalLog::default()),
        }
    }
}

/// `PUT /api/state`, merged into the main listener's router (on and off alike).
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

fn accepted(status: HubStatus) -> Response {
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
        tracing::warn!(user_agent = %agent, dcontroller_user = %user, "state: PUT refused, no peer address");
        return error(StatusCode::FORBIDDEN, "PUT /api/state: unknown peer");
    };
    let peer_ip = peer.ip().to_canonical();
    let proxied = PROXY_HEADERS.iter().find(|h| headers.contains_key(**h));
    if !api.controllers.allows(peer_ip) || proxied.is_some() {
        if api.refusals.should_log(peer_ip, Instant::now()) {
            tracing::warn!(
                %peer,
                user_agent = %agent,
                dcontroller_user = %user,
                controllers = api.controllers.addrs().len(),
                proxy_header = proxied.copied().unwrap_or("-"),
                "state: PUT refused, not a direct request from a controller of the site file (logged once a minute per address)"
            );
        }
        let why = match proxied {
            Some(h) => format!("PUT /api/state is refused through a proxy ({h})"),
            None => {
                format!("PUT /api/state is allowed only from the site's controllers, not {peer_ip}")
            }
        };
        return error(StatusCode::FORBIDDEN, why);
    }
    let body = match axum::body::to_bytes(Body::new(body), MAX_PUT_BYTES).await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(%peer, user_agent = %agent, dcontroller_user = %user, error = %e, "state: PUT refused, body unreadable or too large");
            return error(
                StatusCode::BAD_REQUEST,
                format!("body: larger than {MAX_PUT_BYTES} bytes or unreadable"),
            );
        }
    };
    let want = match parse_state_request(&body) {
        Ok(w) => w,
        Err(msg) => {
            tracing::warn!(%peer, user_agent = %agent, dcontroller_user = %user, error = %msg, "state: PUT refused");
            return error(StatusCode::BAD_REQUEST, msg);
        }
    };
    if !api.switchable {
        tracing::warn!(%peer, want = want.as_str(), user_agent = %agent, dcontroller_user = %user, file = %api.file.path().display(), "state: PUT refused, the hub cannot write its state file: not switchable");
        return error(
            StatusCode::BAD_REQUEST,
            format!(
                "this hub is not switchable: it cannot write {}",
                api.file.path().display()
            ),
        );
    }
    if !api.gate.try_begin() {
        tracing::warn!(%peer, user_agent = %agent, dcontroller_user = %user, want = want.as_str(), "state: PUT refused, another change is applying");
        return error(
            StatusCode::CONFLICT,
            "another state change is applying; read /api/status after the restart",
        );
    }
    if want == api.current {
        api.gate.end();
        tracing::info!(%peer, user_agent = %agent, dcontroller_user = %user, state = want.as_str(), "state: PUT asked the state the hub already runs in, nothing to apply");
        return accepted((api.status)());
    }
    let file = api.file.clone();
    let saved = tokio::task::spawn_blocking(move || file.save(want)).await;
    match saved {
        Ok(Ok(None)) => {}
        Ok(Ok(Some(warning))) => {
            tracing::warn!(%peer, file = %api.file.path().display(), "state: {warning}")
        }
        Ok(Err(e)) => {
            api.gate.end();
            tracing::error!(%peer, user_agent = %agent, dcontroller_user = %user, from = api.current.as_str(), want = want.as_str(), file = %api.file.path().display(), error = %e, "state: PUT failed, the state file was not written; the hub keeps running as before");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the state file was not written: {e}"),
            );
        }
        Err(e) => {
            api.gate.end();
            tracing::error!(%peer, error = %e, "state: PUT failed, the write task ended");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the state write did not finish",
            );
        }
    }
    tracing::info!(
        %peer,
        user_agent = %agent,
        dcontroller_user = %user,
        from = api.current.as_str(),
        to = want.as_str(),
        file = %api.file.path().display(),
        restart_in_ms = RESTART_DELAY.as_millis() as u64,
        "state: change applied, the hub restarts into it"
    );
    let mut status = (api.status)();
    status.contract.state = want;
    let restart = api.restart.clone();
    tokio::spawn(async move {
        tokio::time::sleep(RESTART_DELAY).await;
        restart();
    });
    accepted(status)
}
