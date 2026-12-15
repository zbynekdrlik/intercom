//! The rig-service contract v2 on the cambox (intercom#86): the config keys, the contract fields
//! and `PUT /api/state` (who may call it, the body, no state file, 409, the file written, the
//! restart asked). The off service as a real process is in `lifecycle.rs`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use intercom_cambox::config::Config;
use intercom_cambox::state_api::{state_router, StateApi, StatusJson, RESTART_DELAY};
use intercom_cambox::status::{health_of, Contract, OffStatus};
use intercom_rig::{ServiceState, StateFile};
use serde_json::{json, Value};
use tokio::sync::Notify;
use tower::ServiceExt;

const BASE: &str =
    "stream_name = \"cam7\"\nhub = \"10.77.9.202\"\nstatus_bind = \"127.0.0.1:8793\"\n";

#[test]
fn the_config_takes_a_machine_name_a_state_file_and_controllers() {
    let c = Config::parse(BASE).unwrap();
    assert_eq!(c.machine_name, None);
    assert_eq!(c.state_file, None);
    assert!(c.controllers.is_empty());
    assert!(!Contract::from_config(&c).switchable);
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let file = dir.path().join("cambox-state.json");
    let c = Config::parse(&format!(
        "{BASE}machine_name = \"linux-cam7\"\nstate_file = \"{}\"\ncontrollers = [\"10.77.8.10\"]\n",
        file.display()
    ))
    .unwrap();
    assert_eq!(c.machine_name.as_deref(), Some("linux-cam7"));
    assert!(Contract::from_config(&c).switchable);
    assert_eq!(c.writable_state_file(), Some(file.as_path()));
    // A state file the service cannot write (the camera's read-only root): not switchable.
    let ro = Config::parse(&format!(
        "{BASE}state_file = \"/sys/intercom-cambox-state.json\"\n"
    ))
    .unwrap();
    assert!(!Contract::from_config(&ro).switchable);
    assert_eq!(ro.writable_state_file(), None);
    assert_eq!(
        c.controllers,
        vec![IpAddr::V4(Ipv4Addr::new(10, 77, 8, 10))]
    );
    for bad in [
        "machine_name = \"\"",
        "machine_name = \" cam7\"",
        "state_file = \"relative.json\"",
        "controllers = [\"0.0.0.0\"]",
        "controllers = [\"cam7.lan\"]",
        "state_file = \"/tmp/cambox-state.json\"",
        "state_file = \"/var/tmp/s.json\"",
        "state_file = \"/dev/shm/s.json\"",
        "state_file = \"/run/user/0/s.json\"",
        "state_file = \"/run/intercom/s.json\"",
        "state_file = \"/var/run/s.json\"",
        "state_file = \"/var/../tmp/s.json\"",
    ] {
        assert!(Config::parse(&format!("{BASE}{bad}\n")).is_err(), "{bad}");
    }
    // Whole components only: a name that merely starts like a temporary place is fine.
    assert!(Config::parse(&format!("{BASE}state_file = \"/tmpfoo/s.json\"\n")).is_ok());
    assert!(Config::parse(&format!("{BASE}state_file = \"/runner/s.json\"\n")).is_ok());
}

#[test]
fn health_follows_the_reasons() {
    assert_eq!(health_of(&[]), "ok");
    assert_eq!(health_of(&["hub:unresolved -- x".into()]), "warn");
    assert_eq!(health_of(&["card -- not held".into()]), "bad");
    assert_eq!(health_of(&["mute_fault:3".into()]), "bad");
    assert_eq!(health_of(&["stale_status -- old".into()]), "bad");
}

#[test]
fn the_off_status_is_ok_and_off() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let file = dir.path().join("machine.json");
    std::fs::write(
        &file,
        r#"{"name":"mediabox-besiedka-snv","addresses":["10.77.8.118"]}"#,
    )
    .unwrap();
    let config = Config::parse(&format!(
        "{BASE}state_file = \"{}\"\n",
        dir.path().join("state.json").display()
    ))
    .unwrap();
    let mut contract = Contract::from_config(&config);
    contract.mediabox_file = file;
    let v = serde_json::to_value(OffStatus::new(&config, &contract)).unwrap();
    assert_eq!(v["app"], "intercom-cambox");
    assert_eq!(v["service"], "intercom-cambox");
    assert_eq!(v["health"], "ok");
    assert_eq!(v["problems"], json!([]));
    assert_eq!(v["state"], "off");
    assert_eq!(v["switchable"], true);
    assert_eq!(v["contract"], 2);
    assert_eq!(v["stream_name"], "cam7");
    assert_eq!(v["machine"]["name"], "mediabox-besiedka-snv");
}

struct Api {
    api: StateApi,
    file: std::path::PathBuf,
    restart: Arc<Notify>,
    _dir: tempfile::TempDir,
}

fn api(current: ServiceState, with_file: bool, controllers: Vec<IpAddr>) -> Api {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let file = dir.path().join("state.json");
    let status: StatusJson =
        Arc::new(move || json!({"app": "intercom-cambox", "state": current.as_str()}));
    let restart = Arc::new(Notify::new());
    let api = StateApi::with(
        current,
        with_file.then(|| file.clone()),
        controllers,
        status,
        restart.clone(),
    );
    Api {
        api,
        file,
        restart,
        _dir: dir,
    }
}

async fn put(a: &Api, from: IpAddr, body: &str, headers: &[(&str, &str)]) -> (StatusCode, Value) {
    let mut req = Request::put("/api/state").header("content-type", "application/json");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut req = req.body(Body::from(body.to_string())).unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(from, 40000)));
    let r = state_router(a.api.clone()).oneshot(req).await.unwrap();
    let code = r.status();
    let bytes = axum::body::to_bytes(r.into_body(), 1 << 16).await.unwrap();
    (code, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

async fn restarted(a: &Api) -> bool {
    tokio::time::timeout(
        RESTART_DELAY + Duration::from_millis(500),
        a.restart.notified(),
    )
    .await
    .is_ok()
}

#[tokio::test]
async fn off_is_written_answered_202_and_the_restart_asked() {
    let a = api(ServiceState::On, true, vec![]);
    let (code, v) = put(
        &a,
        LOOPBACK,
        r#"{"state":"off"}"#,
        &[("x-dcontroller-user", "z")],
    )
    .await;
    assert_eq!(code, StatusCode::ACCEPTED, "{v}");
    assert_eq!(v["state"], "off");
    assert_eq!(StateFile::new(&a.file).load(), Ok(ServiceState::Off));
    // A second change while the first applies.
    let (code, v) = put(&a, LOOPBACK, r#"{"state":"on"}"#, &[]).await;
    assert_eq!(code, StatusCode::CONFLICT, "{v}");
    assert!(restarted(&a).await);
}

#[tokio::test]
async fn the_same_state_changes_nothing() {
    let a = api(ServiceState::Off, true, vec![]);
    let (code, v) = put(&a, LOOPBACK, r#"{"state":"off"}"#, &[]).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{v}");
    assert_eq!(v["state"], "off");
    assert!(!a.file.exists());
    assert!(!restarted(&a).await);
}

#[tokio::test]
async fn without_a_state_file_nothing_is_switchable() {
    let a = api(ServiceState::On, false, vec![]);
    let (code, v) = put(&a, LOOPBACK, r#"{"state":"off"}"#, &[]).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"].as_str().unwrap().contains("not switchable"));
    assert!(!restarted(&a).await);
}

#[tokio::test]
async fn a_bad_body_is_400() {
    let a = api(ServiceState::On, true, vec![]);
    for body in [r#"{"state":"OFF"}"#, "{}", r#"{"state":"off","x":1}"#] {
        let (code, v) = put(&a, LOOPBACK, body, &[]).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{body}: {v}");
    }
    assert!(!a.file.exists());
}

#[tokio::test]
async fn only_the_box_and_its_controllers_may_switch() {
    let ctl = IpAddr::V4(Ipv4Addr::new(10, 77, 8, 10));
    let a = api(ServiceState::On, true, vec![ctl]);
    let other = IpAddr::V4(Ipv4Addr::new(10, 77, 8, 11));
    let (code, v) = put(&a, other, r#"{"state":"off"}"#, &[]).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{v}");
    let (code, v) = put(
        &a,
        LOOPBACK,
        r#"{"state":"off"}"#,
        &[("x-forwarded-for", "1.2.3.4")],
    )
    .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{v}");
    assert!(!a.file.exists());
    // An IPv4-mapped controller counts as itself.
    let mapped: IpAddr = "::ffff:10.77.8.10".parse().unwrap();
    let (code, v) = put(&a, mapped, r#"{"state":"off"}"#, &[]).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{v}");
}

#[tokio::test]
async fn an_unwritable_file_is_500_and_frees_the_gate() {
    let status: StatusJson = Arc::new(|| json!({}));
    let restart = Arc::new(Notify::new());
    let api = StateApi::with(
        ServiceState::On,
        Some("/nonexistent/dir/state.json".into()),
        vec![],
        status,
        restart.clone(),
    );
    let a = Api {
        api,
        file: "/nonexistent/dir/state.json".into(),
        restart,
        _dir: tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap(),
    };
    for _ in 0..2 {
        let (code, v) = put(&a, LOOPBACK, r#"{"state":"off"}"#, &[]).await;
        assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
    }
    assert!(!restarted(&a).await);
}

/// Built from the config: a relay on the box reaching the status listener's own address may
/// switch, a state file the service cannot write makes every PUT a 400.
#[tokio::test]
async fn from_the_config_the_own_address_may_switch_and_a_read_only_file_refuses() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let file = dir.path().join("s.json");
    let own = "10.77.9.67";
    let text = format!(
        "stream_name = \"cam7\"\nhub = \"10.77.9.202\"\nstatus_bind = \"{own}:8793\"\nstate_file = \"{}\"\n",
        file.display()
    );
    let config = Config::parse(&text).unwrap();
    let status: StatusJson = Arc::new(|| json!({}));
    let restart = Arc::new(Notify::new());
    let a = Api {
        api: StateApi::new(&config, ServiceState::On, status.clone(), restart.clone()),
        file: file.clone(),
        restart,
        _dir: dir,
    };
    let stranger = IpAddr::V4(Ipv4Addr::new(10, 77, 9, 68));
    assert_eq!(
        put(&a, stranger, r#"{"state":"off"}"#, &[]).await.0,
        StatusCode::FORBIDDEN
    );
    let (code, v) = put(&a, own.parse().unwrap(), r#"{"state":"off"}"#, &[]).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{v}");
    assert_eq!(StateFile::new(&a.file).load(), Ok(ServiceState::Off));

    let ro = Config::parse(
        "stream_name = \"cam7\"\nhub = \"10.77.9.202\"\nstatus_bind = \"127.0.0.1:8793\"\nstate_file = \"/sys/x.json\"\n",
    )
    .unwrap();
    let b = Api {
        api: StateApi::new(&ro, ServiceState::On, status, Arc::new(Notify::new())),
        file: "/sys/x.json".into(),
        restart: Arc::new(Notify::new()),
        _dir: tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap(),
    };
    let (code, v) = put(&b, LOOPBACK, r#"{"state":"off"}"#, &[]).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"].as_str().unwrap().contains("writable"), "{v}");
}

#[test]
fn the_unit_restarts_on_75_86() {
    let unit = include_str!("../../systemd/intercom-cambox.service");
    assert!(unit.contains("Restart=on-failure"));
    assert!(unit.contains("RestartForceExitStatus=75"));
    assert!(!unit.contains("RestartPreventExitStatus=75"));
    assert_eq!(intercom_rig::RESTART_EXIT_CODE, 75);
}
