//! intercom#115: one approval counts at every venue. The voucher's rules without HTTP, then two hubs
//! on real listeners that know each other.

use std::path::Path;
use std::time::{Duration, Instant};

use intercom_hub::matrix::Matrix;
use intercom_hub::phone_access::voucher::{Vouched, Voucher, MAX_VOUCHERS, VOUCHER_S};
use intercom_hub::phone_access::{
    now_s, Access, DeviceKey, PhoneAccess, PhoneAccessConfig, APPROVAL_S, MAX_PHONES,
};
use intercom_hub::phone_voucher_http::OtherHubs;
use intercom_hub::webrtc_http::{phone_router, PhoneApi};
use intercom_hub::webrtc_signal::PhoneId;
use serde_json::{json, Value};

const T0: i64 = 1_800_000_000;
const SNV: &str = "https://snv.example";

fn key() -> DeviceKey {
    DeviceKey::random().unwrap()
}

fn list(dir: &Path) -> PhoneAccess {
    PhoneAccess::load(dir.join("phones.json"), None)
}

/// The phone asks and the cutter says yes; its id.
fn approve(a: &PhoneAccess, k: &DeviceKey, name: &str, now: i64) -> String {
    assert_eq!(a.ask(k, name, "192.168.1.9", now), Access::Waiting);
    let id = a.view(now).waiting[0].id.clone();
    a.write(a.decide(&id, true, now).unwrap());
    id
}

fn vouched(n: usize) -> Vouched {
    Vouched {
        id: format!("{n:016x}"),
        name: "Jozef".into(),
    }
}

// ---- the issuing hub -----------------------------------------------------------------------------

#[test]
fn a_voucher_works_once_and_for_a_minute() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path());
    let k = key();
    assert!(a.issue_voucher(&k, T0).is_none(), "nobody knows this phone");
    let id = approve(&a, &k, "Jozef", T0);
    let v = a.issue_voucher(&k, T0).unwrap();
    assert_eq!(Voucher::parse(v.code()), Some(v.clone()));
    assert_eq!(format!("{v:?}"), "Voucher(..)");
    let phone = a.redeem_voucher(&v, T0 + VOUCHER_S - 1).unwrap();
    assert_eq!((phone.id, phone.name.as_str()), (id, "Jozef"));
    assert!(a.redeem_voucher(&v, T0 + 1).is_none(), "a replay");

    let old = a.issue_voucher(&k, T0).unwrap();
    assert!(a.redeem_voucher(&old, T0 + VOUCHER_S).is_none(), "too old");
    let first = a.issue_voucher(&k, T0).unwrap();
    let second = a.issue_voucher(&k, T0).unwrap();
    assert!(a.redeem_voucher(&first, T0).is_none(), "one per phone");
    assert!(a.redeem_voucher(&second, T0).is_some());
    for bad in ["", "abc", &"g".repeat(64), &"a".repeat(65)] {
        assert_eq!(Voucher::parse(bad), None);
    }
}

#[test]
fn a_voucher_is_only_for_an_approval_that_is_valid_when_it_is_redeemed() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path());
    let k = key();
    let id = approve(&a, &k, "Jozef", T0);
    let late = T0 + APPROVAL_S + 1;
    assert!(a.issue_voucher(&k, late).is_none(), "over a year");
    let last = a.issue_voucher(&k, T0 + APPROVAL_S).unwrap();
    assert!(
        a.redeem_voucher(&last, late).is_none(),
        "it ended meanwhile"
    );
    let v = a.issue_voucher(&k, T0).unwrap();
    let _ = a.remove(&id, T0).unwrap();
    assert!(a.redeem_voucher(&v, T0).is_none(), "taken off meanwhile");
    assert!(a.issue_voucher(&k, T0).is_none(), "taken off");
}

#[test]
fn the_open_vouchers_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path());
    let keys: Vec<DeviceKey> = (0..=MAX_VOUCHERS).map(|_| key()).collect();
    for k in &keys {
        approve(&a, k, "Jozef", T0);
    }
    for k in &keys[..MAX_VOUCHERS] {
        assert!(a.issue_voucher(k, T0).is_some());
    }
    assert!(a.issue_voucher(&keys[MAX_VOUCHERS], T0).is_none());
    assert!(a.issue_voucher(&keys[0], T0).is_some(), "its own place");
    let later = T0 + VOUCHER_S;
    assert!(a.issue_voucher(&keys[MAX_VOUCHERS], later).is_some());
}

#[test]
fn a_phone_of_the_learning_days_counts_at_this_venue_only() {
    let dir = tempfile::tempdir().unwrap();
    let until = T0 + 1000;
    let a = PhoneAccess::load(dir.path().join("phones.json"), Some(until));
    let k = key();
    let session = PhoneId::random().unwrap();
    let learned = a.learn(&k, "Jozef", "c", session, &|_| true, T0);
    a.write(learned.unwrap().save.unwrap());
    // Everybody is let in now; that must not open the other venue.
    assert!(a.issue_voucher(&k, until - 1).is_none());
    assert!(a.issue_voucher(&k, until).is_none());
    assert!(a.may_join(Some(&k), "c", until), "here it stays approved");

    // Also after a restart; a list from before 2.1.0 has no such mark and counts everywhere.
    let file = dir.path().join("phones.json");
    let again = PhoneAccess::load(file.clone(), Some(until));
    assert!(again.issue_voucher(&k, until).is_none());
    let mut old: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let phone = old["phones"][0].as_object_mut().unwrap();
    assert_eq!(phone.remove("learned"), Some(json!(true)));
    std::fs::write(&file, old.to_string()).unwrap();
    let old = PhoneAccess::load(file, Some(until));
    assert!(old.issue_voucher(&k, until).is_some());
}

// ---- the hub the phone came to -------------------------------------------------------------------

#[test]
fn a_confirmed_phone_is_listed_and_the_list_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let b = list(dir.path());
    let k = key();
    assert!(b.may_bring(None, "c", T0), "a browser without a key");
    assert!(b.may_bring(Some(&k), "c", T0));
    assert_eq!(b.ask(&k, "Jozef", "c", T0), Access::Waiting);
    let phone = Vouched {
        name: "Jozef\n  Novák".into(),
        ..vouched(1)
    };
    let done = b.admit(&k, SNV, &phone, T0).unwrap();
    assert!(done.end.is_empty());
    b.write(done.save.unwrap());
    assert!(b.view(T0).waiting.is_empty(), "the question is over");
    assert!(b.may_join(Some(&k), "c", T0));
    assert!(!b.may_bring(Some(&k), "c", T0), "no need any more");
    let b = list(dir.path());
    assert!(b.may_join(Some(&k), "c", T0));
    assert_eq!(b.view(T0).phones[0].name, "Jozef Novák");
    // It is not passed on: a phone taken off at SNV must not come back through this hub.
    assert!(b.issue_voucher(&k, T0).is_none());
    // Once more: nothing to do.
    assert!(b.admit(&k, SNV, &phone, T0).unwrap().save.is_none());
}

#[test]
fn a_phone_the_cutter_here_turned_away_stays_out() {
    let dir = tempfile::tempdir().unwrap();
    let b = list(dir.path());
    // Refused.
    let k = key();
    b.ask(&k, "Cudzi", "c", T0);
    let id = b.view(T0).waiting[0].id.clone();
    b.write(b.decide(&id, false, T0).unwrap());
    let later = T0 + 30 * 86_400;
    b.write(b.admit(&k, SNV, &vouched(1), T0).unwrap_err().unwrap());
    let b = list(dir.path());
    assert!(b.admit(&k, SNV, &vouched(1), later).is_err());
    // Nor with a new cookie here: that approval at SNV is known as his now.
    assert!(b.admit(&key(), SNV, &vouched(1), later).is_err());
    assert!(
        b.admit(&key(), SNV, &vouched(9), T0).is_ok(),
        "another phone"
    );
    // Taken off after a voucher let it in: also with a new cookie here.
    let k = key();
    b.write(b.admit(&k, SNV, &vouched(2), T0 + 1).unwrap().save.unwrap());
    let id = b
        .view(T0 + 1)
        .phones
        .iter()
        .find(|p| p.last_login_s == T0 + 1)
        .unwrap()
        .id
        .clone();
    b.write(b.remove(&id, T0).unwrap().1);
    let b = list(dir.path());
    assert!(b.admit(&k, SNV, &vouched(2), later).is_err());
    assert!(b.admit(&key(), SNV, &vouched(2), later).is_err());
    // The cutter can still let it in himself.
    approve(&b, &k, "Jozef", later);
    assert!(b.may_join(Some(&k), "c", later));
}

#[test]
fn one_approval_there_is_one_phone_here() {
    let dir = tempfile::tempdir().unwrap();
    let b = list(dir.path());
    let (old, new) = (key(), key());
    let _ = b.admit(&old, SNV, &vouched(1), T0).unwrap();
    let session = PhoneId::random().unwrap();
    let joined = b.login(&old, "Jozef", "c", session, &|_| true, T0);
    assert!(joined.is_ok());
    let done = b.admit(&new, SNV, &vouched(1), T0).unwrap();
    assert_eq!(done.end, [session]);
    assert!(!b.may_join(Some(&old), "c", T0));
    assert!(b.may_join(Some(&new), "c", T0));
    // The same id at another hub is another phone.
    let _ = b.admit(&old, "https://x.example", &vouched(1), T0).unwrap();
    assert_eq!(b.view(T0).phones.len(), 2);
}

#[test]
fn a_full_list_or_a_strange_id_lets_nobody_in() {
    let dir = tempfile::tempdir().unwrap();
    let b = list(dir.path());
    for id in ["", "A000000000000001", "0001", "0000000000000001 "] {
        let phone = Vouched {
            id: id.into(),
            ..vouched(1)
        };
        assert!(b.admit(&key(), SNV, &phone, T0).is_err(), "{id:?}");
    }
    let first = key();
    let _ = b.admit(&first, SNV, &vouched(0), T0).unwrap();
    for n in 1..MAX_PHONES {
        assert!(b.admit(&key(), SNV, &vouched(n), T0).is_ok());
    }
    assert!(b.admit(&key(), SNV, &vouched(MAX_PHONES), T0).is_err());
    assert!(b.may_join(Some(&first), "c", T0), "nobody lost his place");
    assert!(b.admit(&key(), SNV, &vouched(7), T0).is_ok(), "its own");
}

// ---- the config ----------------------------------------------------------------------------------

#[test]
fn the_other_hubs_are_origins_on_https() {
    let check = |hubs: &[&str]| {
        PhoneAccessConfig {
            other_hubs: hubs.iter().map(|h| h.to_string()).collect(),
            ..Default::default()
        }
        .check_other_hubs()
    };
    for good in [
        "https://interkom.newlevel.media",
        "https://hub.example:8443",
        "http://127.0.0.1:8790",
        "http://pp.venue.localhost:8790",
    ] {
        assert_eq!(check(&[good]), Ok(()), "{good}");
    }
    assert_eq!(check(&[]), Ok(()));
    for bad in [
        "",
        "*",
        "null",
        "interkom.newlevel.media",
        "http://interkom.newlevel.media",
        "http://10.77.9.202:8790",
        "https://interkom.newlevel.media/",
        "https://Interkom.newlevel.media",
        "https://interkom.newlevel.media:443",
        "https://interkom.newlevel.media/x",
        "https://user@interkom.newlevel.media",
        "ftp://interkom.newlevel.media",
    ] {
        assert!(check(&[bad]).is_err(), "{bad}");
    }
    let twice = check(&["https://a.example", "https://a.example"]);
    assert!(twice.unwrap_err().contains("twice"));
    let toml = include_str!("../../../intercom.strih-pp.toml")
        .replace("https://interkom.", "http://interkom.");
    let e = Matrix::from_toml(&toml).unwrap_err().to_string();
    assert!(e.contains("other_hubs"), "{e}");
}

// ---- two hubs ------------------------------------------------------------------------------------

struct Hub {
    access: PhoneAccess,
    origin: String,
    server: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

fn serve(
    l: tokio::net::TcpListener,
    access: PhoneAccess,
    others: &[String],
) -> tokio::task::JoinHandle<()> {
    let api = PhoneApi::new(None)
        .with_access(Some(access))
        .with_others(OtherHubs::new(others, 16).unwrap());
    tokio::spawn(async move { axum::serve(l, phone_router(api)).await.unwrap() })
}

fn start(l: tokio::net::TcpListener, origin: &str, others: &[String]) -> Hub {
    let dir = tempfile::tempdir().unwrap();
    let access = list(dir.path());
    Hub {
        access: access.clone(),
        origin: origin.into(),
        server: serve(l, access, others),
        _dir: dir,
    }
}

async fn listener() -> (tokio::net::TcpListener, String) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", l.local_addr().unwrap());
    (l, origin)
}

/// The hub that knows the phone, and the one it comes to; each names the other.
async fn two_hubs() -> (Hub, Hub) {
    let ((l1, snv), (l2, pp)) = (listener().await, listener().await);
    (
        start(l1, &snv, std::slice::from_ref(&pp)),
        start(l2, &pp, std::slice::from_ref(&snv)),
    )
}

#[tokio::test]
async fn in_the_learning_days_nobody_is_sent_to_the_other_hub() {
    let ((l1, snv), (l2, origin)) = (listener().await, listener().await);
    let snv = start(l1, &snv, std::slice::from_ref(&origin));
    let dir = tempfile::tempdir().unwrap();
    let until = now_s() + 86_400;
    let access = PhoneAccess::load(dir.path().join("phones.json"), Some(until));
    assert!(!access.may_bring(None, "c", now_s()));
    assert!(access.may_bring(None, "c", until));
    let pp = Hub {
        access: access.clone(),
        origin: origin.clone(),
        server: serve(l2, access, std::slice::from_ref(&snv.origin)),
        _dir: dir,
    };
    for phone in [None, Some(cookie(&key()))] {
        let a = pp.ask(phone.as_deref()).await;
        assert_eq!(a.body, json!({"state": "approved"}));
    }
}

struct Said {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: Value,
}

async fn post(url: String, origin: &str, cookie: Option<&str>, body: Option<Value>) -> Said {
    let mut r = reqwest::Client::new().post(url).header("origin", origin);
    if let Some(c) = cookie {
        r = r.header("cookie", c);
    }
    if let Some(b) = body {
        r = r.json(&b);
    }
    let r = r.send().await.unwrap();
    Said {
        status: r.status().as_u16(),
        headers: r.headers().clone(),
        body: r.json().await.unwrap_or(Value::Null),
    }
}

fn cookie(k: &DeviceKey) -> String {
    k.set_cookie(false).split(';').next().unwrap().to_string()
}

/// A phone the cutter of `hub` approved: its cookie there.
fn known(hub: &Hub, name: &str) -> String {
    let k = key();
    approve(&hub.access, &k, name, now_s());
    cookie(&k)
}

impl Hub {
    /// The own page's first question.
    async fn ask(&self, cookie: Option<&str>) -> Said {
        let url = format!("{}/api/phone/access", self.origin);
        let body = json!({"display": "", "vouchers": true});
        post(url, &self.origin, cookie, Some(body)).await
    }

    /// The page at `origin` asks this hub for a voucher.
    async fn voucher(&self, origin: &str, cookie: Option<&str>) -> Said {
        let url = format!("{}/api/phone/voucher", self.origin);
        post(url, origin, cookie, None).await
    }

    async fn bring(&self, cookie: Option<&str>, hub: &str, voucher: &Value) -> Said {
        let url = format!("{}/api/phone/voucher/bring", self.origin);
        let body = json!({"hub": hub, "voucher": voucher});
        post(url, &self.origin, cookie, Some(body)).await
    }
}

#[tokio::test]
async fn an_approval_at_one_hub_lets_the_phone_in_at_the_other() {
    crate::support::hub_log::hub_log();
    let (snv, pp) = two_hubs().await;
    let at_snv = known(&snv, "Jozef od dverí");
    // A browser PP never saw gets its key and the name of the hub that may know it.
    let first = pp.ask(None).await;
    assert_eq!(
        first.body,
        json!({"state": "new", "other_hubs": [snv.origin]})
    );
    let set = first.headers["set-cookie"].to_str().unwrap();
    let at_pp = set.split(';').next().unwrap().to_string();
    assert!(pp.access.view(now_s()).waiting.is_empty(), "nobody asked");

    let v = snv.voucher(&pp.origin, Some(&at_snv)).await;
    assert_eq!(v.status, 200);
    assert_eq!(
        v.headers["access-control-allow-origin"],
        pp.origin.as_str(),
        "exactly the page that asks"
    );
    assert_eq!(v.headers["access-control-allow-credentials"], "true");
    assert_eq!(v.headers["vary"], "Origin");
    assert_eq!(v.headers["cache-control"], "no-store");
    assert!(
        !v.headers.contains_key("set-cookie"),
        "Safari would cut it to 7 days"
    );

    let voucher = &v.body["voucher"];
    let b = pp.bring(Some(&at_pp), &snv.origin, voucher).await;
    assert_eq!(
        b.body,
        json!({"state": "approved", "name": "Jozef od dverí"})
    );
    assert_eq!(pp.access.view(now_s()).phones[0].name, "Jozef od dverí");
    // From here on it is PP's own phone, also with no way to SNV.
    snv.server.abort();
    assert_eq!(pp.ask(Some(&at_pp)).await.body["state"], "approved");
    let log = crate::support::hub_log::log_text();
    assert!(log.contains("let in by its approval at the other hub"));
    let secrets = [voucher.as_str().unwrap(), &at_snv[16..], &at_pp[16..]];
    for secret in secrets {
        assert!(!log.contains(secret), "a key or a voucher in the log");
    }
}

#[tokio::test]
async fn a_used_or_made_up_voucher_asks_the_cutter() {
    let (snv, pp) = two_hubs().await;
    let at_snv = known(&snv, "Jozef");
    let v = snv.voucher(&pp.origin, Some(&at_snv)).await.body["voucher"].clone();
    let (one, two) = (cookie(&key()), cookie(&key()));
    let b = pp.bring(Some(&one), &snv.origin, &v).await;
    assert_eq!(b.body["state"], "approved");
    for bad in [v, json!("a".repeat(64)), json!("../x")] {
        let b = pp.bring(Some(&two), &snv.origin, &bad).await;
        assert_eq!((b.status, &b.body), (200, &json!({"state": "new"})));
    }
    // Without a key there is nobody to list.
    let v = snv.voucher(&pp.origin, Some(&at_snv)).await.body["voucher"].clone();
    let b = pp.bring(None, &snv.origin, &v).await;
    assert_eq!(b.body, json!({"state": "new"}));
    assert_eq!(pp.access.view(now_s()).phones.len(), 1);
}

#[tokio::test]
async fn a_foreign_page_gets_nothing() {
    let (snv, pp) = two_hubs().await;
    let at_snv = known(&snv, "Jozef");
    let upper = pp.origin.to_uppercase();
    let longer = format!("{}.evil.example", pp.origin);
    for origin in ["https://evil.example", "null", "*", &upper, &longer] {
        let v = snv.voucher(origin, Some(&at_snv)).await;
        assert_eq!((v.status, &v.body), (403, &Value::Null), "{origin}");
        assert!(!v.headers.contains_key("access-control-allow-origin"));
    }
    // A phone SNV does not know: a clean no, or the browser would write it into the console.
    for unknown in [None, Some(cookie(&key()))] {
        let v = snv.voucher(&pp.origin, unknown.as_deref()).await;
        assert_eq!((v.status, v.body), (200, json!({"voucher": null})));
    }
}

#[tokio::test]
async fn only_a_configured_hub_is_ever_asked() {
    let (snv, pp) = two_hubs().await;
    let (trap, address) = listener().await;
    let asked = tokio::spawn(async move { trap.accept().await });
    let v = json!("a".repeat(64));
    for hub in [
        address.clone(),
        format!("{}@{}", snv.origin, &address[7..]),
        format!("{}/", snv.origin),
    ] {
        let b = pp.bring(Some(&cookie(&key())), &hub, &v).await;
        assert_eq!(b.body, json!({"state": "new"}), "{hub}");
    }
    assert!(!asked.is_finished(), "an address from the phone was asked");
}

#[tokio::test]
async fn a_phone_taken_off_here_stays_off_whatever_the_other_hub_says() {
    let (snv, pp) = two_hubs().await;
    let at_snv = known(&snv, "Jozef");
    let k = key();
    let id = approve(&pp.access, &k, "Jozef", now_s());
    let _ = pp.access.remove(&id, now_s()).unwrap();
    let at_pp = cookie(&k);
    // Its page brings the voucher once; then a cleared cookie does not help it either.
    assert_eq!(pp.ask(Some(&at_pp)).await.body["state"], "new");
    for here in [at_pp, cookie(&key())] {
        let v = snv.voucher(&pp.origin, Some(&at_snv)).await.body["voucher"].clone();
        let b = pp.bring(Some(&here), &snv.origin, &v).await;
        assert_eq!(b.body, json!({"state": "new"}));
    }
    assert!(pp.access.view(now_s()).phones.is_empty());
}

#[tokio::test]
async fn a_hub_that_is_down_is_not_named_and_holds_nobody_up() {
    let (snv, pp) = two_hubs().await;
    let at_pp = cookie(&key());
    snv.server.abort();
    let _ = snv.server.await;
    let ask = pp.ask(Some(&at_pp)).await;
    assert_eq!(ask.body, json!({"state": "name"}), "the cutter's way");
    let b = pp
        .bring(Some(&at_pp), &snv.origin, &json!("a".repeat(64)))
        .await;
    assert_eq!(b.body, json!({"state": "new"}));

    // One that takes the connection and says nothing.
    let ((silent, address), (l, origin)) = (listener().await, listener().await);
    let pp = start(l, &origin, &[address]);
    let started = Instant::now();
    assert_eq!(
        pp.ask(Some(&at_pp)).await.body["state"],
        json!("name"),
        "after a bounded wait"
    );
    assert!(started.elapsed() < Duration::from_secs(4));
    drop(silent);
}

#[tokio::test]
async fn a_strange_answer_of_the_other_hub_lets_nobody_in() {
    use axum::{http::StatusCode, response::Redirect, routing::post as on_post, Router};
    let ok = r#"{"id":"0000000000000001","name":"Jozef"}"#;
    let huge = format!(
        r#"{{"id":"0000000000000001","name":"{}"}}"#,
        "x".repeat(100_000)
    );
    let answers: Vec<(&str, Router, bool)> = vec![
        (
            "fine",
            Router::new().fallback(move || async move { ok }),
            true,
        ),
        (
            "huge",
            Router::new().fallback(|| async move { huge }),
            false,
        ),
        ("text", Router::new().fallback(|| async { "hello" }), false),
        (
            "error",
            Router::new().fallback(move || async move { (StatusCode::BAD_GATEWAY, ok) }),
            false,
        ),
        (
            "redirect",
            Router::new()
                .route("/elsewhere", on_post(move || async move { ok }))
                .fallback(|| async { Redirect::temporary("/elsewhere") }),
            false,
        ),
    ];
    for (what, app, lets_in) in answers {
        let ((l, other), (l2, origin)) = (listener().await, listener().await);
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let pp = start(l2, &origin, std::slice::from_ref(&other));
        let b = pp
            .bring(Some(&cookie(&key())), &other, &json!("a".repeat(64)))
            .await;
        assert_eq!(b.body["state"] == "approved", lets_in, "{what}");
    }
}

#[tokio::test]
async fn the_requests_are_limited_per_address() {
    let (snv, pp) = two_hubs().await;
    let redeem = format!("{}/api/phone/voucher/redeem", snv.origin);
    let body = || Some(json!({"voucher": "a".repeat(64)}));
    let mut refused = 0;
    for _ in 0..40 {
        let r = post(redeem.clone(), &pp.origin, None, body()).await;
        refused += usize::from(r.status == 429);
        assert!([404, 429].contains(&r.status));
    }
    assert!(refused >= 10, "{refused} of 40");
    // The page's own requests never fail: over the limit is a no.
    let at_snv = known(&snv, "Jozef");
    let mut nos = 0;
    for _ in 0..40 {
        let v = snv.voucher(&pp.origin, Some(&at_snv)).await;
        assert_eq!(v.status, 200);
        nos += usize::from(v.body["voucher"].is_null());
    }
    assert!(nos >= 10, "{nos} of 40");
    let mut unnamed = 0;
    for _ in 0..40 {
        let a = pp.ask(None).await;
        unnamed += usize::from(a.body.get("other_hubs").is_none());
    }
    assert!(unnamed >= 10, "{unnamed} of 40");
}

#[tokio::test]
async fn a_hub_without_other_hubs_has_no_voucher_routes_and_an_old_page_asks_the_cutter() {
    let (l, origin) = listener().await;
    let alone = start(l, &origin, &[]);
    let http = reqwest::Client::new();
    let base = format!("{origin}/api/phone/voucher");
    let probe = http.get(&base).header("origin", &origin).send().await;
    assert_eq!(probe.unwrap().status().as_u16(), 404);
    for path in ["", "/redeem", "/bring"] {
        let r = post(format!("{base}{path}"), &origin, None, Some(json!({}))).await;
        assert_eq!(r.status, 404, "{path}");
    }
    assert_eq!(alone.ask(Some(&cookie(&key()))).await.body["state"], "name");

    // A page from before this release does not say `vouchers`.
    let (_snv, pp) = two_hubs().await;
    let old = post(
        format!("{}/api/phone/access", pp.origin),
        &pp.origin,
        Some(&cookie(&key())),
        Some(json!({"display": "Jozef"})),
    )
    .await;
    assert_eq!(old.body, json!({"state": "waiting"}));
}
