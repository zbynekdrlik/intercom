//! intercom#75: the UI usage log. The wire and its validation, the local calendar, the per-day
//! aggregate under its caps and retention, the store thread (files, replay, retention, a failing
//! directory), and the routes on a real listener (both listeners' pages, the loopback guard, the
//! body limit, the rate bucket, the summary only on the control listener).

use std::sync::Arc;
use std::time::{Duration, Instant};

use intercom_hub::dante_guard::DanteGuard;
use intercom_hub::levels_http::{control_router_with_usage, ControlState};
use intercom_hub::matrix::Matrix;
use intercom_hub::state::{HubState, RuntimeStats};
use intercom_hub::ui_usage::{
    civil_from_days, day_text, days_from_civil, local_day, month_file_last_day, month_file_name,
    oldest_kept_day, parse_batch, parse_days, retention_due, valid_control, Added, Aggregate,
    Summary, UsageBatch, UsageEvent, UsageKind, BATCH_REFUSAL, CONTROL_PAGES, DAILY_EVENT_CAP,
    DAILY_KEY_CAP, DAYS_REFUSAL, MAX_BODY_BYTES, MAX_EVENTS, MAX_EVENT_AGE_MS, PHONE_PAGES,
};
use intercom_hub::ui_usage_http::{ingest_router, Bucket, UsageApi, BUCKET_BURST};
use intercom_hub::ui_usage_store::{store_dir, UsageStore};

const DAY_MS: i64 = 86_400_000;
const NOW: i64 = 1_765_450_100_000; // 2025-12-11, after the fixture's stamps

fn ev(ts_ms: i64, page: &str, control: &str, kind: UsageKind) -> UsageEvent {
    UsageEvent {
        ts_ms,
        page: page.into(),
        control: control.into(),
        kind,
    }
}

fn body(events: &[UsageEvent]) -> Vec<u8> {
    serde_json::to_vec(&UsageBatch {
        events: events.to_vec(),
    })
    .unwrap()
}

// ---- the wire -------------------------------------------------------------------------------

#[test]
fn the_pages_wire_fixture_is_taken_as_sent() {
    // The same file the ui crate's host test pins as what the page sends (separate workspaces).
    let raw = include_bytes!("../../../tests/fixtures/ui_usage_batch.json");
    let batch = parse_batch(raw, NOW, CONTROL_PAGES).unwrap();
    assert_eq!(
        batch.events,
        vec![
            ev(
                1_765_450_000_000,
                "levels",
                "cam3:slider",
                UsageKind::Change
            ),
            ev(1_765_450_001_000, "levels", "", UsageKind::Page),
            ev(1_765_450_002_000, "levels", "pip", UsageKind::Click),
        ]
    );
    // The phone listener takes no level-page events.
    assert_eq!(parse_batch(raw, NOW, PHONE_PAGES), Err(BATCH_REFUSAL));
}

#[test]
fn a_batch_is_taken_whole_or_refused_whole() {
    let ok = ev(NOW - 5, "phone", "mic-toggle", UsageKind::Click);
    assert!(parse_batch(&body(std::slice::from_ref(&ok)), NOW, PHONE_PAGES).is_ok());
    let bad_cases: Vec<(&str, Vec<u8>)> = vec![
        ("not json", b"hello".to_vec()),
        ("no events key", b"{}".to_vec()),
        ("empty", body(&[])),
        ("too many", body(&vec![ok.clone(); MAX_EVENTS + 1])),
        (
            "foreign page",
            body(&[ev(NOW, "admin", "x", UsageKind::Click)]),
        ),
        (
            "upper case",
            body(&[ev(NOW, "phone", "Mic", UsageKind::Click)]),
        ),
        ("space", body(&[ev(NOW, "phone", "a b", UsageKind::Click)])),
        (
            "long",
            body(&[ev(NOW, "phone", &"a".repeat(65), UsageKind::Click)]),
        ),
        (
            "click without control",
            body(&[ev(NOW, "phone", "", UsageKind::Click)]),
        ),
        (
            "page with control",
            body(&[ev(NOW, "phone", "x", UsageKind::Page)]),
        ),
        (
            "older than an hour",
            body(&[ev(
                NOW - MAX_EVENT_AGE_MS - 1,
                "phone",
                "x",
                UsageKind::Click,
            )]),
        ),
        (
            "backdated 300 days (around the daily cap, into the history)",
            body(&[ev(NOW - 300 * DAY_MS, "phone", "x", UsageKind::Click)]),
        ),
        (
            "one bad among good",
            body(&[
                ok.clone(),
                ev(NOW, "phone", "<<script>>\"", UsageKind::Click),
            ]),
        ),
        (
            "unknown kind",
            br#"{"events":[{"ts_ms":1,"page":"phone","control":"x","kind":"hover"}]}"#.to_vec(),
        ),
    ];
    for (name, raw) in bad_cases {
        assert_eq!(
            parse_batch(&raw, NOW, PHONE_PAGES),
            Err(BATCH_REFUSAL),
            "{name}"
        );
    }
    let hour_old = ev(NOW - MAX_EVENT_AGE_MS, "phone", "x", UsageKind::Click);
    assert!(parse_batch(&body(&[hour_old]), NOW, PHONE_PAGES).is_ok());
    assert_eq!(
        parse_batch(&body(&vec![ok; MAX_EVENTS]), NOW, PHONE_PAGES)
            .unwrap()
            .events
            .len(),
        MAX_EVENTS
    );
}

#[test]
fn a_stamp_from_the_future_is_capped_at_the_arrival() {
    let b = parse_batch(
        &body(&[ev(NOW + 10 * DAY_MS, "tray", "open", UsageKind::Click)]),
        NOW,
        CONTROL_PAGES,
    )
    .unwrap();
    assert_eq!(b.events[0].ts_ms, NOW);
}

#[test]
fn control_names_are_the_pages_hooks_only() {
    for ok in [
        "cam3:slider",
        "mic-toggle",
        "<div>",
        "settings_open",
        "a",
        "",
    ] {
        assert!(valid_control(ok), "{ok}");
    }
    for bad in ["Cam3", "a b", "é", "a/b", "a\"", "a\n"] {
        assert!(!valid_control(bad), "{bad}");
    }
    assert!(valid_control(&"x".repeat(64)));
    assert!(!valid_control(&"x".repeat(65)));
}

#[test]
fn days_is_a_whole_number_from_1_to_400() {
    assert_eq!(parse_days(None), Ok(400));
    assert_eq!(parse_days(Some("1")), Ok(1));
    assert_eq!(parse_days(Some("400")), Ok(400));
    for bad in ["0", "401", "-1", "+5", "1.5", "", "x", " 7"] {
        assert_eq!(parse_days(Some(bad)), Err(DAYS_REFUSAL), "{bad}");
    }
}

// ---- the calendar ---------------------------------------------------------------------------

#[test]
fn the_civil_calendar_round_trips() {
    assert_eq!(days_from_civil(1970, 1, 1), 0);
    assert_eq!(days_from_civil(2000, 3, 1), 11_017);
    assert_eq!(days_from_civil(2026, 12, 11), 20_798);
    for day in -800_000..800_000i64 {
        if day % 997 != 0 && day.abs() > 3000 {
            continue;
        }
        let (y, m, d) = civil_from_days(day);
        assert_eq!(days_from_civil(y, m, d), day);
    }
    assert_eq!(day_text(days_from_civil(2024, 2, 29)), "2024-02-29");
    assert_eq!(
        month_file_name(days_from_civil(2026, 1, 31)),
        "2026-01.jsonl"
    );
    assert_eq!(
        month_file_last_day("2024-02.jsonl"),
        Some(days_from_civil(2024, 2, 29))
    );
    assert_eq!(
        month_file_last_day("2026-12.jsonl"),
        Some(days_from_civil(2026, 12, 31))
    );
    for other in [
        "2026-13.jsonl",
        "2026-1.jsonl",
        "x.jsonl",
        "2026-12.json",
        ".2026-12.jsonl",
    ] {
        assert_eq!(month_file_last_day(other), None, "{other}");
    }
    assert_eq!(oldest_kept_day(1000), 601);
    assert_eq!(retention_due(1000, 1000), None);
    assert_eq!(retention_due(1001, 1000), Some(602));
}

#[test]
fn the_local_day_moves_by_one_a_day() {
    let noon = NOW - NOW.rem_euclid(DAY_MS) + 12 * 3_600_000;
    let d = local_day(noon).unwrap();
    assert_eq!(local_day(noon + DAY_MS), Some(d + 1));
    assert_eq!(local_day(noon - DAY_MS), Some(d - 1));
    // Within a day of the UTC date whatever the box's zone.
    assert!((d - noon.div_euclid(DAY_MS)).abs() <= 1);
}

// ---- the aggregate --------------------------------------------------------------------------

#[test]
fn the_summary_counts_days_first_and_last_per_control() {
    let mut a = Aggregate::default();
    let d0 = 20_000;
    let t0 = d0 * DAY_MS;
    for (day, ts, control) in [
        (d0, t0 + 5, "cam3:mute"),
        (d0, t0 + 1, "cam3:mute"),
        (d0 + 2, t0 + 2 * DAY_MS + 9, "cam3:mute"),
        (d0 + 2, t0 + 2 * DAY_MS, "pip"),
    ] {
        assert_eq!(
            a.add(&ev(ts, "levels", control, UsageKind::Click), day),
            Added::Stored
        );
    }
    let s = Summary::of(&a, t0 + 3 * DAY_MS, d0 + 2, 3);
    assert_eq!(s.events, 4);
    assert_eq!(s.from_day, day_text(d0));
    assert_eq!(s.to_day, day_text(d0 + 2));
    assert_eq!(s.rows.len(), 2);
    let mute = &s.rows[0];
    assert_eq!(
        (mute.control.as_str(), mute.count, mute.days_used),
        ("cam3:mute", 3, 2)
    );
    assert_eq!((mute.first_ms, mute.last_ms), (t0 + 1, t0 + 2 * DAY_MS + 9));
    assert_eq!((s.rows[1].control.as_str(), s.rows[1].count), ("pip", 1));
    // A window of the last day only.
    let last = Summary::of(&a, t0 + 3 * DAY_MS, d0 + 2, 1);
    assert_eq!(last.events, 2);
    assert_eq!(last.rows[0].days_used, 1);
    // The kind is part of the key.
    a.add(&ev(t0, "levels", "cam3:mute", UsageKind::Change), d0);
    assert_eq!(Summary::of(&a, 0, d0 + 2, 3).rows.len(), 3);
}

#[test]
fn a_day_holds_at_most_its_caps() {
    let mut a = Aggregate::default();
    for i in 0..DAILY_KEY_CAP {
        assert_eq!(
            a.add(&ev(1, "phone", &format!("c{i}"), UsageKind::Click), 7),
            Added::Stored
        );
    }
    assert_eq!(
        a.add(&ev(1, "phone", "new", UsageKind::Click), 7),
        Added::TooManyKeys
    );
    assert_eq!(
        a.add(&ev(1, "phone", "c0", UsageKind::Click), 7),
        Added::Stored
    );
    assert_eq!(
        a.add(&ev(1, "phone", "new", UsageKind::Click), 8),
        Added::Stored
    );
    let mut b = Aggregate::default();
    for _ in 0..DAILY_EVENT_CAP {
        assert_eq!(
            b.add(&ev(1, "phone", "x", UsageKind::Click), 7),
            Added::Stored
        );
    }
    assert_eq!(
        b.add(&ev(1, "phone", "x", UsageKind::Click), 7),
        Added::DayFull
    );
    assert_eq!(Summary::of(&b, 0, 7, 1).events, DAILY_EVENT_CAP);
    // The caps are per page: a flood on the public phone listener never takes the cutters'.
    assert_eq!(
        b.add(&ev(1, "levels", "pip", UsageKind::Click), 7),
        Added::Stored
    );
    for i in 0..DAILY_KEY_CAP {
        assert_eq!(
            a.add(&ev(1, "levels", &format!("k{i}"), UsageKind::Click), 7),
            Added::Stored
        );
    }
    assert_eq!(
        a.add(&ev(1, "levels", "one-more", UsageKind::Click), 7),
        Added::TooManyKeys
    );
    assert_eq!(
        a.add(&ev(1, "tray", "open", UsageKind::Click), 7),
        Added::Stored
    );
}

#[test]
fn the_retention_forgets_old_days_and_refuses_them() {
    let mut a = Aggregate::default();
    for day in [10, 11, 12] {
        a.add(&ev(day * DAY_MS, "phone", "x", UsageKind::Click), day);
    }
    a.prune(11);
    assert_eq!(a.days(), vec![11, 12]);
    assert_eq!(
        a.add(&ev(0, "phone", "x", UsageKind::Click), 10),
        Added::TooOld
    );
    assert_eq!(Summary::of(&a, 0, 12, 400).events, 2);
}

// ---- the store ------------------------------------------------------------------------------

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn the_store_dir_is_beside_the_state_file() {
    assert_eq!(
        store_dir(std::path::Path::new("/var/lib/intercom-hub/levels.toml")),
        std::path::PathBuf::from("/var/lib/intercom-hub/ui-usage")
    );
    assert_eq!(
        store_dir(std::path::Path::new("levels.toml")),
        std::path::PathBuf::from("ui-usage")
    );
}

#[test]
fn the_store_appends_lines_and_reads_them_back_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ui-usage");
    let now = now_ms();
    let store = UsageStore::start(path.clone()).unwrap();
    wait_for("load", || store.loaded());
    let events = vec![
        ev(now - 2, "levels", "cam1:slider", UsageKind::Change),
        ev(now - 1, "levels", "cam1:slider", UsageKind::Change),
        ev(now, "phone", "mic-toggle", UsageKind::Click),
    ];
    store
        .submit(UsageBatch {
            events: events.clone(),
        })
        .unwrap();
    wait_for("the batch", || store.summary(1).events == 3);
    let file = path.join(month_file_name(local_day(now).unwrap()));
    // `record` counts the batch, then appends it after the aggregate's lock (no file I/O under
    // it), so the summary can read 3 before the line is on disk: wait for the file itself.
    wait_for("the month file", || {
        std::fs::read_to_string(&file).is_ok_and(|t| t.lines().count() == 3)
    });
    let lines: Vec<UsageEvent> = std::fs::read_to_string(&file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines, events);
    let first = store.summary(400);
    assert!(first.loaded);
    assert_eq!(first.rows[0].control, "cam1:slider");
    assert_eq!(first.rows[0].count, 2);
    drop(store);

    // A corrupt line and an old month next to it.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .and_then(|mut f| std::io::Write::write_all(&mut f, b"{broken\n"))
        .unwrap();
    std::fs::write(path.join("2000-01.jsonl"), b"").unwrap();
    std::fs::write(path.join("notes.txt"), b"kept").unwrap();
    let again = UsageStore::start(path.clone()).unwrap();
    wait_for("reload", || again.loaded());
    let s = again.summary(400);
    assert_eq!(s.events, 3);
    assert_eq!(s.rows, first.rows);
    assert_eq!(s.bad_lines, 1);
    assert!(
        !path.join("2000-01.jsonl").exists(),
        "a month past the retention is deleted"
    );
    assert!(
        path.join("notes.txt").exists(),
        "a file that is no month is left alone"
    );
}

#[test]
fn a_store_that_cannot_write_counts_it_and_keeps_counting_uses() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("ui-usage");
    std::fs::write(&blocker, b"a file where the dir should be").unwrap();
    let store = UsageStore::start(blocker).unwrap();
    wait_for("load", || store.loaded());
    store
        .submit(UsageBatch {
            events: vec![ev(now_ms(), "tray", "open", UsageKind::Click)],
        })
        .unwrap();
    wait_for("the write error", || store.summary(1).write_errors == 1);
    assert_eq!(store.summary(1).events, 1);
}

// ---- the routes -----------------------------------------------------------------------------

struct Hub {
    control: String,
    phone: String,
    store: UsageStore,
    _dir: tempfile::TempDir,
}

async fn serve(router: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(intercom_hub::http_serve::serve(
        listener,
        router,
        DanteGuard::new(None, Vec::new()),
        std::future::pending(),
    ));
    format!("http://{addr}")
}

async fn hub() -> Hub {
    let m = Matrix::from_toml(include_str!("../../../intercom.strih-pp.toml")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let stats = vec![RuntimeStats::default(); m.participants.len()];
    let (_tx, rx) = tokio::sync::watch::channel(Arc::new(HubState::snapshot(&m, "t", &stats)));
    let store = UsageStore::start(dir.path().join("ui-usage")).unwrap();
    let control = serve(control_router_with_usage(
        ControlState {
            levels: m.levels.clone(),
            live: rx,
            levels_file: dir.path().join("levels.toml"),
            cameras: Default::default(),
        },
        Some(UsageApi::control(store.clone())),
    ))
    .await;
    let phone = serve(ingest_router(UsageApi::phone(store.clone()))).await;
    Hub {
        control,
        phone,
        store,
        _dir: dir,
    }
}

async fn post(base: &str, content_type: &str, body: Vec<u8>) -> (u16, String) {
    let r = reqwest::Client::new()
        .post(format!("{base}/api/ui-usage"))
        .header("content-type", content_type)
        .body(body)
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

async fn summary(base: &str, query: &str) -> (u16, String) {
    let r = reqwest::get(format!("{base}/api/ui-usage/summary{query}"))
        .await
        .unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

#[tokio::test]
async fn both_pages_record_and_the_control_listener_sums_them() {
    let h = hub().await;
    let now = now_ms();
    let levels = body(&[ev(now, "levels", "cam3:mute", UsageKind::Click)]);
    let phone = body(&[
        ev(now, "phone", "mic-toggle", UsageKind::Click),
        ev(now, "phone", "", UsageKind::Page),
    ]);
    assert_eq!(post(&h.control, "application/json", levels).await.0, 204);
    // sendBeacon's text/plain is read like JSON.
    assert_eq!(
        post(&h.phone, "text/plain;charset=UTF-8", phone).await.0,
        204
    );
    let store = h.store.clone();
    tokio::task::spawn_blocking(move || wait_for("both batches", || store.summary(1).events == 3))
        .await
        .unwrap();
    let (status, text) = summary(&h.control, "?days=1").await;
    assert_eq!(status, 200);
    let s: Summary = serde_json::from_str(&text).unwrap();
    assert_eq!(s.days, 1);
    let keys: Vec<(String, String, UsageKind, u64, u64)> = s
        .rows
        .iter()
        .map(|r| {
            (
                r.page.clone(),
                r.control.clone(),
                r.kind,
                r.count,
                r.days_used,
            )
        })
        .collect();
    assert!(keys.contains(&("levels".into(), "cam3:mute".into(), UsageKind::Click, 1, 1)));
    assert!(keys.contains(&("phone".into(), "mic-toggle".into(), UsageKind::Click, 1, 1)));
    assert!(keys.contains(&("phone".into(), "".into(), UsageKind::Page, 1, 1)));
    assert!(s.rows.iter().all(|r| r.first_ms == now && r.last_ms == now));
    assert_eq!(summary(&h.control, "").await.0, 200);
    assert_eq!(
        summary(&h.control, "?days=0").await,
        (400, DAYS_REFUSAL.to_string())
    );
}

#[tokio::test]
async fn each_listener_takes_only_its_own_pages_and_shapes() {
    let h = hub().await;
    let now = now_ms();
    let lv = body(&[ev(now, "levels", "pip", UsageKind::Click)]);
    assert_eq!(
        post(&h.phone, "application/json", lv).await,
        (400, BATCH_REFUSAL.into())
    );
    let ph = body(&[ev(now, "phone", "mic-toggle", UsageKind::Click)]);
    assert_eq!(post(&h.control, "application/json", ph).await.0, 400);
    // The tray's menu click, exactly as intercom-tray's `usage_body` writes it.
    let tray = format!(
        r#"{{"events":[{{"control":"exit","kind":"click","page":"tray","ts_ms":{now}}}]}}"#
    );
    assert_eq!(
        post(&h.phone, "application/json", tray.clone().into_bytes())
            .await
            .0,
        400
    );
    assert_eq!(
        post(&h.control, "application/json", tray.into_bytes())
            .await
            .0,
        204
    );
    assert_eq!(
        post(&h.phone, "application/json", b"{}".to_vec()).await.0,
        400
    );
    let big = vec![b' '; MAX_BODY_BYTES + 1];
    assert_eq!(post(&h.phone, "application/json", big).await.0, 413);
    // The summary is the control listener's only.
    assert_eq!(summary(&h.phone, "").await.0, 404);
    // Only the tray's click was stored.
    let store = h.store.clone();
    tokio::task::spawn_blocking(move || {
        wait_for("the tray click", || store.summary(1).events == 1)
    })
    .await
    .unwrap();
    let s = h.store.summary(1);
    assert_eq!(
        (s.rows[0].page.as_str(), s.rows[0].control.as_str()),
        ("tray", "exit")
    );
}

#[tokio::test]
async fn the_control_listeners_usage_routes_keep_its_loopback_guard() {
    let h = hub().await;
    let client = reqwest::Client::new();
    let r = client
        .post(format!("{}/api/ui-usage", h.control))
        .header("origin", "http://evil.example")
        .body(body(&[ev(now_ms(), "tray", "open", UsageKind::Click)]))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);
    let r = client
        .get(format!("{}/api/ui-usage/summary", h.control))
        .header("host", "intercom.example")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);
}

#[tokio::test]
async fn a_flood_of_batches_meets_the_rate_bucket() {
    let h = hub().await;
    let one = body(&[ev(now_ms(), "phone", "mic-toggle", UsageKind::Click)]);
    let mut codes = Vec::new();
    for _ in 0..(BUCKET_BURST as usize + 10) {
        codes.push(post(&h.phone, "application/json", one.clone()).await.0);
    }
    let taken = codes.iter().filter(|&&c| c == 204).count();
    assert!(codes.contains(&429), "{codes:?}");
    // The burst, plus what refilled while the loop ran (2 a second).
    assert!(
        (BUCKET_BURST as usize..BUCKET_BURST as usize + 5).contains(&taken),
        "{taken}"
    );
}

#[test]
fn the_bucket_refills_at_its_rate() {
    let mut b = Bucket::default();
    let t = Instant::now();
    for _ in 0..BUCKET_BURST as usize {
        assert!(b.take(t));
    }
    assert!(!b.take(t));
    assert!(!b.take(t + Duration::from_millis(400)));
    assert!(b.take(t + Duration::from_millis(600)));
    assert!(!b.take(t + Duration::from_millis(600)));
    // Never above the burst after a long pause.
    let later = t + Duration::from_secs(3600);
    for _ in 0..BUCKET_BURST as usize {
        assert!(b.take(later));
    }
    assert!(!b.take(later));
}

#[test]
fn main_wires_one_store_into_both_listeners() {
    let main = include_str!("../../src/main.rs");
    assert!(main.contains("ui_usage_store::start_beside(&levels_file)"));
    assert!(main.contains("UsageApi::control"));
    assert!(main.contains("ui_usage_http::phone_ingest(usage)"));
}
