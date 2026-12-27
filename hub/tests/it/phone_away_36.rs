//! intercom#36 (owner 7.12.2026: long-term stability measured on real events). The phone page
//! sends why it was gone with its reconnect's offer (`away`); the hub bounds it
//! (`phone_away::parse_away`) and logs ONE `webrtc: phone back` line when that session connects,
//! and every session-start line names the id it reconnects (`reconnect_of`), so the per-event
//! report (`scripts/phone_report.py`) tells a page's reconnect from a fresh join.

use crate::support::hub_log::{hub_log, log_text};
use crate::webrtc_phone::*;

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use intercom_hub::phone_away::{
    parse_away, parse_last_page, AwayReport, LastPage, MAX_AWAY_MS, MAX_COUNT,
};
use intercom_hub::webrtc_signal::parse_offer_body;
use serde_json::json;

// ---- the report's bounds (the offer route is public) -------------------------------------------

#[test]
fn a_full_report_is_kept_as_sent() {
    let v = json!({
        "cause": "hidden", "away_ms": 42000, "hidden_ms": 40000, "frozen_ms": 0,
        "offline_ms": 0, "net_changes": 1, "failed_offers": 2, "reload": true,
        "trigger": "pc_failed", "net_type": "wifi"
    });
    assert_eq!(
        parse_away(Some(&v)),
        Some(AwayReport {
            cause: "hidden",
            away_ms: 42000,
            hidden_ms: 40000,
            frozen_ms: 0,
            offline_ms: 0,
            net_changes: 1,
            failed_offers: 2,
            reload: true,
            trigger: Some("pc_failed"),
            net_type: Some("wifi"),
        })
    );
}

#[test]
fn every_cause_the_page_sends_is_known_and_anything_else_is_other() {
    for c in [
        "hidden",
        "frozen",
        "network",
        "hub_unreachable",
        "link_lost",
        "reload",
    ] {
        assert_eq!(parse_away(Some(&json!({ "cause": c }))).unwrap().cause, c);
    }
    let r = parse_away(Some(&json!({
        "cause": "x\nINFO fake line", "trigger": "rm -rf", "net_type": "5g"
    })))
    .unwrap();
    assert_eq!(
        (r.cause, r.trigger, r.net_type),
        ("other", Some("other"), Some("other"))
    );
}

#[test]
fn numbers_are_clamped_and_bad_ones_read_zero() {
    let r = parse_away(Some(&json!({
        "cause": "network", "away_ms": 1e300, "hidden_ms": -5, "offline_ms": 12.6,
        "net_changes": 1e12, "failed_offers": "many"
    })));
    // A wrongly typed field drops the whole report (never the offer).
    assert_eq!(r, None);
    let r = parse_away(Some(&json!({
        "cause": "network", "away_ms": 1e300, "hidden_ms": -5, "offline_ms": 12.6,
        "net_changes": 1e12
    })))
    .unwrap();
    assert_eq!(r.away_ms, MAX_AWAY_MS);
    assert_eq!(r.hidden_ms, 0);
    assert_eq!(r.offline_ms, 13);
    assert_eq!(r.net_changes, MAX_COUNT);
    assert_eq!(r.failed_offers, 0);
    assert!(!r.reload);
    assert_eq!(r.trigger, None);
}

#[test]
fn a_missing_or_malformed_report_is_none() {
    assert_eq!(parse_away(None), None);
    assert_eq!(parse_away(Some(&json!("hidden"))), None);
    assert_eq!(parse_away(Some(&json!({ "away_ms": 5 }))), None);
    assert_eq!(parse_away(Some(&json!([1, 2]))), None);
}

#[test]
fn the_offer_body_takes_the_report_and_a_bad_one_never_refuses_the_offer() {
    let body = json!({ "sdp": "v=0\r\n", "display": "Cam 1", "away": { "cause": "frozen", "frozen_ms": 7000 } });
    let req = parse_offer_body(body.to_string().as_bytes()).unwrap();
    let a = req.away.unwrap();
    assert_eq!((a.cause, a.frozen_ms), ("frozen", 7000));

    let body = json!({ "sdp": "v=0\r\n", "display": "Cam 1", "away": 7 });
    let req = parse_offer_body(body.to_string().as_bytes()).unwrap();
    assert_eq!(req.away, None);

    // An older page sends none.
    let body = json!({ "sdp": "v=0\r\n", "display": "Cam 1" });
    assert_eq!(
        parse_offer_body(body.to_string().as_bytes()).unwrap().away,
        None
    );
}

#[test]
fn the_old_pages_facts_are_bounded_and_a_bad_object_is_dropped_whole() {
    let good = json!({ "phone": "96bf6dd7", "age_ms": 3_900_000.4, "hidden_ms": 1e300,
        "online": true, "connected": false, "closed": true });
    assert_eq!(
        parse_last_page(Some(&good)),
        Some(LastPage {
            phone: "96bf6dd7".into(),
            age_ms: 3_900_000,
            hidden_ms: Some(MAX_AWAY_MS),
            online: true,
            connected: false,
            closed: true,
        })
    );
    let with = |k: &str, v: serde_json::Value| {
        let mut o = good.clone();
        o[k] = v;
        parse_last_page(Some(&o))
    };
    assert_eq!(with("hidden_ms", json!(null)).unwrap().hidden_ms, None);
    assert_eq!(with("age_ms", json!(-5)).unwrap().age_ms, 0);
    for id in ["96bf6dd", "96bf6dd70", "96BF6DD7", "x\nINFO ab", ""] {
        assert_eq!(with("phone", json!(id)), None, "{id:?}");
    }
    assert_eq!(with("online", json!("yes")), None);
    assert_eq!(with("age_ms", json!(null)), None);
    assert_eq!(parse_last_page(None), None);

    // Never a refused offer, and an older page sends none.
    for last in [json!(7), json!({ "phone": 1 }), json!(null)] {
        let body = json!({ "sdp": "v=0\r\n", "display": "Cam 1", "last_page": last });
        let req = parse_offer_body(body.to_string().as_bytes()).unwrap();
        assert_eq!(req.last_page, None);
    }
    let body = json!({ "sdp": "v=0\r\n", "display": "Cam 1", "last_page": good });
    let req = parse_offer_body(body.to_string().as_bytes()).unwrap();
    assert_eq!(req.last_page.unwrap().phone, "96bf6dd7");
}

// ---- the journal lines on the real network task -------------------------------------------------

fn log_lines(display: &str, what: &str) -> Vec<String> {
    let text = log_text();
    let tag = format!("display={display} ");
    text.lines()
        .filter(|l| l.contains(what) && l.contains(&tag))
        .map(str::to_string)
        .collect()
}

/// One phone session of `display` for `run_for`, with `replaces` / `away`.
async fn phone(
    hub: &Hub,
    display: &str,
    replaces: Option<String>,
    away: Option<serde_json::Value>,
    run_for: Duration,
) -> (String, ClientRun) {
    let opts = ClientOpts {
        base: hub.base.clone(),
        display: display.to_string(),
        replaces,
        away,
        run_for,
        stop: Arc::new(AtomicBool::new(false)),
        id_out: Arc::new(Mutex::new(None)),
        ..Default::default()
    };
    tokio::task::spawn_blocking(move || run_client_with(opts))
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reconnect_logs_why_the_phone_was_gone_with_the_id_it_replaces() {
    hub_log();
    let hub = start_hub(4).await;
    let (first, run) = phone(&hub, "Back 36", None, None, Duration::from_secs(2)).await;
    assert!(run.connected);
    let away = json!({
        "cause": "hidden", "away_ms": 42000, "hidden_ms": 40000, "frozen_ms": 0,
        "offline_ms": 0, "net_changes": 0, "failed_offers": 0, "reload": false,
        "trigger": "pc_failed", "net_type": "wifi"
    });
    let (second, run) = phone(
        &hub,
        "Back 36",
        Some(first.clone()),
        Some(away),
        Duration::from_secs(2),
    )
    .await;
    assert!(run.connected);
    let old = &first[..8];
    let new = &second[..8];

    // The fresh join names no id; the reconnect names the one it replaced.
    let started = log_lines("Back 36", "phone session started");
    assert_eq!(started.len(), 2, "{started:?}");
    assert!(started[0].contains(&format!("phone={old} ")));
    assert!(!started[0].contains("reconnect_of"), "{}", started[0]);
    assert!(started[1].contains(&format!("phone={new} ")));
    assert!(
        started[1].contains(&format!("reconnect_of=\"{old}\"")),
        "{}",
        started[1]
    );

    // ONE line with the page's report, after the session connected.
    let back = log_lines("Back 36", "webrtc: phone back");
    assert_eq!(back.len(), 1, "{back:?}");
    let b = &back[0];
    for want in [
        format!("phone={new} "),
        format!("reconnect_of=\"{old}\""),
        "cause=\"hidden\"".to_string(),
        "away_ms=42000".to_string(),
        "hidden_ms=40000".to_string(),
        "trigger=\"pc_failed\"".to_string(),
        "net_type=\"wifi\"".to_string(),
        "reload=false".to_string(),
    ] {
        assert!(b.contains(&want), "{want} missing in {b}");
    }
    // The old session ended as replaced by this reconnect.
    let ended = log_lines("Back 36", "phone session ended");
    assert!(
        ended.iter().any(
            |l| l.contains(&format!("phone={old} ")) && l.contains("replaced by its reconnect")
        ),
        "{ended:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_malformed_report_still_connects_and_logs_no_back_line() {
    hub_log();
    let hub = start_hub(4).await;
    let (_id, run) = phone(
        &hub,
        "Odd 36",
        None,
        Some(json!("hidden")),
        Duration::from_secs(2),
    )
    .await;
    assert!(run.connected);
    assert_eq!(log_lines("Odd 36", "phone session started").len(), 1);
    assert!(log_lines("Odd 36", "webrtc: phone back").is_empty());
}

// A phone that locks its screen and never returns sends no reconnect, so its page says so while it
// can (`POST /api/phone/<id>/page`) and the hub names it on the session's end line.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hidden_page_that_never_returns_is_named_on_its_end_line() {
    hub_log();
    let hub = start_hub(4).await;
    let page = |id: String, body: serde_json::Value| {
        let url = format!("{}/api/phone/{id}/page", hub.base);
        async move {
            ::reqwest::Client::new()
                .post(url)
                .json(&body)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    let (gone, run) = phone(&hub, "Lock 36", None, None, Duration::from_secs(1)).await;
    assert!(run.connected);
    assert_eq!(page(gone, json!({"visible": false})).await, 204);
    let (back, run) = phone(&hub, "Shown 36", None, None, Duration::from_secs(1)).await;
    assert!(run.connected);
    assert_eq!(page(back.clone(), json!({"visible": false})).await, 204);
    assert_eq!(page(back.clone(), json!({"visible": true})).await, 204);
    assert_eq!(page(back, json!({"visible": "x"})).await, 400);
    // The two messages of a quick hide and show may arrive in the wrong order: the newer one wins.
    let (swapped, run) = phone(&hub, "Swap 36", None, None, Duration::from_secs(1)).await;
    assert!(run.connected);
    for (visible, seq) in [(true, 2), (false, 1)] {
        let body = json!({"visible": visible, "seq": seq});
        assert_eq!(page(swapped.clone(), body).await, 204);
    }
    // A session the hub already dropped: no error for the page's console.
    assert_eq!(page("ab".repeat(16), json!({"visible": false})).await, 204);

    let deadline = std::time::Instant::now() + Duration::from_secs(45);
    while (log_lines("Lock 36", "phone session ended").is_empty()
        || log_lines("Shown 36", "phone session ended").is_empty()
        || log_lines("Swap 36", "phone session ended").is_empty())
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let locked = log_lines("Lock 36", "phone session ended");
    assert!(
        locked.len() == 1 && locked[0].contains(" page_hidden_ms="),
        "{locked:?}"
    );
    for name in ["Shown 36", "Swap 36"] {
        let shown = log_lines(name, "phone session ended");
        assert!(
            shown.len() == 1 && !shown[0].contains("page_hidden_ms"),
            "{shown:?}"
        );
    }
}

// A fresh page (the phone came back after an hour) says how its old page ended; the hub logs the
// facts once, after the session connected, and a malformed object never costs the connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_page_logs_how_its_old_page_ended() {
    hub_log();
    let hub = start_hub(4).await;
    let come = |display: &'static str, last_page: serde_json::Value| {
        let opts = ClientOpts {
            base: hub.base.clone(),
            display: display.to_string(),
            last_page: Some(last_page),
            run_for: Duration::from_secs(1),
            stop: Arc::new(AtomicBool::new(false)),
            id_out: Arc::new(Mutex::new(None)),
            ..Default::default()
        };
        async move {
            tokio::task::spawn_blocking(move || run_client_with(opts))
                .await
                .unwrap()
        }
    };
    let (id, run) = come(
        "Old 36",
        json!({ "phone": "96bf6dd7", "age_ms": 3_900_000, "online": true, "connected": true, "closed": false }),
    )
    .await;
    assert!(run.connected);
    let lines = log_lines("Old 36", "webrtc: phone last page");
    assert_eq!(lines.len(), 1, "{lines:?}");
    for want in [
        format!("phone={} ", &id[..8]),
        "last_phone=\"96bf6dd7\"".to_string(),
        "online=true".to_string(),
        "connected=true".to_string(),
        "closed=false".to_string(),
    ] {
        assert!(lines[0].contains(&want), "{want} missing in {}", lines[0]);
    }
    assert!(!lines[0].contains("hidden_ms"), "visible: {}", lines[0]);
    // The page's age at its offer plus the time until it connected.
    let age: u64 = lines[0]
        .split("age_ms=")
        .nth(1)
        .and_then(|t| t.split(' ').next())
        .and_then(|t| t.parse().ok())
        .unwrap();
    assert!((3_900_000..3_915_000).contains(&age), "{age}");
    // Facts, no conclusion: nothing claims a cause.
    assert!(log_lines("Old 36", "webrtc: phone back").is_empty());

    let (_, run) = come(
        "Hid 36",
        json!({ "phone": "96bf6dd7", "age_ms": 9000, "hidden_ms": 20_000, "online": false, "connected": false, "closed": true }),
    )
    .await;
    assert!(run.connected);
    let hid = log_lines("Hid 36", "webrtc: phone last page");
    // The order and shape `scripts/phone_report.py` reads.
    assert!(
        hid.len() == 1
            && hid[0].ends_with(" hidden_ms=20000 online=false connected=false closed=true"),
        "{hid:?}"
    );

    let (_, run) = come("Bad 36", json!({ "phone": "x why=left", "age_ms": 5 })).await;
    assert!(run.connected);
    assert!(log_lines("Bad 36", "webrtc: phone last page").is_empty());
}
