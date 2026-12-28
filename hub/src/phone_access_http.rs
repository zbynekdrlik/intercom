//! The routes of the phones' approval (intercom#115, [`crate::phone_access`]).
//!
//! Phone listener: `POST /api/phone/access {display}` -> `{"state": "approved" | "waiting" |
//! "denied" | "name" | "new"}` and the browser's key cookie. A request without the cookie only gets
//! one (`new`, the cutter is not asked), so a client that keeps no cookies never fills his screen. A
//! hub without `[phone_access]` answers `approved`. A page that can bring another venue's voucher
//! says so (`vouchers: true`); a phone that is not let in gets `new` with `other_hubs`, the origins to
//! ask, and the cutter is not asked until the page comes without it ([`crate::phone_voucher_http`]).
//!
//! Loopback control listener (its Host / Origin guard included): `GET /api/access` ->
//! [`crate::phone_access::AccessView`], `GET /api/access/waiting` -> its `waiting`, `POST /api/access/{id} {"approve": <bool>}` and
//! `DELETE /api/access/{id}` -> 204, or 404 for a phone that is not there any more. Taking a phone
//! off ends its session. A hub without the table answers `GET` with `null` (the level page and the
//! tray ask every hub).

use std::time::Duration;

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::Deserialize;

use crate::phone_access::{
    now_s, Access, AccessView, DeviceKey, Joined, Login, PhoneAccess, Save, TakenOff,
};
use crate::phone_voucher_http::OtherHubs;
use crate::webrtc_leg::WebrtcHandle;
use crate::webrtc_signal::{clean_display, parse_access_body, AccessBody, PhoneId};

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

/// Write a changed list on a blocking thread (it syncs the disk).
pub async fn write(access: PhoneAccess, save: Save) {
    if let Err(e) = tokio::task::spawn_blocking(move || access.write(save)).await {
        tracing::error!(error = %e, "phone access: the write task failed");
    }
}

/// Store the end of the learning days when it comes.
pub async fn watch_learning(access: PhoneAccess) {
    let mut minute = tokio::time::interval(Duration::from_secs(60));
    loop {
        minute.tick().await;
        if let Some(save) = access.end_learning(now_s()) {
            write(access.clone(), save).await;
        }
    }
}

/// How long a phone met in the learning days has to connect, and how often that is looked at.
const LEARN_WAIT: Duration = Duration::from_secs(30);
const LEARN_POLL: Duration = Duration::from_millis(500);

/// An offer with `key` was answered as `session`: renew its approval, or learn the phone once it
/// is connected (an answered offer alone proves nothing). Never waits for the disk. `false` = the
/// cutter took it off meanwhile and the session is ended.
pub async fn joined(
    access: &PhoneAccess,
    leg: &WebrtcHandle,
    key: &DeviceKey,
    name: String,
    client: String,
    session: PhoneId,
) -> bool {
    let shared = leg.shared.clone();
    let live = move |id: &PhoneId| shared.connected_name(id).is_some();
    match access.login(key, &name, &client, session, &live, now_s()) {
        Ok(Login::Known(done)) => {
            tokio::spawn(settle(access.clone(), leg.clone(), done));
            true
        }
        Ok(Login::ToLearn) => {
            let (access, leg, key) = (access.clone(), leg.clone(), key.clone());
            tokio::spawn(async move {
                let until = tokio::time::Instant::now() + LEARN_WAIT;
                // The name of now: it can be typed while the phone connects.
                let name = loop {
                    if let Some(name) = leg.shared.connected_name(&session) {
                        break name;
                    }
                    if tokio::time::Instant::now() >= until {
                        return end(&leg, session).await;
                    }
                    tokio::time::sleep(LEARN_POLL).await;
                };
                match access.learn(&key, &name, &client, session, &live, now_s()) {
                    Ok(done) => settle(access, leg, done).await,
                    Err(TakenOff) => end(&leg, session).await,
                }
            });
            true
        }
        Err(TakenOff) => {
            end(leg, session).await;
            false
        }
    }
}

/// End `session`; a phone without an approval must not stay connected.
pub(crate) async fn end(leg: &WebrtcHandle, session: PhoneId) {
    if let Err(e) = leg.close(session).await {
        tracing::warn!(error = %e, "phone access: a session was not ended");
    }
}

async fn settle(access: PhoneAccess, leg: WebrtcHandle, done: Joined) {
    if let Some(session) = done.end {
        end(&leg, session).await;
    }
    if let Some(save) = done.save {
        write(access, save).await;
    }
}

/// The page's question, already checked for its content type; `client` as the offer route's.
pub async fn ask(
    access: Option<PhoneAccess>,
    others: Option<OtherHubs>,
    headers: &HeaderMap,
    client: String,
    body: &Bytes,
) -> Response {
    let AccessBody { display, vouchers } = match parse_access_body(body) {
        Ok(b) => b,
        Err(e) => return crate::webrtc_http::refused(e),
    };
    let answer = |body: serde_json::Value| {
        ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
    };
    let say = |state: Access| answer(serde_json::json!({ "state": state }));
    let Some(access) = access else {
        return say(Access::Approved);
    };
    let (key, secure) = key_and_secure(headers);
    let elsewhere = match others {
        Some(others) if vouchers && access.may_bring(key.as_ref(), &client, now_s()) => {
            others.answering(headers.get(header::ORIGIN), &client).await
        }
        _ => Vec::new(),
    };
    let go_elsewhere =
        || answer(serde_json::json!({ "state": Access::New, "other_hubs": elsewhere }));
    let Some(key) = key else {
        return match DeviceKey::random() {
            Ok(k) if !elsewhere.is_empty() => with_key(go_elsewhere(), &k, secure),
            Ok(k) => {
                let state = if access.may_join(None, &client, now_s()) {
                    Access::Approved
                } else {
                    Access::New
                };
                with_key(say(state), &k, secure)
            }
            Err(e) => {
                tracing::error!(error = %e, "phone access: no random key");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        };
    };
    if !elsewhere.is_empty() {
        return with_key(go_elsewhere(), &key, secure);
    }
    let name = if display.trim().is_empty() {
        String::new()
    } else {
        clean_display(&display)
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

async fn decide(
    State(c): State<Control>,
    Path(id): Path<String>,
    Json(d): Json<Decision>,
) -> StatusCode {
    let Some(save) = c.access.decide(&id, d.approve, now_s()) else {
        return StatusCode::NOT_FOUND;
    };
    write(c.access, save).await;
    StatusCode::NO_CONTENT
}

async fn remove(State(c): State<Control>, Path(id): Path<String>) -> StatusCode {
    let Some((sessions, save)) = c.access.remove(&id, now_s()) else {
        return StatusCode::NOT_FOUND;
    };
    // In a task: a page closed now must not stop it half way.
    let task = tokio::spawn(async move {
        if let Some(leg) = &c.leg {
            for session in sessions {
                end(leg, session).await;
            }
        }
        write(c.access, save).await;
    });
    if let Err(e) = task.await {
        tracing::error!(error = %e, "phone access: taking a phone off failed");
    }
    StatusCode::NO_CONTENT
}
