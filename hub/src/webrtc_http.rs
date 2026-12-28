//! The phone signalling routes of the in-hub WebRTC leg (intercom#42), merged into the hub's
//! router next to `crate::http::router`:
//!
//! - `GET /api/phone` -> `{"transport": "webrtc"}`, always: the only transport since Janus was
//!   removed in 1.9.43 (the page no longer asks; kept for a page from before 1.9.43 still open on a
//!   phone, and for the box checks). A hub without the webrtc leg answers an offer 503;
//! - `POST /api/phone/access {display}`: may this phone join (`crate::phone_access_http`);
//! - `/api/phone/voucher...`: another venue's approval counts here (`crate::phone_voucher_http`);
//! - `POST /api/phone/offer {sdp, display, replaces?}` -> `{id, sdp}` (403 not approved by the
//!   cutter (intercom#115), 415 not JSON, 429 rate
//!   limited, 413 too large, 400 bad body / offer, 503 no slot or no webrtc leg);
//! - `POST /api/phone/<id>/display {display}` -> 204 (415, 404 unknown id);
//! - `POST /api/phone/<id>/page {visible, seq}` -> 204 (intercom#36: the page was hidden or is back),
//!   also for an id the hub already dropped; 415, 400;
//! - `DELETE /api/phone/<id>` -> 204, also for an id the hub already dropped (the page never logs
//!   a 404 for a phone that left by itself); `?gave_up=true` = the page tore a broken session down
//!   and tries again (intercom#36), logged as `gave up`, not `left`.
//!
//! The route is public (cloudflared, no credential), so an offer is checked in the cheapest order:
//! the content type (a page elsewhere cannot send JSON without a CORS preflight, and the hub
//! answers none), the body limit, the slot on the media task (a reconnect needs none of the caps;
//! a fresh offer needs a token from its client's bucket and room under the pending caps), and only
//! then the SDP parse, the DTLS certificate and the answer, on the blocking pool. Every refusal is
//! counted on `/api/state`; a warning names the count at most every 10 s.

use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::{
    body::Bytes,
    extract::{ConnectInfo, DefaultBodyLimit, Path, RawQuery, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{delete, get, post},
    Extension, Router,
};

use crate::phone_access::{now_s, DeviceKey, PhoneAccess};
use crate::phone_access_http::{joined, key_and_secure, with_key, write};
use crate::phone_voucher_http::{voucher_router, OtherHubs};
use crate::webrtc_leg::WebrtcHandle;
use crate::webrtc_signal::{
    client_key, is_json_content_type, offer_rate, parse_display_body, parse_offer_body,
    parse_page_body, PhoneId, RateLimiter, RefusalLog, SignalError, MAX_SIGNAL_BODY_BYTES,
    TRANSPORT_WEBRTC,
};

/// The offer route's guards: the per-client rate limit and the refusal log.
#[derive(Debug)]
pub struct OfferGuard {
    pub rate: RateLimiter,
    pub log: RefusalLog,
}

/// The routes' state: the network task's handle (`None` on a hub without the webrtc leg) and the
/// offer guards.
#[derive(Clone, Debug)]
pub struct PhoneApi {
    pub leg: Option<WebrtcHandle>,
    pub guard: Arc<Mutex<OfferGuard>>,
    /// The phones the cutter approved (intercom#115); `None` = every phone joins.
    pub access: Option<PhoneAccess>,
    /// The other venues' hubs, whose approval counts here too.
    pub others: Option<OtherHubs>,
}

impl PhoneApi {
    /// The routes for `leg`, with the offer rate limit sized for its slots (`offer_rate`).
    pub fn new(leg: Option<WebrtcHandle>) -> Self {
        let max = leg.as_ref().map_or(0, |l| l.shared.max_phones);
        let (burst, per_s) = offer_rate(max);
        Self::with_rate(leg, RateLimiter::new(burst, per_s))
    }

    /// The routes with a given rate limiter (the tests use their own).
    pub fn with_rate(leg: Option<WebrtcHandle>, rate: RateLimiter) -> Self {
        PhoneApi {
            leg,
            guard: Arc::new(Mutex::new(OfferGuard {
                rate,
                log: RefusalLog::default(),
            })),
            access: None,
            others: None,
        }
    }

    /// Only phones on this list join.
    pub fn with_access(self, access: Option<PhoneAccess>) -> Self {
        PhoneApi { access, ..self }
    }

    /// An approval at these hubs counts here too.
    pub fn with_others(self, others: Option<OtherHubs>) -> Self {
        PhoneApi { others, ..self }
    }
}

/// The phone signalling routes.
pub fn phone_router(api: PhoneApi) -> Router {
    Router::new()
        .route("/api/phone", get(transport))
        .route("/api/phone/access", post(access))
        .route("/api/phone/offer", post(offer))
        .route("/api/phone/:id/display", post(display))
        .route("/api/phone/:id/page", post(page))
        .route("/api/phone/:id", delete(leave))
        .merge(voucher_router())
        // One byte over the limit is enough for parse_* to answer 413 instead of axum's own.
        .layer(DefaultBodyLimit::max(MAX_SIGNAL_BODY_BYTES + 1))
        .with_state(api)
}

/// The JSON `GET /api/phone` answers: always the in-hub WebRTC leg.
pub fn transport_json() -> serde_json::Value {
    serde_json::json!({ "transport": TRANSPORT_WEBRTC })
}

pub(crate) fn refused(e: SignalError) -> Response {
    let status = StatusCode::from_u16(e.status()).unwrap_or(StatusCode::BAD_REQUEST);
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "error": e.to_string() })),
    )
        .into_response()
}

async fn transport() -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(transport_json()),
    )
        .into_response()
}

/// Count a refused offer; at most every 10 s one warning with the count since the last.
fn count_refusal(api: &PhoneApi, leg: &WebrtcHandle, e: &SignalError, client: &str) {
    leg.shared.offers_refused.fetch_add(1, Ordering::Relaxed);
    if *e == SignalError::RateLimited {
        leg.shared
            .offers_rate_limited
            .fetch_add(1, Ordering::Relaxed);
    }
    let due = api
        .guard
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .log
        .note(Instant::now());
    if let Some(count) = due {
        tracing::warn!(
            refused_since_last_line = count,
            last_reason = %e,
            last_client = %client,
            "webrtc: phone offers refused (counted on /api/state webrtc.offers_refused)"
        );
    }
}

/// The TCP peer as `http_serve` attaches it.
pub(crate) type Peer = Option<Extension<ConnectInfo<SocketAddr>>>;

/// Who asks: the key of the rate limits.
pub(crate) fn client_of(headers: &HeaderMap, peer: Peer) -> String {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    client_key(
        text("cf-connecting-ip"),
        text("x-forwarded-for"),
        peer.map(|Extension(ConnectInfo(a))| a.ip()),
    )
}

async fn access(
    State(api): State<PhoneApi>,
    headers: HeaderMap,
    peer: Peer,
    body: Bytes,
) -> Response {
    if !is_json_content_type(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
    ) {
        return refused(SignalError::UnsupportedMediaType);
    }
    let client = client_of(&headers, peer);
    crate::phone_access_http::ask(api.access, api.others, &headers, client, &body).await
}

async fn offer(
    State(api): State<PhoneApi>,
    headers: HeaderMap,
    peer: Peer,
    body: Bytes,
) -> Response {
    let Some(leg) = api.leg.clone() else {
        return refused(SignalError::Unavailable);
    };
    let header_str = |name: header::HeaderName| headers.get(name).and_then(|v| v.to_str().ok());
    let client = client_of(&headers, peer);
    let (key, secure) = key_and_secure(&headers);
    let approved = api
        .access
        .as_ref()
        .is_none_or(|a| a.may_join(key.as_ref(), &client, now_s()));
    let checked = if !approved {
        Err(SignalError::NotApproved)
    } else if is_json_content_type(header_str(header::CONTENT_TYPE)) {
        parse_offer_body(&body)
    } else {
        Err(SignalError::UnsupportedMediaType)
    };
    // The bucket is only looked at here; the media task decides whether this offer is a
    // reconnect (a valid `replaces`: no token, review round 3) or a fresh one, which spends a token
    // once it gets a slot (a refused offer spends nothing).
    let has_token = api
        .guard
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .rate
        .peek(&client, Instant::now());
    let mut display = String::new();
    let result = match checked {
        Ok(req) => {
            display.clone_from(&req.display);
            let guard = api.guard.clone();
            let key = client.clone();
            let charge = move || {
                guard
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .rate
                    .spend(&key, Instant::now());
            };
            leg.offer(req, client.clone(), has_token, charge).await
        }
        Err(e) => Err(e),
    };
    match result {
        Ok(a) => {
            let answer = (
                [(header::CACHE_CONTROL, "no-store")],
                Json(serde_json::json!({ "id": a.id.to_string(), "sdp": a.sdp })),
            )
                .into_response();
            let Some(access) = api.access else {
                return answer;
            };
            // Without a key only in the learning days (a page from before intercom#115).
            let Some(key) = key.or_else(|| DeviceKey::random().ok()) else {
                return answer;
            };
            if !joined(&access, &leg, &key, display, client, a.id).await {
                return refused(SignalError::NotApproved);
            }
            with_key(answer, &key, secure)
        }
        Err(e) => {
            count_refusal(&api, &leg, &e, &client);
            refused(e)
        }
    }
}

async fn display(
    State(api): State<PhoneApi>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(leg) = api.leg else {
        return refused(SignalError::Unavailable);
    };
    if !is_json_content_type(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
    ) {
        return refused(SignalError::UnsupportedMediaType);
    }
    let Some(id) = PhoneId::parse(&id) else {
        return refused(SignalError::UnknownPhone);
    };
    let name = match parse_display_body(&body) {
        Ok(n) => n,
        Err(e) => return refused(e),
    };
    match leg.set_display(id, name.clone()).await {
        Ok(()) => {
            // The cutter's list shows the name the phone has now.
            if let Some(access) = api.access {
                if let Some(save) = access.rename(id, &name, now_s()) {
                    write(access, save).await;
                }
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => refused(e),
    }
}

async fn page(
    State(api): State<PhoneApi>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(leg) = api.leg else {
        return refused(SignalError::Unavailable);
    };
    if !is_json_content_type(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
    ) {
        return refused(SignalError::UnsupportedMediaType);
    }
    let said = match parse_page_body(&body) {
        Ok(v) => v,
        Err(e) => return refused(e),
    };
    // Like the leave: an id the hub does not know gives the page nothing to act on.
    let Some(id) = PhoneId::parse(&id) else {
        return StatusCode::NO_CONTENT.into_response();
    };
    match leg.page_visible(id, said).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => refused(e),
    }
}

/// The slot is freed whatever the query says: only an exact `gave_up=true` changes the logged reason.
async fn leave(
    State(api): State<PhoneApi>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let Some(leg) = api.leg else {
        return refused(SignalError::Unavailable);
    };
    // Not an id at all: nothing to leave, and nothing worth an error either.
    let Some(id) = PhoneId::parse(&id) else {
        return StatusCode::NO_CONTENT.into_response();
    };
    let gave_up = query.is_some_and(|q| q.split('&').any(|p| p == "gave_up=true"));
    let ended = if gave_up {
        leg.give_up(id).await
    } else {
        leg.close(id).await
    };
    match ended {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => refused(e),
    }
}
