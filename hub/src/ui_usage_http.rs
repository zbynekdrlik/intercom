//! The usage log's routes (intercom#75).
//!
//! - `POST /api/ui-usage` on BOTH listeners (each page posts to its own origin): a batch the page
//!   recorded, read as bytes whatever its content type (`navigator.sendBeacon` sends `text/plain`),
//!   at most [`MAX_BODY_BYTES`] (413), parsed by [`parse_batch`] for the pages this listener serves
//!   (the phone listener `phone`, the loopback one `levels` and `tray`): 400 with a fixed text,
//!   nothing stored; 429 when the listener's token bucket is empty (taken first); 503 when the writer's queue is
//!   full; 204 stored. The phone listener is public (Cloudflare), so the bucket, the body limit,
//!   the fixed pages and the store's daily caps bound what a client can make the box write.
//! - `GET /api/ui-usage/summary?days=N` (1..=400, default 400) on the loopback control listener
//!   only (under its Host / Origin guard): the [`Summary`]. A `days` out of range is a 400.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::Deserialize;

use crate::ui_usage::{
    parse_batch, parse_days, Summary, CONTROL_PAGES, INGEST_PATH, MAX_BODY_BYTES, PHONE_PAGES,
    SUMMARY_PATH,
};
use crate::ui_usage_store::UsageStore;

/// The ingest's token bucket: [`BUCKET_BURST`] batches at once, [`BUCKET_PER_S`] a second after.
/// 16 phones and the level page flushing every 10 s use under 2 a second.
pub const BUCKET_BURST: f64 = 30.0;
pub const BUCKET_PER_S: f64 = 2.0;

/// A token bucket over batches (one per listener: a page's batch is statistics, so a client that
/// empties it only costs the others their next batch, never the audio or the page).
#[derive(Debug)]
pub struct Bucket {
    tokens: f64,
    last: Option<Instant>,
}

impl Default for Bucket {
    fn default() -> Self {
        Bucket {
            tokens: BUCKET_BURST,
            last: None,
        }
    }
}

impl Bucket {
    /// Take one batch's token at `now`; false when there is none.
    pub fn take(&mut self, now: Instant) -> bool {
        if let Some(last) = self.last {
            let refill = now.saturating_duration_since(last).as_secs_f64() * BUCKET_PER_S;
            self.tokens = (self.tokens + refill).min(BUCKET_BURST);
        }
        self.last = Some(now);
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

/// One listener's ingest: the store and the pages it takes.
#[derive(Debug, Clone)]
pub struct UsageApi {
    store: UsageStore,
    pages: &'static [&'static str],
    bucket: Arc<Mutex<Bucket>>,
}

impl UsageApi {
    /// The phone listener's ingest (`page = "phone"`).
    pub fn phone(store: UsageStore) -> Self {
        Self::new(store, PHONE_PAGES)
    }

    /// The loopback control listener's ingest (`levels`, `tray`).
    pub fn control(store: UsageStore) -> Self {
        Self::new(store, CONTROL_PAGES)
    }

    fn new(store: UsageStore, pages: &'static [&'static str]) -> Self {
        UsageApi {
            store,
            pages,
            bucket: Arc::new(Mutex::new(Bucket::default())),
        }
    }
}

/// `POST /api/ui-usage` for one listener.
pub fn ingest_router<S>(api: UsageApi) -> Router<S> {
    Router::new()
        .route(INGEST_PATH, post(post_usage))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(api)
}

/// The phone listener's ingest when the hub has a store (else no route: the page's POST is a
/// 404 it ignores).
pub fn phone_ingest<S>(store: Option<UsageStore>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    store.map_or_else(Router::new, |s| ingest_router(UsageApi::phone(s)))
}

/// The control listener's usage routes: the ingest and the summary.
pub fn control_usage_router<S>(api: UsageApi) -> Router<S> {
    Router::new()
        .route(INGEST_PATH, post(post_usage))
        .route(SUMMARY_PATH, get(get_summary))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(api)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

async fn post_usage(State(api): State<UsageApi>, body: Bytes) -> Response {
    // The token first: a flood of refused bodies is bounded like one of good ones.
    let allowed = api
        .bucket
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take(Instant::now());
    if !allowed {
        tracing::debug!("ui usage: a batch over the rate, nothing stored");
        return (StatusCode::TOO_MANY_REQUESTS, "ui usage: too many batches").into_response();
    }
    let batch = match parse_batch(&body, now_ms(), api.pages) {
        Ok(b) => b,
        Err(refusal) => {
            tracing::debug!(
                bytes = body.len(),
                "ui usage: a batch was refused, nothing stored"
            );
            return (StatusCode::BAD_REQUEST, refusal).into_response();
        }
    };
    let events = batch.events.len();
    match api.store.submit(batch) {
        Ok(()) => {
            tracing::debug!(events, "ui usage: a batch taken");
            StatusCode::NO_CONTENT.into_response()
        }
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "ui usage: the writer is busy, batch dropped",
        )
            .into_response(),
    }
}

/// The query as text: parsed by [`parse_days`], so a refusal never repeats what was sent.
#[derive(Debug, Deserialize)]
pub struct SummaryQuery {
    pub days: Option<String>,
}

async fn get_summary(State(api): State<UsageApi>, Query(q): Query<SummaryQuery>) -> Response {
    let days = match parse_days(q.days.as_deref()) {
        Ok(d) => d,
        Err(refusal) => return (StatusCode::BAD_REQUEST, refusal).into_response(),
    };
    // Off the async workers: a summary over a full retention walks up to 200 000 day entries.
    let store = api.store.clone();
    match tokio::task::spawn_blocking(move || store.summary(days)).await {
        Ok(summary) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json::<Summary>(summary),
        )
            .into_response(),
        Err(e) => {
            tracing::warn!(error = %e, "ui usage: the summary could not be built");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "ui usage: the summary failed",
            )
                .into_response()
        }
    }
}
