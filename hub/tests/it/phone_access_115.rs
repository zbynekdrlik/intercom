//! intercom#115 (owner 23.12.2026): the cutter approves a new cameraman; the approval ends after a
//! year without a login. The rules without HTTP, then both listeners' routes.

use std::path::Path;

use intercom_hub::levels_http::{control_router_with, ControlState};
use intercom_hub::matrix::Matrix;
use intercom_hub::phone_access::{
    now_s, Access, DeviceKey, Joined, Login, PhoneAccess, PhoneAccessConfig, TakenOff, APPROVAL_S,
    LEARNED_AFTER_S, MAX_LEARNED_PER_CLIENT, MAX_PHONES, MAX_REFUSED_PER_CLIENT, MAX_WAITING,
    MAX_WAITING_PER_CLIENT, MAX_WAITING_REMOTE, REFUSED_S, WAITING_S,
};
use intercom_hub::phone_access_http::joined;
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

/// The cutter's answer, written like the route writes it; `false` = nobody to answer.
fn decide(a: &PhoneAccess, id: &str, yes: bool, now: i64) -> bool {
    a.decide(id, yes, now).map(|s| a.write(s)).is_some()
}

/// A login of a phone on the list, written.
fn login(a: &PhoneAccess, k: &DeviceKey, name: &str, s: PhoneId, now: i64) {
    let Ok(Login::Known(done)) = a.login(k, name, "c", s, &|_| true, now) else {
        panic!("{name} is not on the list");
    };
    done.save.into_iter().for_each(|s| a.write(s));
}

/// A phone that connected in the learning days, written.
fn learn(a: &PhoneAccess, k: &DeviceKey, client: &str, s: PhoneId, now: i64) -> bool {
    let login = a.login(k, "Jozef", client, s, &|_| true, now);
    let learned = a.learn(k, "Jozef", client, s, &|_| true, now);
    assert_eq!(matches!(login, Ok(Login::ToLearn)), learned.is_ok());
    learned.map(|j| a.write(j.save.unwrap())).is_ok()
}

/// `name` asks from its own address and the cutter says yes.
fn approve(a: &PhoneAccess, k: &DeviceKey, name: &str, now: i64) -> String {
    assert_eq!(a.ask(k, name, name, now), Access::Waiting);
    let id = a.view(now).waiting.last().unwrap().id.clone();
    assert!(decide(a, &id, true, now));
    id
}

#[test]
fn a_newcomer_waits_and_joins_only_after_the_cutter_s_yes() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    let k = key();
    assert!(!a.may_join(Some(&k), "c", T0) && !a.may_join(None, "c", T0));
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
    assert!(!a.may_join(Some(&k), "c", T0 + 2));
    assert!(decide(&a, &waiting[0].id, true, T0 + 3));
    assert!(!decide(&a, &waiting[0].id, true, T0 + 3), "answered once");
    assert_eq!(a.ask(&k, "", "c", T0 + 4), Access::Approved);
    assert!(a.may_join(Some(&k), "c", T0 + 4) && !a.may_join(Some(&key()), "c", T0 + 4));
    // A restart of the hub keeps it, and the file holds no key.
    assert!(list(dir.path(), None).may_join(Some(&k), "c", T0 + 5));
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
    let at = T0 + 300 * DAY;
    login(&a, &k, "Jozef", session(), at);
    assert!(a.may_join(Some(&k), "c", T0 + APPROVAL_S + DAY));
    let a = list(dir.path(), None);
    assert!(a.may_join(Some(&k), "c", at + APPROVAL_S));
    assert!(!a.may_join(Some(&k), "c", at + APPROVAL_S + 1));
    assert_eq!(
        a.ask(&k, "Jozef", "c", at + APPROVAL_S + 1),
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
        assert!(decide(&a, &id, false, now));
        assert_eq!(a.ask(k, "X", "c", now), Access::Denied);
    };
    refuse(&k, T0);
    assert_eq!(a.ask(&k, "X", "c", T0 + REFUSED_S - 1), Access::Denied);
    assert_eq!(a.ask(&k, "X", "c", T0 + REFUSED_S), Access::Waiting);
    let id = a.view(T0 + REFUSED_S).waiting[0].id.clone();
    decide(&a, &id, true, T0 + REFUSED_S);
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
        assert_eq!(a.ask(&key(), "X", "203.0.113.200", T0), Access::Waiting);
    }
    assert_eq!(a.view(T0).waiting.len(), MAX_WAITING_PER_CLIENT);
    for i in 0..10 {
        a.ask(&key(), "X", &format!("203.0.113.{i}"), T0);
    }
    // Strangers never take the last places from the venue's own network.
    assert_eq!(a.view(T0).waiting.len(), MAX_WAITING_REMOTE);
    for i in 0..10 {
        a.ask(&key(), "X", &format!("10.77.9.{i}"), T0);
    }
    let v = a.view(T0);
    assert_eq!(v.waiting.len(), MAX_WAITING);
    assert!(v.more > 0, "the cutter sees that more are waiting");
    // A phone that stopped asking makes room.
    assert!(a.view(T0 + WAITING_S + 1).waiting.is_empty());
}

#[test]
fn a_no_can_be_taken_back() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    let k = key();
    a.ask(&k, "Jozef", "c", T0);
    let id = a.view(T0).waiting[0].id.clone();
    assert!(decide(&a, &id, false, T0));
    assert_eq!(a.view(T0).refused[0].name, "Jozef");
    assert!(decide(&a, &id, true, T0 + 5));
    assert!(a.view(T0 + 5).refused.is_empty() && a.may_join(Some(&k), "c", T0 + 5));
}

#[test]
fn a_phone_taken_off_asks_again_also_in_the_learning_days() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), Some(T0 + DAY));
    let (k, tab1, tab2) = (key(), session(), session());
    assert!(a.may_join(None, "c", T0));
    assert_eq!(a.ask(&k, "", "c", T0), Access::Approved);
    assert!(learn(&a, &k, "c", tab1, T0));
    login(&a, &k, "Jozef", tab2, T0);
    let id = a.view(T0).phones[0].id.clone();
    let (sessions, save) = a.remove(&id, T0).unwrap();
    a.write(save);
    assert_eq!(sessions, [tab1, tab2], "every session ends");
    assert!(a.remove(&id, T0).is_none());
    // Taken off while its next offer was being answered: the caller ends that session.
    assert_eq!(
        a.login(&k, "Jozef", "c", session(), &|_| true, T0)
            .unwrap_err(),
        TakenOff
    );
    // Taken off between its answer and its connection (a second tab): the same.
    assert_eq!(
        a.learn(&k, "Jozef", "c", session(), &|_| true, T0)
            .unwrap_err(),
        TakenOff
    );
    let a = list(dir.path(), Some(T0 + DAY));
    assert!(!a.may_join(Some(&k), "c", T0));
    assert_eq!(a.ask(&k, "Jozef", "c", T0), Access::Waiting);
}

#[test]
fn the_learning_days_end_and_keep_the_phones_they_saw() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), Some(T0 + DAY));
    let (seen, new) = (key(), key());
    assert!(learn(&a, &seen, "c", session(), T0));
    assert!(a.may_join(Some(&new), "c", T0 + DAY - 1));
    assert!(!a.may_join(Some(&new), "c", T0 + DAY));
    assert!(a
        .learn(&new, "X", "c", session(), &|_| true, T0 + DAY)
        .is_err());
    assert!(a.may_join(Some(&seen), "c", T0 + DAY));
    // Final only after an hour: a clock that jumped ahead and was corrected ends nothing.
    assert!(a.end_learning(T0 + 60 * DAY).is_none());
    assert!(a.end_learning(T0 + 1).is_none() && a.may_join(Some(&new), "c", T0 + 1));
    assert!(a.end_learning(T0 + DAY).is_none());
    a.write(a.end_learning(T0 + DAY + LEARNED_AFTER_S).unwrap());
    assert!(a.end_learning(T0 + DAY + LEARNED_AFTER_S).is_none(), "once");
    // A clock set back opens nothing; a new date in the config does.
    assert!(!list(dir.path(), Some(T0 + DAY)).may_join(Some(&new), "c", T0));
    assert!(list(dir.path(), Some(T0 + 9 * DAY)).may_join(Some(&new), "c", T0 + 8 * DAY));
}

#[test]
fn one_address_cannot_fill_the_list_in_the_learning_days() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), Some(T0 + DAY));
    for _ in 0..MAX_LEARNED_PER_CLIENT {
        assert!(learn(&a, &key(), "one", session(), T0));
    }
    assert!(!learn(&a, &key(), "one", session(), T0));
    // The next one there is a question for the cutter, not a phone he cannot see.
    assert_eq!(a.ask(&key(), "X", "one", T0), Access::Waiting);
    assert!(!a.may_join(None, "one", T0));
    assert!(learn(&a, &key(), "two", session(), T0));
}

#[test]
fn a_yes_on_a_full_list_takes_the_longest_unused_place() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), Some(T0 + DAY));
    let (first, last) = (key(), key());
    for i in 0..MAX_PHONES {
        let k = if i == 0 { first.clone() } else { key() };
        let t = T0 + i as i64;
        assert!(a
            .learn(&k, "X", &format!("c{i}"), session(), &|_| true, t)
            .is_ok());
    }
    let t = T0 + DAY;
    assert!(a.may_join(Some(&first), "c", t));
    approve(&a, &last, "Nový", t);
    assert!(a.may_join(Some(&last), "c", t) && !a.may_join(Some(&first), "c", t));
    assert_eq!(a.view(t).phones.len(), MAX_PHONES);
}

#[test]
fn a_wrong_clock_erases_no_approval() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    let k = key();
    approve(&a, &k, "Jozef", T0);
    // Years ahead: not valid then, but nothing is forgotten, also not by a write.
    let ahead = T0 + 3 * APPROVAL_S;
    assert!(a.view(ahead).phones.is_empty() && !a.may_join(Some(&k), "c", ahead));
    approve(&a, &key(), "Iný", ahead);
    assert!(a.may_join(Some(&k), "c", T0 + 1));
    // Months back: the login does not make the phone old.
    login(&a, &k, "Jozef", session(), T0 - 300 * DAY);
    assert!(list(dir.path(), None).may_join(Some(&k), "c", T0 + APPROVAL_S));
}

#[test]
fn a_login_stamped_years_ahead_comes_back_with_the_next_one() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    let k = key();
    approve(&a, &k, "Jozef", T0 + 10 * APPROVAL_S);
    login(&a, &k, "Jozef", session(), T0);
    assert_eq!(a.view(T0).phones[0].last_login_s, T0);
    assert!(!a.may_join(Some(&k), "c", T0 + APPROVAL_S + 1));
}

#[test]
fn a_second_back_forgets_neither_a_question_nor_a_no() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    let (asked, refused) = (key(), key());
    a.ask(&refused, "Cudzí", "10.0.0.1", T0);
    let id = a.view(T0).waiting[0].id.clone();
    assert!(decide(&a, &id, false, T0));
    a.ask(&asked, "Jozef", "10.0.0.2", T0);
    let v = a.view(T0 - 1);
    assert_eq!((v.waiting.len(), v.refused.len()), (1, 1));
}

#[test]
fn the_oldest_of_too_many_sessions_is_handed_back_to_be_ended() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    let (k, first) = (key(), session());
    approve(&a, &k, "Jozef", T0);
    login(&a, &k, "Jozef", first, T0);
    let mut ended = Vec::new();
    for _ in 0..8 {
        let Ok(Login::Known(Joined { end, .. })) =
            a.login(&k, "Jozef", "c", session(), &|_| true, T0)
        else {
            panic!("on the list");
        };
        ended.extend(end);
    }
    assert_eq!(ended, [first]);
    // One that is over makes room instead of a live one.
    let last = session();
    let Ok(Login::Known(Joined { end, .. })) = a.login(&k, "Jozef", "c", last, &|_| false, T0)
    else {
        panic!("on the list");
    };
    assert_eq!(end, None);
}

#[test]
fn the_cutter_keeps_the_name_he_approved_until_the_phone_gives_another() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    let (k, s) = (key(), session());
    approve(&a, &k, "Jozef", T0);
    login(&a, &k, "Kameraman", s, T0);
    assert_eq!(a.view(T0).phones[0].name, "Jozef");
    a.write(a.rename(s, "Jozef Novák", T0).unwrap());
    assert!(a.rename(s, "Jozef Novák", T0).is_none() && a.rename(session(), "X", T0).is_none());
    assert_eq!(
        list(dir.path(), None).view(T0).phones[0].name,
        "Jozef Novák"
    );
}

#[test]
fn an_older_change_never_replaces_a_newer_file() {
    let dir = tempfile::tempdir().unwrap();
    let a = list(dir.path(), None);
    let k = key();
    a.ask(&k, "Jozef", "c", T0);
    let id = a.view(T0).waiting[0].id.clone();
    let yes = a.decide(&id, true, T0).unwrap();
    let (_, off) = a.remove(&id, T0).unwrap();
    a.write(off);
    a.write(yes);
    assert!(!list(dir.path(), None).may_join(Some(&k), "c", T0));
}

#[test]
fn a_list_that_cannot_be_read_or_set_aside_is_not_written_over() {
    // A directory in its place: not readable as a file. It is set aside like a broken file.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("phones.json")).unwrap();
    let a = list(dir.path(), None);
    assert!(dir.path().join("phones.json.broken").is_dir());
    approve(&a, &key(), "Jozef", T0);
    assert!(dir.path().join("phones.json").is_file());
    // The place aside is taken by a directory that is not empty: the old bytes stay.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("phones.json"), "{oops").unwrap();
    std::fs::create_dir_all(dir.path().join("phones.json.broken/x")).unwrap();
    let a = list(dir.path(), None);
    let k = key();
    approve(&a, &k, "Jozef", T0);
    assert!(a.may_join(Some(&k), "c", T0), "the change holds in memory");
    let kept = std::fs::read_to_string(dir.path().join("phones.json")).unwrap();
    assert_eq!(kept, "{oops");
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
            ..Default::default()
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
    assert_eq!(state, "new");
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

// ---- the offer route on the real leg ------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn an_unapproved_offer_is_refused_and_a_learned_phone_can_be_taken_off() {
    use crate::webrtc_phone::*;
    use std::sync::{atomic::AtomicBool, Arc};
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let asks = list(dir.path(), None);
    let hub = start_hub_with(2, None, Some(asks.clone())).await;
    let offer = json!({"sdp": "v=0", "display": "X"});
    let (status, _) = post(&format!("{}/api/phone/offer", hub.base), offer.clone()).await;
    assert_eq!(status, 403);
    assert!(asks.view(now_s()).phones.is_empty());

    let dir = tempfile::tempdir().unwrap();
    let learns = list(dir.path(), Some(now_s() + DAY));
    let hub = start_hub_with(4, None, Some(learns.clone())).await;
    // An answered or refused offer alone puts nobody on the list.
    let (status, _) = post(&format!("{}/api/phone/offer", hub.base), offer).await;
    assert_eq!(status, 400);
    // Nor an answered one whose phone never connects.
    let bare = json!({"sdp": bare_offer(), "display": "Nikto"});
    let (status, _) = post(&format!("{}/api/phone/offer", hub.base), bare).await;
    assert_eq!(status, 200);
    let (base, stop) = (hub.base.clone(), Arc::new(AtomicBool::new(false)));
    let end = stop.clone();
    let phone = tokio::task::spawn_blocking(move || {
        run_client(base, "Jozef", Duration::from_secs(30), end)
    });
    wait_for("the phone is learned", 20, || {
        !learns.view(now_s()).phones.is_empty()
    })
    .await;
    let v = learns.view(now_s());
    assert_eq!((v.phones.len(), v.phones[0].name.as_str()), (1, "Jozef"));
    let (sessions, _save) = learns.remove(&v.phones[0].id, now_s()).unwrap();
    assert_eq!(sessions.len(), 1);
    assert!(hub.shared.connected_name(&sessions[0]).is_some());
    hub.leg.close(sessions[0]).await.unwrap();
    wait_for("its session ended", 5, || {
        !hub.shared.connected_name(&sessions[0]).is_some()
    })
    .await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    phone.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_taken_off_while_it_joins_is_disconnected() {
    use crate::webrtc_phone::*;
    use std::sync::{atomic::AtomicBool, Arc};
    use std::time::Duration;

    let hub = start_hub(2).await;
    let (base, stop) = (hub.base.clone(), Arc::new(AtomicBool::new(false)));
    let id_out = Arc::new(std::sync::Mutex::new(None));
    let opts = ClientOpts {
        base,
        display: "Jozef".into(),
        run_for: Duration::from_secs(30),
        stop: stop.clone(),
        id_out: id_out.clone(),
        ..Default::default()
    };
    let phone = tokio::task::spawn_blocking(move || run_client_with(opts));
    let phones = || hub.shared.snapshot().phones;
    wait_for("connected", 20, || phones().iter().any(|p| p.connected)).await;
    let session = PhoneId::parse(id_out.lock().unwrap().as_ref().unwrap()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let access = list(dir.path(), None);
    let stays = joined(
        &access,
        &hub.leg,
        &key(),
        "Jozef".into(),
        "c".into(),
        session,
    )
    .await;
    assert!(!stays, "the offer route answers 403");
    wait_for("its session ended", 5, || phones().is_empty()).await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    phone.await.unwrap();
}

#[test]
fn the_shipped_configs_ask_the_cutter_and_name_each_other() {
    let shipped = |toml: &str| {
        let m = Matrix::from_toml(toml).unwrap();
        m.phone_access.expect("the cutter is asked")
    };
    let snv = shipped(include_str!("../../../intercom.strih-snv.toml"));
    assert_eq!(snv.learn_until_s(), Ok(Some(1_798_416_000)));
    assert_eq!(snv.other_hubs, ["https://interkom-pp.newlevel.media"]);
    // After the services of 30.12.2026 and 3.1.2027.
    let pp = shipped(include_str!("../../../intercom.strih-pp.toml"));
    assert_eq!(pp.learn_until_s(), Ok(Some(1_799_020_800)));
    assert_eq!(
        pp.other_hubs,
        [
            "https://interkom.newlevel.media",
            "https://interkom-snv.newlevel.media"
        ]
    );
    let e = Matrix::from_toml(&format!("{MATRIX}\n[phone_access]\n")).unwrap_err();
    assert!(e.to_string().contains("[phone_access] needs"), "{e}");
}
