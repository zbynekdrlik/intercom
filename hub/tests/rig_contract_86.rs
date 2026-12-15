//! The rig-service contract v2 on the hub (intercom#86): `contract`, `machine`, `state`,
//! `switchable` in `/api/status`, the off hub's status, and `PUT /api/state` (who may call it, the
//! body, 409 while a change applies, the state file written, the restart asked, the caller logged).

use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use intercom_hub::config_api::Controllers;
use intercom_hub::dante_guard::DanteGuard;
use intercom_hub::matrix::{Matrix, DEFAULT_STATE_FILE};
use intercom_hub::rig_api::{state_router, StateApi, StatusFn};
use intercom_hub::state::HubState;
use intercom_hub::status::{off_status, ContractConfig, StatusBoard};
use intercom_rig::{ServiceState, StateFile};
use serde_json::{json, Value};

const SNV: &str = include_str!("../../intercom.strih-snv.toml");
const PP: &str = include_str!("../../intercom.strih-pp.toml");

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

/// A contract with no mediabox file, so the name comes from the config.
fn contract(name: Option<&str>, state: ServiceState) -> ContractConfig {
    let mut c = ContractConfig::new(name.map(str::to_string), state);
    c.mediabox_file = "/nonexistent/mediabox/machine.json".into();
    c
}

#[test]
fn the_hub_toml_takes_a_machine_name_and_a_state_file() {
    // Both deployed hubs name their machine (the converter emits strih-snv's).
    let m = Matrix::from_toml(SNV).unwrap();
    assert_eq!(m.hub.machine.as_deref(), Some("strih-snv"));
    assert_eq!(m.hub.state_file, DEFAULT_STATE_FILE);
    assert_eq!(
        Matrix::from_toml(PP).unwrap().hub.machine.as_deref(),
        Some("strih-pp")
    );
    assert_eq!(
        DEFAULT_STATE_FILE,
        "/var/lib/intercom-hub/service-state.json"
    );
    let with = SNV.replacen(
        "machine = \"strih-snv\"\n",
        "state_file = \"/srv/intercom/x.json\"\n",
        1,
    );
    let m = Matrix::from_toml(&with).unwrap();
    assert_eq!(m.hub.machine, None);
    assert_eq!(m.hub.state_file, "/srv/intercom/x.json");
    // The cambox's rule (review round 4): never a temporary place, relative or with `..`.
    for bad in [
        "/tmp/x.json",
        "/run/x.json",
        "/var/lock/x.json",
        "x.json",
        "/var/../tmp/x.json",
    ] {
        let refused = SNV.replacen(
            "machine = \"strih-snv\"\n",
            &format!("state_file = \"{bad}\"\n"),
            1,
        );
        let e = Matrix::from_toml(&refused).unwrap_err().to_string();
        assert!(e.contains("hub.state_file"), "{bad}: {e}");
    }
}

#[test]
fn the_on_status_carries_the_contract_fields() {
    let m = Matrix::from_toml(SNV).unwrap();
    let stats = vec![Default::default(); m.participants.len()];
    let snap = HubState::snapshot(&m, "1.9.59", &stats);
    let board = StatusBoard::new().with_contract(contract(Some("strih-snv"), ServiceState::On));
    let v = serde_json::to_value(board.status(&snap, Instant::now())).unwrap();
    assert_eq!(v["app"], "intercom-hub");
    assert_eq!(v["contract"], 2);
    assert_eq!(v["state"], "on");
    assert_eq!(v["switchable"], true);
    assert_eq!(v["machine"]["name"], "strih-snv");
    let addrs = v["machine"]["addresses"].as_array().unwrap();
    assert!(addrs.iter().all(|a| a != "127.0.0.1"), "{addrs:?}");
    // v1 is unchanged around it.
    for k in ["version", "run_id", "health", "problems", "links"] {
        assert!(v.get(k).is_some(), "{k} missing");
    }
}

#[test]
fn a_board_without_a_contract_or_a_name_reports_on_and_no_machine() {
    let m = Matrix::from_toml(SNV).unwrap();
    let stats = vec![Default::default(); m.participants.len()];
    let snap = HubState::snapshot(&m, "1.9.59", &stats);
    let v = serde_json::to_value(StatusBoard::new().status(&snap, Instant::now())).unwrap();
    assert_eq!(v["contract"], 2);
    assert_eq!(v["state"], "on");
    assert!(v.get("machine").is_none());
    let board = StatusBoard::new().with_contract(contract(None, ServiceState::On));
    let v = serde_json::to_value(board.status(&snap, Instant::now())).unwrap();
    assert!(v.get("machine").is_none());
}

#[test]
fn the_off_status_is_ok_with_no_links() {
    let s = off_status(
        "1.9.59",
        "abc",
        &contract(Some("strih-pp"), ServiceState::Off),
    );
    let v = serde_json::to_value(&s).unwrap();
    assert_eq!(v["app"], "intercom-hub");
    assert_eq!(v["version"], "1.9.59");
    assert_eq!(v["run_id"], "abc");
    assert_eq!(v["health"], "ok");
    assert_eq!(v["problems"], json!([]));
    assert_eq!(v["links"], json!([]));
    assert_eq!(v["state"], "off");
    assert_eq!(v["switchable"], true);
    assert_eq!(v["contract"], 2);
    assert_eq!(v["machine"]["name"], "strih-pp");
}

#[test]
fn a_mediabox_file_names_the_machine() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("machine.json");
    std::fs::write(
        &f,
        r#"{"name":"mediabox-besiedka-snv","venue":"snv","addresses":["10.77.8.118"]}"#,
    )
    .unwrap();
    let mut c = ContractConfig::new(Some("strih-snv".into()), ServiceState::On);
    c.mediabox_file = f;
    let f = c.fields();
    let m = f.machine.unwrap();
    assert_eq!(m.name, "mediabox-besiedka-snv");
    assert_eq!(m.addresses, vec!["10.77.8.118"]);
}

struct Api {
    base: String,
    file: std::path::PathBuf,
    restarts: Arc<AtomicUsize>,
    _dir: tempfile::TempDir,
}

async fn api(current: ServiceState, controllers: Controllers) -> Api {
    hub_log();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("service-state.json");
    let c = contract(Some("strih-snv"), current);
    let status: StatusFn = Arc::new(move || off_status("1.9.59", "run", &c));
    let restarts = Arc::new(AtomicUsize::new(0));
    let counter = restarts.clone();
    let app = state_router(StateApi::new(
        current,
        StateFile::new(&file),
        true,
        controllers,
        status,
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }),
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(intercom_hub::http_serve::serve(
        listener,
        app,
        DanteGuard::new(None, Vec::new()),
        std::future::pending(),
    ));
    Api {
        base,
        file,
        restarts,
        _dir: dir,
    }
}

fn loopback() -> Controllers {
    Controllers::from_ips([IpAddr::V4(Ipv4Addr::LOCALHOST)])
}

async fn put(base: &str, body: &str, headers: &[(&str, &str)]) -> (u16, Value) {
    let mut req = reqwest::Client::new()
        .put(format!("{base}/api/state"))
        .header("content-type", "application/json")
        .body(body.to_string());
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let r = req.send().await.unwrap();
    let code = r.status().as_u16();
    (code, r.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn off_is_written_answered_202_and_the_restart_asked_once() {
    let a = api(ServiceState::On, loopback()).await;
    let (code, v) = put(
        &a.base,
        r#"{"state":"off"}"#,
        &[
            ("x-dcontroller-user", "zbynek"),
            ("user-agent", "dcontroller/0.1"),
        ],
    )
    .await;
    assert_eq!(code, 202, "{v}");
    assert_eq!(v["state"], "off");
    assert_eq!(v["contract"], 2);
    assert_eq!(StateFile::new(&a.file).load(), Ok(ServiceState::Off));
    // The restart comes after the answer left.
    assert_eq!(a.restarts.load(Ordering::SeqCst), 0);
    tokio::time::sleep(intercom_hub::rig_api::RESTART_DELAY + Duration::from_millis(200)).await;
    assert_eq!(a.restarts.load(Ordering::SeqCst), 1);
    let log = log_text();
    let line = log
        .lines()
        .find(|l| l.contains("state: change applied") && l.contains("dcontroller_user=zbynek"))
        .unwrap_or_else(|| panic!("no change line in:\n{log}"));
    assert!(
        line.contains("from=\"on\"") || line.contains("from=on"),
        "{line}"
    );
    assert!(
        line.contains("to=\"off\"") || line.contains("to=off"),
        "{line}"
    );
    assert!(line.contains("dcontroller/0.1"), "{line}");
    // A second change while the first applies: 409, nothing queues.
    let (code, v) = put(&a.base, r#"{"state":"on"}"#, &[]).await;
    assert_eq!(code, 409, "{v}");
    assert!(v["error"]
        .as_str()
        .unwrap()
        .contains("another state change"));
    assert_eq!(StateFile::new(&a.file).load(), Ok(ServiceState::Off));
}

#[tokio::test]
async fn on_from_an_off_hub_is_applied() {
    let a = api(ServiceState::Off, loopback()).await;
    let (code, v) = put(&a.base, r#"{"state":"on"}"#, &[]).await;
    assert_eq!(code, 202, "{v}");
    assert_eq!(v["state"], "on");
    assert_eq!(StateFile::new(&a.file).load(), Ok(ServiceState::On));
    tokio::time::sleep(intercom_hub::rig_api::RESTART_DELAY + Duration::from_millis(200)).await;
    assert_eq!(a.restarts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_same_state_answers_202_and_changes_nothing() {
    let a = api(ServiceState::On, loopback()).await;
    for _ in 0..2 {
        let (code, v) = put(&a.base, r#"{"state":"on"}"#, &[]).await;
        assert_eq!(code, 202, "{v}");
        assert_eq!(v["state"], "on");
    }
    assert!(!a.file.exists());
    tokio::time::sleep(intercom_hub::rig_api::RESTART_DELAY + Duration::from_millis(200)).await;
    assert_eq!(a.restarts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_bad_body_is_400_and_changes_nothing() {
    let a = api(ServiceState::On, loopback()).await;
    for body in [
        r#"{"state":"OFF"}"#,
        r#"{}"#,
        "off",
        r#"{"state":"off","why":1}"#,
    ] {
        let (code, v) = put(&a.base, body, &[]).await;
        assert_eq!(code, 400, "{body}: {v}");
        assert!(v["error"].is_string(), "{body}: {v}");
    }
    assert!(!a.file.exists());
    // The gate was not taken by a refused body.
    let (code, _) = put(&a.base, r#"{"state":"off"}"#, &[]).await;
    assert_eq!(code, 202);
}

#[tokio::test]
async fn only_a_direct_controller_may_switch() {
    let a = api(ServiceState::On, Controllers::none()).await;
    let (code, v) = put(&a.base, r#"{"state":"off"}"#, &[]).await;
    assert_eq!(code, 403, "{v}");
    assert!(v["error"].as_str().unwrap().contains("controllers"));
    let b = api(ServiceState::On, loopback()).await;
    let (code, v) = put(
        &b.base,
        r#"{"state":"off"}"#,
        &[("x-forwarded-for", "10.0.0.1")],
    )
    .await;
    assert_eq!(code, 403, "{v}");
    assert!(v["error"].as_str().unwrap().contains("proxy"));
    assert!(!a.file.exists() && !b.file.exists());
}

#[tokio::test]
async fn an_unwritable_state_file_is_500_and_the_hub_keeps_running() {
    hub_log();
    let c = contract(None, ServiceState::On);
    let status: StatusFn = Arc::new(move || off_status("1.9.59", "run", &c));
    let restarts = Arc::new(AtomicUsize::new(0));
    let counter = restarts.clone();
    let app = state_router(StateApi::new(
        ServiceState::On,
        StateFile::new("/nonexistent/dir/service-state.json"),
        true,
        loopback(),
        status,
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }),
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(intercom_hub::http_serve::serve(
        listener,
        app,
        DanteGuard::new(None, Vec::new()),
        std::future::pending(),
    ));
    let (code, v) = put(&base, r#"{"state":"off"}"#, &[]).await;
    assert_eq!(code, 500, "{v}");
    assert!(v["error"].as_str().unwrap().contains("not written"));
    tokio::time::sleep(intercom_hub::rig_api::RESTART_DELAY + Duration::from_millis(200)).await;
    assert_eq!(restarts.load(Ordering::SeqCst), 0);
    // The gate came back: the next try is answered, not 409.
    let (code, _) = put(&base, r#"{"state":"off"}"#, &[]).await;
    assert_eq!(code, 500);
}

/// `main.rs` wires the state route into the ON listener, starts the OFF hub's API only, and exits
/// with the restart code after a change.
#[test]
fn main_wires_the_contract_86() {
    let main = include_str!("../src/main.rs");
    let off = main
        .find("return run_off(&matrix, http_addr, state_file, contract)")
        .unwrap();
    let dlink = main
        .find("let dante_guard = DanteGuard::from_env(matrix.dlink")
        .unwrap();
    assert!(
        off < dlink,
        "the off hub must return before anything starts"
    );
    assert!(main.contains(".merge(state_router(state_api))"));
    assert!(main.contains("std::process::exit(intercom_rig::RESTART_EXIT_CODE)"));
    assert!(main.contains("board.with_contract(contract)"));
    // One switchable value, read once at start, feeds both the status and the PUT (review 5).
    assert!(
        main.contains("contract.switchable = intercom_rig::state_dir_writable(state_file.path());")
    );
    assert_eq!(intercom_rig::RESTART_EXIT_CODE, 75);
    // The drain is cut first, then the Dante device gets its whole goodbye wait (review round 2).
    assert!(main.contains("drain_bounded(intercom_hub::http_serve::serve("));
    let drain = main.find("let served = drain_bounded(").unwrap();
    let goodbye = main.find("leg.stop()").unwrap();
    assert!(drain < goodbye);
    assert!(
        intercom_hub::rig_api::RESTART_BACKSTOP
            >= intercom_hub::rig_api::RESTART_DEADLINE + dlink::STOP_WAIT
    );
    let unit = include_str!("../../systemd/intercom-hub.service");
    assert!(
        unit.contains("Restart=on-failure"),
        "exit 75 must restart the hub"
    );
    assert!(unit.contains("StateDirectory=intercom-hub"));
    assert!(unit.contains("RestartForceExitStatus=75"));
}

/// A hub that cannot write its state file's directory reads `switchable: false` and refuses every
/// PUT with 400, like a cambox without a writable `state_file` (review round 4).
#[tokio::test]
async fn a_hub_that_cannot_write_its_state_is_not_switchable() {
    hub_log();
    let mut c = contract(None, ServiceState::On);
    c.switchable = intercom_rig::state_dir_writable(std::path::Path::new(
        "/nonexistent/dir/service-state.json",
    ));
    assert!(!c.switchable);
    assert!(!c.fields().switchable);
    let status: StatusFn = Arc::new(move || off_status("1.9.59", "run", &c));
    let restarts = Arc::new(AtomicUsize::new(0));
    let counter = restarts.clone();
    let app = state_router(StateApi::new(
        ServiceState::On,
        StateFile::new("/nonexistent/dir/service-state.json"),
        false,
        loopback(),
        status,
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }),
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(intercom_hub::http_serve::serve(
        listener,
        app,
        DanteGuard::new(None, Vec::new()),
        std::future::pending(),
    ));
    let (code, v) = put(&base, r#"{"state":"off"}"#, &[]).await;
    assert_eq!(code, 400);
    assert!(v.to_string().contains("not switchable"), "{v}");
    assert_eq!(restarts.load(Ordering::SeqCst), 0);
}
