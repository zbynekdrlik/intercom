//! One approval counts at every venue (intercom#115): the voucher between the venues' hubs. The
//! rules are in [`crate::phone_access::voucher`]; this is their HTTP, on the phone listener of a hub whose
//! `[phone_access]` names `other_hubs`. `404` on any other hub.
//!
//! A phone's key is a cookie of one host name, so the hub it comes to does not know it. Its way in:
//!
//! 1. It asks its own hub (`POST /api/phone/access {display, vouchers: true}`), which looks which
//!    other hubs answer (`GET /api/phone/voucher`, 204) and names them. The page never asks a hub
//!    that is down: a browser writes a failed request into its console.
//! 2. The page asks such a hub: `POST /api/phone/voucher`, cross-origin, with that hub's cookie
//!    (`SameSite=Lax` passes, all the hubs are one site) -> `{"voucher": <code> | null}`. The answer
//!    never sets a cookie: Safari would cut one from another address to 7 days.
//! 3. The page hands it to its own hub: `POST /api/phone/voucher/bring {hub, voucher}` ->
//!    `{"state": "approved", "name"}`, or `{"state": "new"}`: ask the cutter.
//! 4. For that its hub asks the issuing one, `POST /api/phone/voucher/redeem {voucher}` -> `{id,
//!    name}` or 404. Only a configured origin is ever asked, never an address from the phone.
//!
//! No voucher and no key is ever logged.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::{
    body::Bytes,
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::Deserialize;
use tokio::sync::Semaphore;

use crate::phone_access::voucher::{Vouched, Voucher};
use crate::phone_access::{now_s, PhoneAccess};
use crate::phone_access_http::{end, key_and_secure, with_key, write};
use crate::webrtc_http::{client_of, refused, Peer, PhoneApi};
use crate::webrtc_signal::{is_json_content_type, offer_rate, RateLimiter, SignalError};

/// The longest wait for one request to another hub. When the hub goes quiet in the middle, the cutter
/// is asked after two of these and the page's own 3 s (`OTHER_HUB_TIMEOUT_MS`); one that is down
/// costs one of them at most.
const HUB_TIMEOUT: Duration = Duration::from_secs(2);
/// The most of another hub's answer that is read.
const MAX_ANSWER_BYTES: usize = 1024;
/// Requests to the other hubs at once; a phone over it asks the cutter.
const MAX_REQUESTS: usize = 16;

const PROBE: &str = "/api/phone/voucher";
const REDEEM: &str = "/api/phone/voucher/redeem";

/// The other venues' hubs and the way to them; clones share the limits.
#[derive(Debug, Clone)]
pub struct OtherHubs {
    origins: Arc<[String]>,
    client: reqwest::Client,
    room: Arc<Semaphore>,
    rate: Arc<Mutex<RateLimiter>>,
}

impl OtherHubs {
    /// The hubs at `origins` (checked by the config); `None` = there are none. `max_phones` sizes
    /// the rate limit like the offer route's.
    pub fn new(origins: &[String], max_phones: usize) -> Result<Option<Self>, String> {
        if origins.is_empty() {
            return Ok(None);
        }
        let client = reqwest::Client::builder()
            .user_agent(concat!("intercom-hub/", env!("CARGO_PKG_VERSION")))
            .timeout(HUB_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("cannot build the http client for the other hubs: {e}"))?;
        let (burst, per_s) = offer_rate(max_phones);
        tracing::info!(
            ?origins,
            "phone access: an approval at these hubs counts here"
        );
        Ok(Some(OtherHubs {
            origins: origins.into(),
            client,
            room: Arc::new(Semaphore::new(MAX_REQUESTS)),
            rate: Arc::new(Mutex::new(RateLimiter::new(burst, per_s))),
        }))
    }

    /// Whether `client` may do `what` once more now; each has its own bucket.
    fn allow(&self, what: &str, client: &str) -> bool {
        let mut rate = self.rate.lock().unwrap_or_else(PoisonError::into_inner);
        rate.allow(&format!("{what} {client}"), Instant::now())
    }

    /// The request's `Origin` when it is one of the other hubs' pages.
    fn page_of(&self, headers: &HeaderMap) -> Option<HeaderValue> {
        let origin = headers.get(header::ORIGIN)?;
        let known = self
            .origins
            .iter()
            .any(|o| o.as_bytes() == origin.as_bytes());
        known.then(|| origin.clone())
    }

    /// The other hubs that answer now and give vouchers to the page at `page` (its own `Origin`).
    pub async fn answering(&self, page: Option<&HeaderValue>, client: &str) -> Vec<String> {
        let Some(page) = page.filter(|_| self.allow("ask", client)) else {
            return Vec::new();
        };
        let Ok(room) = self.room.clone().try_acquire_owned() else {
            return Vec::new();
        };
        // Held by the probes: they go on when the phone does not wait for them.
        let room = Arc::new(room);
        let probes: Vec<_> = self
            .origins
            .iter()
            .map(|origin| {
                let probe = self
                    .client
                    .get(format!("{origin}{PROBE}"))
                    .header(header::ORIGIN, page);
                let room = room.clone();
                let answer = async move {
                    let answer = probe.send().await;
                    drop(room);
                    answer
                };
                (origin, tokio::spawn(answer))
            })
            .collect();
        let mut answering = Vec::new();
        for (origin, probe) in probes {
            let why = match probe.await {
                Ok(Ok(r)) if r.status() == StatusCode::NO_CONTENT => {
                    answering.push(origin.clone());
                    continue;
                }
                Ok(Ok(r)) => format!("HTTP {}", r.status().as_u16()),
                Ok(Err(e)) => format!("{:#}", anyhow::Error::from(e.without_url())),
                Err(e) => e.to_string(),
            };
            tracing::info!(%origin, why, "phone access: the other hub gives no vouchers now");
        }
        answering
    }

    /// Have the hub at `origin` confirm a voucher; `Ok(None)` = it does not.
    async fn redeem(&self, origin: &str, voucher: &Voucher) -> Result<Option<Vouched>, String> {
        let _room = self
            .room
            .try_acquire()
            .map_err(|_| "too many requests at once")?;
        let failed = |e: reqwest::Error| format!("{:#}", anyhow::Error::from(e.without_url()));
        let mut answer = self
            .client
            .post(format!("{origin}{REDEEM}"))
            .json(&serde_json::json!({ "voucher": voucher.code() }))
            .send()
            .await
            .map_err(failed)?;
        match answer.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND => return Ok(None),
            other => return Err(format!("HTTP {}", other.as_u16())),
        }
        let mut body = Vec::new();
        while let Some(part) = answer.chunk().await.map_err(failed)? {
            if body.len() + part.len() > MAX_ANSWER_BYTES {
                return Err("its answer is too long".into());
            }
            body.extend_from_slice(&part);
        }
        serde_json::from_slice(&body)
            .map(Some)
            .map_err(|e| format!("its answer is not a phone: {e}"))
    }
}

/// The voucher routes, for the phone listener.
pub fn voucher_router() -> Router<PhoneApi> {
    Router::new()
        .route(PROBE, get(probe).post(issue))
        .route(REDEEM, post(redeem))
        .route("/api/phone/voucher/bring", post(bring))
}

/// The list and the other hubs, on a hub that has both.
fn both(api: &PhoneApi) -> Option<(&PhoneAccess, &OtherHubs)> {
    api.access.as_ref().zip(api.others.as_ref())
}

fn is_json(headers: &HeaderMap) -> bool {
    let kind = headers.get(header::CONTENT_TYPE);
    is_json_content_type(kind.and_then(|v| v.to_str().ok()))
}

fn say(body: serde_json::Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

/// Another hub looks whether its page would get an answer here.
async fn probe(State(api): State<PhoneApi>, headers: HeaderMap) -> StatusCode {
    match both(&api) {
        None => StatusCode::NOT_FOUND,
        Some((_, others)) if others.page_of(&headers).is_none() => StatusCode::FORBIDDEN,
        Some(_) => StatusCode::NO_CONTENT,
    }
}

/// The page of another hub asks for a voucher with this hub's cookie. "No" is a 200 as well: the
/// browser writes any other answer into the phone's console.
async fn issue(State(api): State<PhoneApi>, headers: HeaderMap, peer: Peer) -> Response {
    let Some((access, others)) = both(&api) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(page) = others.page_of(&headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let voucher = key_and_secure(&headers)
        .0
        .filter(|_| others.allow("issue", &client_of(&headers, peer)))
        .and_then(|key| access.issue_voucher(&key, now_s()));
    let mut answer = say(serde_json::json!({ "voucher": voucher.as_ref().map(Voucher::code) }));
    let h = answer.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, page);
    h.insert(
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    h.insert(header::VARY, HeaderValue::from_static("Origin"));
    answer
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RedeemBody {
    voucher: String,
}

/// Another hub asks whose voucher this is.
async fn redeem(
    State(api): State<PhoneApi>,
    headers: HeaderMap,
    peer: Peer,
    body: Bytes,
) -> Response {
    let Some((access, others)) = both(&api) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !is_json(&headers) {
        return refused(SignalError::UnsupportedMediaType);
    }
    if !others.allow("redeem", &client_of(&headers, peer)) {
        return refused(SignalError::RateLimited);
    }
    let phone = serde_json::from_slice::<RedeemBody>(&body)
        .ok()
        .and_then(|b| Voucher::parse(&b.voucher))
        .and_then(|v| access.redeem_voucher(&v, now_s()));
    match phone {
        Some(phone) => ([(header::CACHE_CONTROL, "no-store")], Json(phone)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BringBody {
    /// The issuing hub, one of the origins this hub named.
    hub: String,
    voucher: String,
}

/// This hub's own page brings a voucher.
async fn bring(
    State(api): State<PhoneApi>,
    headers: HeaderMap,
    peer: Peer,
    body: Bytes,
) -> Response {
    let Some((access, others)) = both(&api) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !is_json(&headers) {
        return refused(SignalError::UnsupportedMediaType);
    }
    let Ok(body) = serde_json::from_slice::<BringBody>(&body) else {
        return refused(SignalError::BadRequest("not {hub, voucher}".into()));
    };
    let client = client_of(&headers, peer);
    let (key, secure) = key_and_secure(&headers);
    let ask_the_cutter = || say(serde_json::json!({ "state": "new" }));
    let origin = others.origins.iter().find(|o| **o == body.hub);
    let (Some(key), Some(origin), Some(voucher)) = (key, origin, Voucher::parse(&body.voucher))
    else {
        return ask_the_cutter();
    };
    if !access.may_bring(Some(&key), &client, now_s()) || !others.allow("bring", &client) {
        return ask_the_cutter();
    }
    let vouched = match others.redeem(origin, &voucher).await {
        Ok(Some(vouched)) => vouched,
        Ok(None) => {
            tracing::info!(%origin, "phone access: the other hub did not confirm a voucher");
            return ask_the_cutter();
        }
        Err(why) => {
            tracing::warn!(%origin, why, "phone access: a voucher could not be checked");
            return ask_the_cutter();
        }
    };
    let admitted = match access.admit(&key, origin, &vouched, now_s()) {
        Ok(admitted) => admitted,
        Err(save) => {
            if let Some(save) = save {
                tokio::spawn(write(access.clone(), save));
            }
            return ask_the_cutter();
        }
    };
    let (access, leg) = (access.clone(), api.leg.clone());
    // In a task: the phone does not wait for the disk.
    tokio::spawn(async move {
        if let Some(leg) = leg {
            for session in admitted.end {
                end(&leg, session).await;
            }
        }
        if let Some(save) = admitted.save {
            write(access, save).await;
        }
    });
    let name = crate::webrtc_signal::clean_display(&vouched.name);
    let answer = say(serde_json::json!({ "state": "approved", "name": name }));
    with_key(answer, &key, secure)
}
