//! intercom#115 (owner 23.12.2026): the cutter approves a new cameraman; the approval ends after a
//! year without a login. The rules without HTTP, then both listeners' routes.

use std::path::Path;

use intercom_hub::levels_http::{control_router_with, ControlState};
use intercom_hub::matrix::Matrix;
use intercom_hub::phone_access::{
    Access, DeviceKey, PhoneAccess, PhoneAccessConfig, APPROVAL_S, MAX_REFUSED_PER_CLIENT,
    MAX_WAITING, MAX_WAITING_PER_CLIENT, REFUSED_S, WAITING_S,
};
use intercom_hub::webrtc_http::{phone_router, PhoneApi};
use intercom_hub::webrtc_signal::PhoneId;
use serde_json::{json, Value};

const T0: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

fn key() -> DeviceKey {
    DeviceKey::random().unwrap()
}

fn list(dir: &Path, learn_until: Option<i64>) -> PhoneAccess {
    PhoneAccess::load(dir.join("phones.json"), learn_until)
}

fn session() -> PhoneId {
    PhoneId::random().unwrap()
}

/// `name` asks from its own address and the cutter says yes.
fn approve(a: &PhoneAccess, k: &DeviceKey, name: &str, now: i64) -> String {
    assert_eq!(a.ask(k, name, name, now), Access::Waiting);
    let id = a.view(now).waiting.last().unwrap().id.clone();
    assert!(a.decide(&id, true, now));
    id
}

#[test]
fn a_newcomer_waits_and_joins_only_after_the_cutter_s_yes() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    let k = key();
    assert!(!a.may_join(Some(&k), T0) && !a.may_join(None, T0));
    assert_eq!(
        a.ask(&k, "", "c", T0),
        Access::Name,
        "nobody is asked about a phone without a name"
    );
    assert!(a.view(T0).waiting.is_empty());
    assert_eq!(a.ask(&k, "Jozef", "c", T0), Access::Waiting);
    assert_eq!(a.ask(&k, "Jozef 2", "c", T0 + 2), Access::Waiting);
    let waiting = a.view(T0 + 2).waiting;
    assert_eq!(waiting.len(), 1, "one question per phone");
    assert_eq!(waiting[0].name, "Jozef 2");
    assert!(!a.may_join(Some(&k), T0 + 2));
    assert!(a.decide(&waiting[0].id, true, T0 + 3));
    assert!(!a.decide(&waiting[0].id, true, T0 + 3), "answered once");
    assert_eq!(a.ask(&k, "", "c", T0 + 4), Access::Approved);
    assert!(a.may_join(Some(&k), T0 + 4) && !a.may_join(Some(&key()), T0 + 4));
    // A restart of the hub keeps it, and the file holds no key.
    assert!(list(dir.path(), None).may_join(Some(&k), T0 + 5));
    let file = std::fs::read_to_string(dir.path().join("phones.json")).unwrap();
    let cookie = k.set_cookie(false);
    let secret = cookie.split(['=', ';']).nth(1).unwrap();
    assert!(secret.len() == 64 && !file.contains(secret));
}

#[test]
fn the_approval_ends_after_a_year_without_a_login_and_each_login_starts_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    let k = key();
    approve(&a, &k, "Jozef", T0);
    let login = T0 + 300 * DAY;
    a.login(&k, "Jozef", session(), login);
    assert!(a.may_join(Some(&k), T0 + APPROVAL_S + DAY));
    let a = list(dir.path(), None);
    assert!(a.may_join(Some(&k), login + APPROVAL_S));
    assert!(!a.may_join(Some(&k), login + APPROVAL_S + 1));
    assert_eq!(
        a.ask(&k, "Jozef", "c", login + APPROVAL_S + 1),
        Access::Waiting
    );
}

#[test]
fn a_no_holds_for_a_while_and_an_address_with_many_is_not_asked_about() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    let k = key();
    let refuse = |k: &DeviceKey, now| {
        assert_eq!(a.ask(k, "X", "c", now), Access::Waiting);
        let id = a.view(now).waiting[0].id.clone();
        assert!(a.decide(&id, false, now));
        assert_eq!(a.ask(k, "X", "c", now), Access::Denied);
    };
    refuse(&k, T0);
    assert_eq!(a.ask(&k, "X", "c", T0 + REFUSED_S - 1), Access::Denied);
    assert_eq!(a.ask(&k, "X", "c", T0 + REFUSED_S), Access::Waiting);
    let id = a.view(T0 + REFUSED_S).waiting[0].id.clone();
    a.decide(&id, true, T0 + REFUSED_S);
    let t = T0 + 2 * REFUSED_S;
    for _ in 0..MAX_REFUSED_PER_CLIENT {
        refuse(&key(), t);
    }
    assert_eq!(a.ask(&key(), "X", "c", t), Access::Denied);
    assert_eq!(a.ask(&key(), "X", "other", t), Access::Waiting);
}

#[test]
fn the_cutter_s_screen_cannot_be_filled() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    for _ in 0..10 {
        assert_eq!(a.ask(&key(), "X", "one", T0), Access::Waiting);
    }
    assert_eq!(a.view(T0).waiting.len(), MAX_WAITING_PER_CLIENT);
    for i in 0..10 {
        a.ask(&key(), "X", &format!("c{i}"), T0);
    }
    assert_eq!(a.view(T0).waiting.len(), MAX_WAITING);
    // A phone that stopped asking makes room.
    assert!(a.view(T0 + WAITING_S + 1).waiting.is_empty());
}

#[test]
fn a_phone_taken_off_asks_again_also_in_the_learning_days() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), Some(T0 + DAY));
    let (k, s) = (key(), session());
    assert!(a.may_join(None, T0));
    assert_eq!(a.ask(&k, "", "c", T0), Access::Approved);
    a.login(&k, "Jozef", s, T0);
    let id = a.view(T0).phones[0].id.clone();
    assert_eq!(a.remove(&id, T0), Some(Some(s)));
    assert_eq!(a.remove(&id, T0), None);
    let a = list(dir.path(), Some(T0 + DAY));
    assert!(!a.may_join(Some(&k), T0));
    assert_eq!(a.ask(&k, "Jozef", "c", T0), Access::Waiting);
}

#[test]
fn the_learning_days_end_and_keep_the_phones_they_saw() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), Some(T0 + DAY));
    let (seen, new) = (key(), key());
    a.login(&seen, "Jozef", session(), T0);
    assert!(a.may_join(Some(&new), T0 + DAY - 1));
    assert!(!a.may_join(Some(&new), T0 + DAY));
    assert!(a.may_join(Some(&seen), T0 + DAY));
}

#[test]
fn a_broken_list_is_set_aside() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("phones.json"), "{oops").unwrap();
    let a = list(dir.path(), None);
    assert!(a.view(T0).phones.is_empty());
    approve(&a, &key(), "Jozef", T0);
    let aside = std::fs::read_to_string(dir.path().join("phones.json.broken")).unwrap();
    assert_eq!(aside, "{oops");
}

#[test]
fn learn_until_is_a_real_date() {
    let at = |d: &str| {
        PhoneAccessConfig {
            learn_until: Some(d.into()),
        }
        .learn_until_s()
    };
    assert_eq!(at("2026-12-28"), Ok(Some(1_798_416_000)));
    assert_eq!(PhoneAccessConfig::default().learn_until_s(), Ok(None));
    for bad in [
        "28.12.2026",
        "2026-02-30",
        "2026-13-01",
        "2026-12-28T00",
        "",
        "2026-1-1",
    ] {
        assert!(at(bad).is_err(), "{bad}");
    }
}

#[test]
fn the_cookie_is_read_back_and_a_foreign_one_is_not() {
    let k = key();
    let set = k.set_cookie(true);
    for part in [
        "HttpOnly",
        "SameSite=Lax",
        "Secure",
        "Max-Age=34560000",
        "Path=/",
    ] {
        assert!(set.contains(part), "{set}");
    }
    assert!(!k.set_cookie(false).contains("Secure"));
    let pair = set.split(';').next().unwrap();
    assert_eq!(
        DeviceKey::from_cookies(Some(&format!("a=b; {pair}"))),
        Some(k)
    );
    for bad in [None, Some("interkom_device=abc"), Some("other=1")] {
        assert_eq!(DeviceKey::from_cookies(bad), None);
    }
}

// ---- the routes ----------------------------------------------------------------------------------

async fn serve(app: axum::Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    base
}

const MATRIX: &str = r#"
[hub]
bind = "0.0.0.0:8790"
vban_bind = "0.0.0.0:6980"
sample_rate = 48000
block_frames = 256

[[participant]]
name = "cutters"
role = "cutters"
adapter = "none"
in_channels = 0
out_channels = 2
"#;

/// Both listeners on one list: (phone base, cutter base).
async fn listeners(access: &PhoneAccess, dir: &Path) -> (String, String) {
    let m = Matrix::from_toml(MATRIX).unwrap();
    let hub = intercom_hub::state::HubState::snapshot(&m, "t", &[]);
    let (_tx, live) = tokio::sync::watch::channel(std::sync::Arc::new(hub));
    let state = ControlState {
        levels: m.levels.clone(),
        live,
        levels_file: dir.join("levels.toml"),
        cameras: Default::default(),
    };
    let phone = phone_router(PhoneApi::new(None).with_access(Some(access.clone())));
    let cutter = control_router_with(state, None, Some((access.clone(), None)));
    (serve(phone).await, serve(cutter).await)
}

async fn ask(base: &str, cookie: Option<&str>, name: &str) -> (Value, String) {
    let mut r = reqwest::Client::new()
        .post(format!("{base}/api/phone/access"))
        .json(&json!({ "display": name }));
    if let Some(c) = cookie {
        r = r.header("cookie", c);
    }
    let r = r.send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let set = r.headers()["set-cookie"].to_str().unwrap().to_string();
    let pair = set.split(';').next().unwrap().to_string();
    (r.json::<Value>().await.unwrap()["state"].clone(), pair)
}

#[tokio::test]
async fn the_cutter_s_answers_reach_the_phone() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    let (phone, cutter) = listeners(&a, dir.path()).await;
    let http = reqwest::Client::new();
    let view = || async {
        let r = reqwest::get(format!("{cutter}/api/access")).await.unwrap();
        r.json::<Value>().await.unwrap()
    };
    // Without the cookie: a cookie, and no question yet.
    let (state, cookie) = ask(&phone, None, "Jozef").await;
    assert_eq!(state, "waiting");
    assert_eq!(view().await["waiting"], json!([]));
    let (state, same) = ask(&phone, Some(&cookie), "Jozef\n<b>").await;
    assert_eq!((state, same), (json!("waiting"), cookie.clone()));
    let v = view().await;
    assert_eq!(v["waiting"][0]["name"], "Jozef <b>");
    let r = reqwest::get(format!("{cutter}/api/access/waiting"))
        .await
        .unwrap();
    assert_eq!(r.json::<Value>().await.unwrap(), v["waiting"]);
    let url = format!(
        "{cutter}/api/access/{}",
        v["waiting"][0]["id"].as_str().unwrap()
    );
    let yes = http.post(&url).json(&json!({"approve": true})).send().await;
    assert_eq!(yes.unwrap().status().as_u16(), 204);
    let gone = http.post(&url).json(&json!({"approve": true})).send().await;
    assert_eq!(gone.unwrap().status().as_u16(), 404);
    assert_eq!(ask(&phone, Some(&cookie), "").await.0, "approved");
    assert_eq!(view().await["phones"][0]["name"], "Jozef <b>");
    assert_eq!(
        http.delete(&url).send().await.unwrap().status().as_u16(),
        204
    );
    assert_eq!(
        http.delete(&url).send().await.unwrap().status().as_u16(),
        404
    );
    assert_eq!(ask(&phone, Some(&cookie), "Jozef").await.0, "waiting");
}

#[tokio::test]
async fn the_cutter_s_routes_are_not_on_the_phone_listener() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    let (phone, cutter) = listeners(&a, dir.path()).await;
    let r = reqwest::get(format!("{phone}/api/access")).await.unwrap();
    assert_eq!(r.status().as_u16(), 404);
    let foreign = reqwest::Client::new()
        .get(format!("{cutter}/api/access"))
        .header("host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status().as_u16(), 403);
}

#[tokio::test]
async fn a_hub_without_the_table_lets_every_phone_in() {
    let phone = serve(phone_router(PhoneApi::new(None))).await;
    let m = Matrix::from_toml(MATRIX).unwrap();
    let hub = intercom_hub::state::HubState::snapshot(&m, "t", &[]);
    let state = ControlState {
        levels: m.levels.clone(),
        live: tokio::sync::watch::channel(std::sync::Arc::new(hub)).1,
        levels_file: "levels.toml".into(),
        cameras: Default::default(),
    };
    // The level page and the tray ask every hub: "no list" is an answer, not an error.
    let cutter = serve(control_router_with(state, None, None)).await;
    let r = reqwest::get(format!("{cutter}/api/access")).await.unwrap();
    assert_eq!(r.json::<Value>().await.unwrap(), Value::Null);
    let r = reqwest::Client::new()
        .post(format!("{phone}/api/phone/access"))
        .json(&json!({"display": ""}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.json::<Value>().await.unwrap(),
        json!({"state": "approved"})
    );
}
