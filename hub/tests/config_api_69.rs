//! intercom#69 line B: `/api/config` + `/api/schema` + `/api/sources` on the main listener, the
//! av-rig contract dcontroller sets the level sliders and the alive pip through. Real routers on a
//! real `http_serve` listener (the hub's own accept loop, which attaches the TCP peer as
//! `ConnectInfo`), real `Levels` from the deployed strih-snv TOML, a real state file.

use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use intercom_hub::config_api::{
    config_router, etag, if_match_matches, parse_put, schema, ConfigState, Controllers, RefusalLog,
    REFUSAL_LOG_WINDOW,
};
use intercom_hub::dante_guard::DanteGuard;
use intercom_hub::http::{router, AppState};
use intercom_hub::levels_http::{control_router, ControlState};
use intercom_hub::matrix::Matrix;
use intercom_hub::state::HubState;
use intercom_hub::status::StatusBoard;
use intercom_hub::turn::TurnMinter;
use serde_json::{json, Value};

const SNV: &str = include_str!("../../intercom.strih-snv.toml");

#[derive(Clone, Default)]
struct HubLog(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for HubLog {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for HubLog {
    type Writer = HubLog;
    fn make_writer(&'a self) -> HubLog {
        self.clone()
    }
}

fn hub_log() -> &'static HubLog {
    static LOG: OnceLock<HubLog> = OnceLock::new();
    LOG.get_or_init(|| {
        let log = HubLog::default();
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(log.clone())
            .init();
        log
    })
}

fn log_text() -> String {
    String::from_utf8_lossy(&hub_log().0.lock().unwrap()).into_owned()
}

struct Hub {
    base: String,
    control: String,
    file: std::path::PathBuf,
    m: Matrix,
    _dir: tempfile::TempDir,
}

/// The main listener (the hub's router + the config routes, as `main.rs` merges them) and the
/// loopback control listener, both on `http_serve::serve`, sharing one `Levels` and one file.
async fn hub(controllers: Controllers) -> Hub {
    hub_with_file(controllers, None).await
}

/// [`hub`] with the state file at `file` (`None` = a fresh temp file).
async fn hub_with_file(controllers: Controllers, file: Option<std::path::PathBuf>) -> Hub {
    hub_log();
    let m = Matrix::from_toml(SNV).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = file.unwrap_or_else(|| dir.path().join("levels.toml"));
    let stats = vec![Default::default(); m.participants.len()];
    let (_tx, rx) = tokio::sync::watch::channel(Arc::new(HubState::snapshot(&m, "1.9.50", &stats)));
    std::mem::forget(_tx);
    let app = router(AppState {
        live: rx.clone(),
        video: None,
        turn: Arc::new(TurnMinter::load(
            None,
            std::path::Path::new("/nonexistent/turn.toml"),
            "http://127.0.0.1:9/keys",
        )),
        status: Arc::new(StatusBoard::new()),
    })
    .merge(config_router(ConfigState::new(
        m.levels.clone(),
        file.clone(),
        controllers,
    )));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(intercom_hub::http_serve::serve(
        listener,
        app,
        DanteGuard::new(None, Vec::new()),
        std::future::pending(),
    ));
    let ctl = control_router(ControlState {
        levels: m.levels.clone(),
        live: rx,
        levels_file: file.clone(),
        cameras: Default::default(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(intercom_hub::http_serve::serve(
        listener,
        ctl,
        DanteGuard::new(None, Vec::new()),
        std::future::pending(),
    ));
    Hub {
        base,
        control,
        file,
        m,
        _dir: dir,
    }
}

fn loopback_controller() -> Controllers {
    Controllers::from_ips(["127.0.0.1".parse::<IpAddr>().unwrap()])
}

async fn get_config(h: &Hub) -> (Value, String) {
    let r = reqwest::get(format!("{}/api/config", h.base))
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["cache-control"], "no-store");
    let tag = r.headers()["etag"].to_str().unwrap().to_string();
    (r.json().await.unwrap(), tag)
}

async fn put(
    h: &Hub,
    body: &Value,
    if_match: Option<&str>,
    xff: Option<&str>,
) -> reqwest::Response {
    let mut req = reqwest::Client::new()
        .put(format!("{}/api/config", h.base))
        .header("user-agent", "dcontroller/0.9.1")
        .header("x-dcontroller-user", "jozef@example.org")
        .json(body);
    if let Some(t) = if_match {
        req = req.header("if-match", t);
    }
    if let Some(x) = xff {
        req = req
            .header("x-forwarded-for", x)
            .header("cf-connecting-ip", x);
    }
    req.send().await.unwrap()
}

fn slider_db(state: &Value, name: &str) -> (f64, bool) {
    let l = state["levels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == name)
        .unwrap();
    (l["db"].as_f64().unwrap(), l["muted"].as_bool().unwrap())
}

#[tokio::test]
async fn get_config_lists_every_slider_and_the_pip_with_an_etag() {
    let h = hub(Controllers::none()).await;
    let (v, tag) = get_config(&h).await;
    eprintln!(
        "GET /api/config ETag {tag}\n{}",
        serde_json::to_string_pretty(&v).unwrap()
    );
    let names: Vec<&str> = h.m.levels.specs().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(v["levels"].as_object().unwrap().len(), names.len());
    for n in names {
        assert_eq!(v["levels"][n], json!({"db": 0.0, "muted": false}), "{n}");
    }
    assert_eq!(v["pip"], json!({"enabled": true}));
    assert!(
        tag.starts_with('"') && tag.ends_with('"') && tag.len() == 18,
        "{tag}"
    );
    // The same values, the same tag.
    assert_eq!(get_config(&h).await.1, tag);
}

#[tokio::test]
async fn put_needs_if_match_and_refuses_a_stale_one() {
    let h = hub(loopback_controller()).await;
    let (mut v, tag) = get_config(&h).await;
    v["levels"]["cam3"]["db"] = json!(-12.5);

    let r = put(&h, &v, None, None).await;
    assert_eq!(r.status(), 428);
    assert!(r.json::<Value>().await.unwrap()["error"]
        .as_str()
        .unwrap()
        .contains("If-Match"));

    for stale in ["\"0000000000000000\"", "*", &format!("W/{tag}")] {
        let r = put(&h, &v, Some(stale), None).await;
        assert_eq!(r.status(), 412, "{stale}");
        assert_eq!(
            r.headers()["etag"].to_str().unwrap(),
            tag,
            "412 names the current tag"
        );
    }
    assert_eq!(get_config(&h).await.0["levels"]["cam3"]["db"], json!(0.0));

    // A loopback change in between makes the first reader's tag stale.
    reqwest::Client::new()
        .put(format!("{}/api/levels/foh", h.control))
        .json(&json!({"db": 3.0, "muted": false}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let r = put(&h, &v, Some(&tag), None).await;
    assert_eq!(r.status(), 412);
    assert_eq!(get_config(&h).await.0["levels"]["cam3"]["db"], json!(0.0));
}

#[tokio::test]
async fn a_put_applies_live_persists_and_logs_who_before_and_after() {
    let h = hub(loopback_controller()).await;
    let (mut v, tag) = get_config(&h).await;
    v["levels"]["cam3"] = json!({"db": -12.5, "muted": false});
    v["levels"]["master"] = json!({"db": 3.0, "muted": true});
    v["pip"]["enabled"] = json!(false);
    let r = put(&h, &v, Some(&format!("\"x\", {tag}")), None).await;
    assert_eq!(r.status(), 200);
    let new_tag = r.headers()["etag"].to_str().unwrap().to_string();
    let applied: Value = r.json().await.unwrap();
    assert_eq!(applied, v, "the answer is the applied config");
    assert_ne!(new_tag, tag);

    // GET /api/config and GET /api/state (main listener) read the new values.
    let (now, now_tag) = get_config(&h).await;
    assert_eq!((now, now_tag), (v.clone(), new_tag.clone()));
    let state: Value = reqwest::get(format!("{}/api/state", h.base))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(slider_db(&state, "cam3"), (-12.5, false));
    assert_eq!(slider_db(&state, "master"), (3.0, true));
    assert_eq!(state["pip"]["enabled"], json!(false));
    // The engine's factor moved (one set path: the atomics the mix reads).
    let i = h.m.levels.index_of("cam3").unwrap();
    assert!((h.m.levels.linear(i) - 10f32.powf(-12.5 / 20.0)).abs() < 1e-6);
    // The loopback page reads it too.
    let lv: Value = reqwest::get(format!("{}/api/levels", h.control))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(slider_db(&lv, "cam3"), (-12.5, false));

    // Persisted the way a loopback change is: the same file, the same shape.
    let file = std::fs::read_to_string(&h.file).unwrap();
    assert!(
        file.contains("[levels.cam3]\ndb = -12.5\nmuted = false"),
        "{file}"
    );
    assert!(file.contains("[pip]\nenabled = false"), "{file}");
    let fresh = Matrix::from_toml(SNV).unwrap();
    fresh.levels.load_file(&h.file);
    assert_eq!(fresh.levels.states()[i].db, -12.5);

    // Logged: the user, the agent, the peer, before and after.
    let log = log_text();
    let line = log
        .lines()
        .find(|l| {
            l.contains("config: PUT applied") && l.contains(r#""master":{"db":3.0,"muted":true}"#)
        })
        .unwrap_or_else(|| panic!("no PUT line in {log}"));
    assert!(
        line.contains("dcontroller_user=jozef@example.org"),
        "{line}"
    );
    assert!(line.contains("user_agent=dcontroller/0.9.1"), "{line}");
    assert!(line.contains("peer=127.0.0.1:"), "{line}");
    assert!(
        line.contains(r#""cam3":{"db":0.0,"muted":false}"#),
        "before: {line}"
    );
    assert!(
        line.contains(r#""cam3":{"db":-12.5,"muted":false}"#),
        "after: {line}"
    );
}

#[tokio::test]
async fn a_peer_not_in_the_site_file_gets_403_whatever_its_headers_say() {
    let h = hub(Controllers::from_ips(["10.77.9.50"
        .parse::<IpAddr>()
        .unwrap()]))
    .await;
    let (mut v, tag) = get_config(&h).await;
    v["levels"]["cam3"]["db"] = json!(-6.0);
    // The test client is 127.0.0.1; forwarding headers naming the controller change nothing.
    for xff in [None, Some("10.77.9.50")] {
        let r = put(&h, &v, Some(&tag), xff).await;
        assert_eq!(r.status(), 403, "{xff:?}");
        let e: Value = r.json().await.unwrap();
        let want = if xff.is_some() {
            "proxy"
        } else {
            "controllers"
        };
        assert!(e["error"].as_str().unwrap().contains(want), "{e}");
    }
    assert_eq!(get_config(&h).await.0["levels"]["cam3"]["db"], json!(0.0));

    // No site file = no controller = 403 before anything else (no If-Match needed to be refused).
    let h = hub(Controllers::none()).await;
    let r = put(&h, &v, None, None).await;
    assert_eq!(r.status(), 403);
}

#[tokio::test]
async fn a_refused_field_is_400_naming_it_and_changes_nothing() {
    let h = hub(loopback_controller()).await;
    let (v, tag) = get_config(&h).await;
    let cases: Vec<(Value, &str)> = vec![
        (
            {
                let mut b = v.clone();
                b["levels"]["nope"] = json!({"db": 0.0, "muted": false});
                b
            },
            "levels.nope",
        ),
        (
            {
                let mut b = v.clone();
                b["levels"]["cam3"]["db"] = json!(-61.0);
                b
            },
            "levels.cam3.db",
        ),
        (
            {
                let mut b = v.clone();
                b["levels"]["cam3"]["db"] = json!(13.0);
                b
            },
            "levels.cam3.db",
        ),
        (
            {
                let mut b = v.clone();
                b["levels"]["cam3"]["db"] = json!("loud");
                b
            },
            "levels.cam3.db",
        ),
        (
            {
                let mut b = v.clone();
                b["levels"]["cam3"]["muted"] = json!(1);
                b
            },
            "levels.cam3.muted",
        ),
        (
            {
                let mut b = v.clone();
                b["levels"]["cam3"]["gain"] = json!(1);
                b
            },
            "levels.cam3.gain",
        ),
        (
            {
                let mut b = v.clone();
                b["levels"].as_object_mut().unwrap().remove("cam3");
                b
            },
            "levels.cam3",
        ),
        (
            {
                let mut b = v.clone();
                b.as_object_mut().unwrap().remove("pip");
                b
            },
            "pip",
        ),
        (
            {
                let mut b = v.clone();
                b["pip"] = json!({"enabled": "yes"});
                b
            },
            "pip.enabled",
        ),
        (
            {
                let mut b = v.clone();
                b["extra"] = json!(1);
                b
            },
            "extra",
        ),
    ];
    for (body, field) in cases {
        let r = put(&h, &body, Some(&tag), None).await;
        assert_eq!(r.status(), 400, "{field}");
        let e: Value = r.json().await.unwrap();
        assert!(
            e["error"].as_str().unwrap().starts_with(field),
            "{field}: {e}"
        );
    }
    let r = reqwest::Client::new()
        .put(format!("{}/api/config", h.base))
        .header("if-match", &tag)
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let (after, after_tag) = get_config(&h).await;
    assert_eq!((after, after_tag), (v, tag));
    assert!(!h.file.exists(), "a refused PUT writes nothing");
}

#[tokio::test]
async fn schema_and_sources_follow_the_contract() {
    let h = hub(Controllers::none()).await;
    let s: Value = reqwest::get(format!("{}/api/schema", h.base))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    eprintln!(
        "GET /api/schema\n{}",
        serde_json::to_string_pretty(&s).unwrap()
    );
    assert_eq!(s["type"], "object");
    let cam3 = &s["properties"]["levels"]["properties"]["cam3"];
    assert_eq!(cam3["title"], "Kamera 3");
    let db = &cam3["properties"]["db"];
    assert_eq!(
        (
            db["type"].clone(),
            db["unit"].clone(),
            db["minimum"].clone(),
            db["maximum"].clone(),
            db["title"].clone()
        ),
        (
            json!("number"),
            json!("dB"),
            json!(-60.0),
            json!(12.0),
            json!("Kamera 3")
        )
    );
    assert_eq!(cam3["properties"]["muted"]["type"], "boolean");
    assert_eq!(
        s["properties"]["pip"]["properties"]["enabled"]["type"],
        "boolean"
    );
    assert_eq!(
        s["properties"]["levels"]["required"]
            .as_array()
            .unwrap()
            .len(),
        h.m.levels.len()
    );
    // The schema validates what GET /api/config says (every slider, both fields, nothing else).
    let (v, _) = get_config(&h).await;
    for (name, item) in v["levels"].as_object().unwrap() {
        let p = &s["properties"]["levels"]["properties"][name]["properties"];
        assert!(p["db"].is_object() && p["muted"].is_object(), "{name}");
        assert_eq!(item.as_object().unwrap().len(), 2);
    }
    let src: Value = reqwest::get(format!("{}/api/sources", h.base))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(src, json!({"errors": []}));
}

#[test]
fn a_hub_without_sliders_or_pip_has_an_empty_config() {
    let m = Matrix::from_toml(include_str!("../../intercom.stream-snv.toml")).unwrap();
    let c = intercom_hub::config_api::current_config(&m.levels);
    assert_eq!(serde_json::to_value(&c).unwrap(), json!({"levels": {}}));
    assert!(parse_put(&m.levels, br#"{"levels": {}}"#).is_ok());
    let e = parse_put(&m.levels, br#"{"levels": {}, "pip": {"enabled": true}}"#).unwrap_err();
    assert!(e.0.starts_with("pip"), "{e:?}");
    assert_eq!(schema(&m.levels)["required"], json!(["levels"]));
    assert_eq!(etag(&c), etag(&c));
}

#[test]
fn if_match_takes_a_list_but_never_a_weak_tag_or_a_star() {
    assert!(if_match_matches("\"ab\"", "\"ab\""));
    assert!(if_match_matches("\"x\" , \"ab\"", "\"ab\""));
    assert!(!if_match_matches("W/\"ab\"", "\"ab\""));
    assert!(!if_match_matches("*", "\"ab\""));
    assert!(!if_match_matches("ab", "\"ab\""));
}

#[test]
fn the_site_file_lists_ip_addresses_never_loopback() {
    let c = Controllers::parse_site("[control]\ncontrollers = [\"10.77.9.50\", \"::ffff:10.77.9.51\", \"10.77.9.50\"]\n[other]\nx = 1\n").unwrap();
    let want: Vec<IpAddr> = vec!["10.77.9.50".parse().unwrap(), "10.77.9.51".parse().unwrap()];
    assert_eq!(c.addrs(), want.as_slice());
    assert!(
        c.allows("::ffff:10.77.9.51".parse().unwrap()),
        "a v4-mapped peer is its IPv4"
    );
    assert!(!c.allows("10.77.9.52".parse().unwrap()));
    assert!(Controllers::parse_site("").unwrap().is_empty());
    assert!(Controllers::parse_site("[control]\n").unwrap().is_empty());
    for bad in [
        "[control]\ncontrollers = [\"127.0.0.1\"]",
        "[control]\ncontrollers = [\"::1\"]",
        "[control]\ncontrollers = [\"::ffff:127.0.0.1\"]",
        "[control]\ncontrollers = [\"0.0.0.0\"]",
        "[control]\ncontrollers = [\"dcontroller.lan\"]",
        "[control]\ncontrollers = [\"10.77.9.0/24\"]",
        "[control]\ncontroller = [\"10.77.9.50\"]",
        "[control\n",
    ] {
        assert!(Controllers::parse_site(bad).is_err(), "{bad}");
    }
    let dir = tempfile::tempdir().unwrap();
    // Missing and invalid files allow no one.
    assert!(Controllers::load_site(&dir.path().join("site.toml")).is_empty());
    let f = dir.path().join("bad.toml");
    std::fs::write(&f, "[control]\ncontrollers = [\"127.0.0.1\"]\n").unwrap();
    assert!(Controllers::load_site(&f).is_empty());
    let f = dir.path().join("good.toml");
    std::fs::write(&f, "[control]\ncontrollers = [\"10.77.9.50\"]\n").unwrap();
    assert_eq!(Controllers::load_site(&f).addrs().len(), 1);
}

#[test]
fn site_file_defaults_and_is_read_from_the_hub_toml() {
    let m = Matrix::from_toml(SNV).unwrap();
    assert_eq!(m.hub.site_file, "/etc/intercom-hub/site.toml");
    for toml in [
        include_str!("../../intercom.strih-snv.toml"),
        include_str!("../../intercom.strih-pp.toml"),
        include_str!("../../intercom.stream-snv.toml"),
        include_str!("../../intercom.stream-pp.toml"),
    ] {
        // The repository is public: no shipped TOML carries a controller or a site_file override.
        assert!(!toml.contains("controllers") && !toml.contains("site_file"));
    }
    let custom = SNV.replacen("[hub]\n", "[hub]\nsite_file = \"/tmp/x/site.toml\"\n", 1);
    assert_eq!(
        Matrix::from_toml(&custom).unwrap().hub.site_file,
        "/tmp/x/site.toml"
    );
}

#[test]
fn a_refusal_is_logged_once_a_minute_per_address() {
    let log = RefusalLog::default();
    let t0 = Instant::now();
    let a: IpAddr = "10.0.0.1".parse().unwrap();
    let b: IpAddr = "10.0.0.2".parse().unwrap();
    assert!(log.should_log(a, t0));
    assert!(!log.should_log(a, t0 + Duration::from_secs(59)));
    assert!(log.should_log(b, t0 + Duration::from_secs(1)));
    assert!(log.should_log(a, t0 + REFUSAL_LOG_WINDOW));
}

#[test]
fn the_main_wiring_loads_the_site_file_and_merges_the_config_routes() {
    let main = include_str!("../src/main.rs");
    assert!(main.contains("Controllers::load_site("));
    assert!(main.contains(".merge(intercom_hub::config_api::config_router(config_api))"));
}

/// A PUT with its own user header, so its log lines are this test's alone.
async fn put_as(
    h: &Hub,
    user: &str,
    body: &[u8],
    if_match: Option<&str>,
    extra: &[(&str, &str)],
) -> reqwest::Response {
    let mut req = reqwest::Client::new()
        .put(format!("{}/api/config", h.base))
        .header("user-agent", "dcontroller/0.9.1")
        .header("x-dcontroller-user", user)
        .header("content-type", "application/json")
        .body(body.to_vec());
    if let Some(t) = if_match {
        req = req.header("if-match", t);
    }
    for (k, v) in extra {
        req = req.header(*k, *v);
    }
    req.send().await.unwrap()
}

#[tokio::test]
async fn a_refusal_is_logged_once_per_address_over_http() {
    let h = hub(Controllers::none()).await;
    let (v, tag) = get_config(&h).await;
    let body = serde_json::to_vec(&v).unwrap();
    for _ in 0..3 {
        let r = put_as(&h, "refusal-count@example.org", &body, Some(&tag), &[]).await;
        assert_eq!(r.status(), 403);
    }
    let n = log_text()
        .lines()
        .filter(|l| {
            l.contains("PUT refused, not a direct request")
                && l.contains("refusal-count@example.org")
        })
        .count();
    assert_eq!(n, 1, "three refusals of one address, one line");
}

#[tokio::test]
async fn a_proxied_put_is_refused_even_from_a_controller() {
    let h = hub(loopback_controller()).await;
    let (mut v, tag) = get_config(&h).await;
    v["levels"]["cam3"]["db"] = json!(-6.0);
    let body = serde_json::to_vec(&v).unwrap();
    for (k, val) in [
        ("x-forwarded-for", "10.77.9.50"),
        ("forwarded", "for=10.77.9.50"),
        ("via", "1.1 nginx"),
        ("cf-connecting-ip", "1.2.3.4"),
        ("x-real-ip", "10.77.9.50"),
    ] {
        let r = put_as(&h, "proxied@example.org", &body, Some(&tag), &[(k, val)]).await;
        assert_eq!(r.status(), 403, "{k}");
        let e: Value = r.json().await.unwrap();
        assert!(e["error"].as_str().unwrap().contains(k), "{k}: {e}");
    }
    assert_eq!(get_config(&h).await.0["levels"]["cam3"]["db"], json!(0.0));
    // The same body straight from the controller goes through.
    let r = put_as(&h, "proxied@example.org", &body, Some(&tag), &[]).await;
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn a_body_is_read_only_from_a_controller_and_bounded() {
    let big = vec![b' '; intercom_hub::config_api::MAX_PUT_BYTES + 1];
    // A stranger: 403 before the body matters.
    let h = hub(Controllers::none()).await;
    let r = put_as(&h, "big@example.org", &big, Some("\"x\""), &[]).await;
    assert_eq!(r.status(), 403);
    // A controller: 413.
    let h = hub(loopback_controller()).await;
    let tag = get_config(&h).await.1;
    let r = put_as(&h, "big@example.org", &big, Some(&tag), &[]).await;
    assert_eq!(r.status(), 413);
}

#[tokio::test]
async fn a_failed_state_file_write_is_said_in_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    // A file inside a missing directory: the atomic write cannot create it.
    let file = dir.path().join("missing").join("levels.toml");
    let h = hub_with_file(loopback_controller(), Some(file)).await;
    let (mut v, tag) = get_config(&h).await;
    v["levels"]["cam3"]["db"] = json!(-6.0);
    let r = put(&h, &v, Some(&tag), None).await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()[intercom_hub::config_api::SAVED_HEADER], "false");
    // Applied live all the same.
    assert_eq!(get_config(&h).await.0["levels"]["cam3"]["db"], json!(-6.0));
    let h = hub(loopback_controller()).await;
    let (v, tag) = get_config(&h).await;
    let r = put(&h, &v, Some(&tag), None).await;
    assert_eq!(r.headers()[intercom_hub::config_api::SAVED_HEADER], "true");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_landing_between_the_get_and_the_put_makes_it_stale_under_the_lock() {
    let h = hub(loopback_controller()).await;
    let (mut v, tag) = get_config(&h).await;
    v["levels"]["cam3"]["db"] = json!(-6.0);
    // Hold the writer lock (as a loopback change does), start the PUT, change a slider while
    // still holding it, then release: the PUT's ETag check must run after, under the lock.
    let levels = h.m.levels.clone();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _w = levels.writer();
        held_tx.send(()).unwrap();
        go_rx.recv().unwrap();
        let i = levels.index_of("foh").unwrap();
        levels.set(i, 2.0, false).unwrap();
    });
    held_rx.recv().unwrap();
    let base = h.base.clone();
    let body = v.clone();
    let tag2 = tag.clone();
    let put = tokio::spawn(async move {
        reqwest::Client::new()
            .put(format!("{base}/api/config"))
            .header("if-match", tag2)
            .json(&body)
            .send()
            .await
            .unwrap()
            .status()
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!put.is_finished(), "the PUT waits for the writer lock");
    go_tx.send(()).unwrap();
    holder.join().unwrap();
    assert_eq!(put.await.unwrap(), 412);
    let now = get_config(&h).await.0;
    assert_eq!(now["levels"]["cam3"]["db"], json!(0.0));
    assert_eq!(now["levels"]["foh"]["db"], json!(2.0));
}

#[tokio::test]
async fn a_put_without_a_peer_address_is_refused() {
    // axum::serve without connect info: the handler sees no ConnectInfo.
    let m = Matrix::from_toml(SNV).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let app = config_router(ConfigState::new(
        m.levels.clone(),
        dir.path().join("levels.toml"),
        loopback_controller(),
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let c = intercom_hub::config_api::current_config(&m.levels);
    let r = reqwest::Client::new()
        .put(format!("http://{addr}/api/config"))
        .header("if-match", etag(&c))
        .json(&c)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
}

#[test]
fn a_db_a_hair_outside_the_range_is_refused_before_rounding() {
    let m = Matrix::from_toml(SNV).unwrap();
    let mut v = serde_json::to_value(intercom_hub::config_api::current_config(&m.levels)).unwrap();
    v["levels"]["cam3"]["db"] = json!(-60.0000001);
    let e = parse_put(&m.levels, v.to_string().as_bytes()).unwrap_err();
    assert!(e.0.starts_with("levels.cam3.db"), "{e:?}");
    v["levels"]["cam3"]["db"] = json!(-60.0);
    assert!(parse_put(&m.levels, v.to_string().as_bytes()).is_ok());
}

#[test]
fn a_hub_with_listeners_but_no_sliders_offers_no_pip() {
    // A cambox return is a listener leg, but there is no [[level]]: the pip has no live switch
    // and no stored value at start, so it is not a config field.
    let toml = r#"
[hub]
bind = "0.0.0.0:8790"
vban_bind = "0.0.0.0:6980"
sample_rate = 48000
block_frames = 256

[[participant]]
name = "cam7"
role = "cambox"
adapter = "vban"
host = "cam7.lan"
in_stream = "cam7"
out_stream = "cam7"
in_channels = 2
out_channels = 2

[[participant]]
name = "cam6"
role = "cambox"
adapter = "vban"
host = "cam6.lan"
in_stream = "cam6"
out_stream = "cam6"
in_channels = 2
out_channels = 2

[[point]]
src = "cam7"
in_ch = 1
dst = "cam6"
out_ch = 1
"#;
    let m = Matrix::from_toml(toml).unwrap();
    assert!(m.levels.pip().legs() > 0);
    let c = intercom_hub::config_api::current_config(&m.levels);
    assert_eq!(serde_json::to_value(&c).unwrap(), json!({"levels": {}}));
    assert!(parse_put(&m.levels, br#"{"levels": {}, "pip": {"enabled": false}}"#).is_err());
}

#[test]
fn an_ipv6_refusal_is_keyed_by_its_64() {
    use intercom_hub::config_api::refusal_key;
    let a: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
    let b: IpAddr = "2001:db8:1:2:bbbb::9".parse().unwrap();
    assert_eq!(refusal_key(a), refusal_key(b));
    assert_ne!(
        refusal_key(a),
        refusal_key("2001:db8:1:3::1".parse().unwrap())
    );
    assert_eq!(
        refusal_key("::ffff:10.0.0.1".parse().unwrap()),
        "10.0.0.1".parse::<IpAddr>().unwrap()
    );
    let log = RefusalLog::default();
    let t0 = Instant::now();
    assert!(log.should_log(a, t0));
    assert!(!log.should_log(b, t0 + Duration::from_secs(1)));
}
