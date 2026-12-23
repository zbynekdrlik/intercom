//! The routes of the phones' approval (intercom#115, [`crate::phone_access`]).
//!
//! Phone listener: `POST /api/phone/access {display}` -> `{"state": "approved" | "waiting" |
//! "denied" | "name"}` and the browser's key cookie. A request without the cookie only gets one (it
//! waits, the cutter is not asked), so a client that keeps no cookies never fills his screen. A
//! hub without `[phone_access]` answers `approved`.
//!
//! Loopback control listener (its Host / Origin guard included): `GET /api/access` ->
//! [`crate::phone_access::AccessView`], `GET /api/access/waiting` -> its `waiting`, `POST /api/access/{id} {"approve": <bool>}` and
//! `DELETE /api/access/{id}` -> 204, or 404 for a phone that is not there any more. Taking a phone
//! off ends its session. A hub without the table answers `GET` with `null` (the level page and the
//! tray ask every hub).

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::Deserialize;

use crate::phone_access::{now_s, Access, AccessView, DeviceKey, PhoneAccess};
use crate::webrtc_leg::WebrtcHandle;
use crate::webrtc_signal::{clean_display, parse_raw_display};

/// The request's key and whether the page is on https (cloudflared, or the box's nginx).
pub fn key_and_secure(headers: &HeaderMap) -> (Option<DeviceKey>, bool) {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let https = text("x-forwarded-proto").is_some_and(|p| p.eq_ignore_ascii_case("https"));
    (
        DeviceKey::from_cookies(text("cookie")),
        https || headers.contains_key("cf-connecting-ip"),
    )
}

/// `answer` with the browser's key cookie, given out or renewed.
pub fn with_key(mut answer: Response, key: &DeviceKey, secure: bool) -> Response {
    if let Ok(v) = HeaderValue::from_str(&key.set_cookie(secure)) {
        answer.headers_mut().append(header::SET_COOKIE, v);
    }
    answer
}

/// Run a list change (it may write the file) off the async workers.
pub async fn off_workers<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    match tokio::task::spawn_blocking(f).await {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::error!(error = %e, "phone access: the list task failed");
            None
        }
    }
}

/// The page's question, already checked for its content type; `client` as the offer route's.
pub async fn ask(
    access: Option<PhoneAccess>,
    headers: &HeaderMap,
    client: String,
    body: &Bytes,
) -> Response {
    let raw = match parse_raw_display(body) {
        Ok(d) => d,
        Err(e) => return crate::webrtc_http::refused(e),
    };
    let say = |state: Access| {
        (
            [(header::CACHE_CONTROL, "no-store")],
            Json(serde_json::json!({ "state": state })),
        )
            .into_response()
    };
    let Some(access) = access else {
        return say(Access::Approved);
    };
    let (key, secure) = key_and_secure(headers);
    let Some(key) = key else {
        return match DeviceKey::random() {
            Ok(k) => {
                let learning = access.may_join(None, now_s());
                let state = if learning {
                    Access::Approved
                } else {
                    Access::Waiting
                };
                with_key(say(state), &k, secure)
            }
            Err(e) => {
                tracing::error!(error = %e, "phone access: no random key");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        };
    };
    let name = if raw.trim().is_empty() {
        String::new()
    } else {
        clean_display(&raw)
    };
    let state = access.ask(&key, &name, &client, now_s());
    with_key(say(state), &key, secure)
}

#[derive(Clone)]
struct Control {
    access: PhoneAccess,
    leg: Option<WebrtcHandle>,
}

/// The one route of a hub that lets every phone in.
pub fn no_access_router<S: Clone + Send + Sync + 'static>() -> Router<S> {
    let none = |v: serde_json::Value| get(move || async move { Json(v) });
    Router::new()
        .route("/api/access", none(serde_json::Value::Null))
        .route("/api/access/waiting", none(serde_json::json!([])))
}

/// The cutter's routes for the control listener.
pub fn control_access_router<S>(access: PhoneAccess, leg: Option<WebrtcHandle>) -> Router<S> {
    Router::new()
        .route("/api/access", get(list))
        .route("/api/access/waiting", get(waiting))
        .route("/api/access/:id", post(decide).delete(remove))
        .with_state(Control { access, leg })
}

async fn list(State(c): State<Control>) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json::<AccessView>(c.access.view(now_s())),
    )
        .into_response()
}

/// Only the open questions: what the tray reads every 2 s.
async fn waiting(State(c): State<Control>) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(c.access.view(now_s()).waiting),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    approve: bool,
}

fn done(found: Option<bool>) -> Response {
    match found {
        Some(true) => StatusCode::NO_CONTENT,
        Some(false) => StatusCode::NOT_FOUND,
        None => StatusCode::INTERNAL_SERVER_ERROR,
    }
    .into_response()
}

async fn decide(
    State(c): State<Control>,
    Path(id): Path<String>,
    Json(d): Json<Decision>,
) -> Response {
    done(off_workers(move || c.access.decide(&id, d.approve, now_s())).await)
}

async fn remove(State(c): State<Control>, Path(id): Path<String>) -> Response {
    let access = c.access.clone();
    let removed = off_workers(move || access.remove(&id, now_s())).await;
    if let (Some(Some(Some(session))), Some(leg)) = (&removed, &c.leg) {
        if let Err(e) = leg.close(*session).await {
            tracing::warn!(error = %e, "phone access: the session of a phone taken off");
        }
    }
    done(removed.map(|r| r.is_some()))
}
