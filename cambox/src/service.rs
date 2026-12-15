//! The whole service: its threads, its status page and its end. `main.rs` runs it with the real
//! card and button, the lifecycle tests with fake ones in a real child process.
//!
//! | Thread | What it does |
//! |---|---|
//! | `intercom-cambox` (main) | signals and the status page |
//! | `audio` | opens both PCMs, binds UDP 6980, sends the mic |
//! | `vban-rx` | receives return packets, one thread per audio run |
//! | `dns` | looks the hub up, when it is a name |
//! | `button` | reads the power button (not with `button = false`) |
//! | `monitor` | the status snapshot, its log lines, the headset report to the hub, the stuck-button watch |
//! | `log` | writes the log |
//!
//! Every thread lives as long as the process, except `vban-rx`. A panic in any of them, or an
//! unexpected end, ends the process ([`EXIT_FAULT`]), and systemd starts it again, muted.

use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use tokio::signal::unix::{signal, SignalKind};

use crate::audio_loop::{self, Ports, Shared};
use crate::button_reader::{self, ButtonShared, ButtonSource};
use crate::card::Card;
use crate::config::{Config, HubTarget};
use crate::hub::HubLink;
use crate::receive_watch::{ReceiveEvent, ReceiveWatch};
use crate::report::ReportSender;
use crate::resolver::{self, Lookup};
use crate::sender::lock;
use crate::state_api::{state_router, StateApi, StatusJson};
use crate::status::{Board, Contract, OffStatus, Status, StatusBuilder, SNAPSHOT_EVERY};
use intercom_rig::{ServiceState, StateFile, RESTART_EXIT_CODE};

/// A config error at the start. The unit lists it in `RestartPreventExitStatus`.
pub const EXIT_CONFIG: i32 = 78;
/// A panic, or a thread that ended. systemd starts the service again.
pub const EXIT_FAULT: i32 = 70;

/// How long a stop waits for the audio thread (a normal stop takes one block). One stuck in the
/// card never answers, so it is left to the process exit, which closes the card and the port too.
const STOP_WAIT: Duration = Duration::from_millis(300);

/// How long a status address that cannot be bound waits for its next try.
const STATUS_RETRY: Duration = Duration::from_secs(10);

/// Snapshots per status line in the log.
const LOG_EVERY: u32 = 10;

/// End the process now. Nothing waits: the kernel closes the card and the sockets.
fn exit_now(code: i32) -> ! {
    // SAFETY: _exit only ends the process.
    unsafe { libc::_exit(code) }
}

/// From now on a panic in any thread ends the whole process.
fn end_on_panic() {
    std::panic::set_hook(Box::new(|info| {
        // A blocked stderr must not keep the process alive: SIGALRM then ends it.
        // SAFETY: alarm only arms a timer.
        unsafe { libc::alarm(1) };
        eprintln!("intercom-cambox: {info}");
        exit_now(EXIT_FAULT);
    }));
}

/// Start a thread that must live as long as the service.
fn spawn(
    name: &str,
    shared: &Arc<Shared>,
    body: impl FnOnce() + Send + 'static,
) -> Result<(), String> {
    let (thread, shared) = (name.to_string(), Arc::clone(shared));
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            body();
            if !shared.stopping() {
                panic!("the thread {thread} ended");
            }
        })
        .map(|_| ())
        .map_err(|e| format!("cannot start the thread {name}: {e}"))
}

/// Run until SIGTERM or SIGINT. Returns the exit code.
pub fn run<C: Card>(
    config: &Config,
    ports: Ports,
    card: C,
    button: impl ButtonSource,
    lookup: &Lookup,
) -> i32 {
    end_on_panic();
    let target = match config.hub_target() {
        Ok(target) => target,
        Err(e) => {
            tracing::error!("config: {e:#}");
            return EXIT_CONFIG;
        }
    };
    // The rig-service contract v2 (intercom#86): a service switched off starts only its API.
    let state = load_state(config);
    let contract = Contract::from_config(config);
    log_machine(&contract);
    if state == ServiceState::Off {
        return run_off(config, contract);
    }
    let hub = HubLink::new(&config.stream_name, &config.hub, &target);
    let shared = Arc::new(Shared::new(hub));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let result = runtime.map_err(|e| e.to_string()).and_then(|runtime| {
        runtime.block_on(async {
            // The signals come first: a stop during the start is a clean one too.
            let mut term = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
            let mut int = signal(SignalKind::interrupt()).map_err(|e| e.to_string())?;
            let board = Board::default();
            let stopped = start_threads(
                config, &target, ports, card, button, lookup, &shared, &board,
            )?;
            let restart = Arc::new(tokio::sync::Notify::new());
            let status: StatusJson = {
                let (board, contract) = (board.clone(), contract.clone());
                Arc::new(move || {
                    board
                        .read(Instant::now())
                        .and_then(|s| serde_json::to_value(s).ok())
                        // No snapshot yet (the first second): the contract fields alone.
                        .unwrap_or_else(|| {
                            serde_json::to_value(contract.fields(ServiceState::On))
                                .unwrap_or_default()
                        })
                })
            };
            let api = StateApi::new(config, ServiceState::On, status, restart.clone());
            let router = Router::new()
                .route("/api/status", get(get_status))
                .with_state(board)
                .merge(state_router(api));
            let restarted = tokio::select! {
                _ = term.recv() => false,
                _ = int.recv() => false,
                () = serve_status(config.status_bind, router) => false,
                () = restart.notified() => true,
            };
            Ok::<_, String>((stopped, restarted))
        })
    });
    match result {
        Ok((stopped, restarted)) => {
            let code = if restarted { RESTART_EXIT_CODE } else { 0 };
            shared.stop.store(true, Ordering::SeqCst);
            if stopped.recv_timeout(STOP_WAIT).is_err() {
                // It is stuck in the card: only the exit can close it.
                exit_now(code);
            }
            tracing::info!("stopped: the card and UDP {} are free", ports.listen);
            if restarted {
                tracing::info!(
                    "state: exiting with {code} so systemd starts the service in its new state"
                );
            }
            code
        }
        Err(error) => {
            tracing::error!("cannot start: {error}");
            exit_now(EXIT_FAULT)
        }
    }
}

/// Start every thread. The receiver gets a message once the audio thread holds nothing any more.
#[allow(clippy::too_many_arguments)] // one call; a struct would only repeat the names
fn start_threads<C: Card>(
    config: &Config,
    target: &HubTarget,
    ports: Ports,
    card: C,
    source: impl ButtonSource,
    lookup: &Lookup,
    shared: &Arc<Shared>,
    board: &Board,
) -> Result<mpsc::Receiver<()>, String> {
    if let HubTarget::Name(name) = target {
        let (s, name, lookup) = (Arc::clone(shared), name.clone(), Arc::clone(lookup));
        spawn("dns", shared, move || {
            resolver::run(&s.hub, &name, &lookup, resolver::LOOKUP_EVERY, &s.stop);
        })?;
    }
    let button = Arc::new(ButtonShared::new(config.button));
    if config.button {
        let (s, b) = (Arc::clone(shared), Arc::clone(&button));
        spawn("button", shared, move || {
            button_reader::run(&source, &s.mute, &b, &s.stop);
        })?;
    }
    let (s, board, builder) = (
        Arc::clone(shared),
        board.clone(),
        StatusBuilder::new(config),
    );
    let hub_port = ports.hub_port;
    spawn("monitor", shared, move || {
        monitor(&s, &button, builder, &board, ReportSender::new(hub_port))
    })?;

    let (sender, stopped) = mpsc::channel();
    let (s, config) = (Arc::clone(shared), config.clone());
    spawn("audio", shared, move || {
        audio_loop::run(&s, &config, ports, &card);
        // A closed channel means the service is ending already.
        let _ = sender.send(());
    })?;
    Ok(stopped)
}

fn monitor(
    shared: &Shared,
    button: &ButtonShared,
    mut builder: StatusBuilder,
    board: &Board,
    mut reports: ReportSender,
) {
    let mut watch = ReceiveWatch::default();
    let mut count = 0;
    while !shared.stopping() {
        button_reader::mute_if_stuck(&shared.mute, button);
        let now = Instant::now();
        let status = builder.build(shared, button, now);
        // The headset report to the hub (intercom#53), once a second, muted or not; no lock held.
        if let Some((to, report)) = builder.report() {
            if let Some(event) = reports.send(to, builder.stream_name(), &report) {
                if event.is_warning() {
                    tracing::warn!("{}", event.line());
                } else {
                    tracing::info!("{}", event.line());
                }
            }
        }
        for line in builder.take_log() {
            if line.warn {
                tracing::warn!("{}", line.text);
            } else {
                tracing::info!("{}", line.text);
            }
        }
        if count % LOG_EVERY == 0 {
            log_status(&status);
            let received = lock(&shared.hub).received_total();
            match watch.observe_total(received) {
                Some(ReceiveEvent::Stopped) => {
                    tracing::warn!("return packets stopped: none from the hub in {LOG_EVERY} s")
                }
                Some(ReceiveEvent::Returned) => tracing::info!("return packets are back"),
                None => {}
            }
        }
        count += 1;
        board.publish(status, now);
        std::thread::sleep(SNAPSHOT_EVERY);
    }
}

fn log_status(status: &Status) {
    let h = &status.hub;
    tracing::info!(
        "status: card {}, muted {}, underruns {}, overruns {}, re-opens {}, refused {}, level {:?} dBFS; hub {} {} rx {} audio {} zeros {} errors {}",
        status.card.state,
        status.mute.muted,
        status.card.playback_underruns,
        status.card.capture_overruns,
        status.card.playback_reopens,
        status.card.playback_reopens_refused,
        status.card.output_level_dbfs.value,
        h.hub,
        h.mic_tx,
        h.rx_packets,
        h.audio_packets_sent,
        h.zero_packets_sent,
        h.send_errors
    );
}

/// The stored on/off. A service without a state file is always on; an unreadable file runs on
/// with an error line.
fn load_state(config: &Config) -> ServiceState {
    let Some(path) = &config.state_file else {
        tracing::info!("state: no state_file, the service is not switchable and runs on");
        return ServiceState::On;
    };
    let file = StateFile::new(path);
    match file.load() {
        Ok(state) => {
            tracing::info!("state: {} from {}", state.as_str(), file.path().display());
            state
        }
        Err(e) => {
            tracing::error!("state: the state file is unreadable, the service runs on: {e}");
            ServiceState::On
        }
    }
}

/// The machine identity once at start (the status reads it again every second).
fn log_machine(contract: &Contract) {
    let id = intercom_rig::machine_identity(
        &contract.mediabox_file,
        contract.machine_name.as_deref(),
        intercom_rig::live_ipv4,
    );
    if let Some(e) = &id.mediabox_error {
        tracing::warn!("state: the mediabox machine file is unusable: {e}");
    }
    match &id.machine {
        Some(m) => tracing::info!(
            "state: machine {} {:?} (from {:?})",
            m.name,
            m.addresses,
            id.source
        ),
        None => tracing::warn!(
            "state: no machine name (no mediabox file, no machine_name): the status carries no machine"
        ),
    }
}

/// A switched-off service (intercom#86 §3): only the status page and `PUT /api/state`. No card,
/// no UDP 6980, no button, no thread besides the runtime.
fn run_off(config: &Config, contract: Contract) -> i32 {
    let mut off = OffStatus::new(config, &contract);
    // Off, and the state file can no longer be written (another dynamic uid, a changed mount):
    // nothing can switch it on except removing the file by hand. Say so loudly and on the Map.
    if config.writable_state_file().is_none() {
        let file = config
            .state_file
            .as_deref()
            .map_or_else(|| "the state file".to_string(), |f| f.display().to_string());
        tracing::error!(
            "state: the service is OFF and cannot write {file}: nothing can switch it on; make it writable or remove it"
        );
        off.health = "warn";
        off.problems
            .push(format!("off, and {file} is not writable: nothing can switch it on (make it writable or remove it)"));
        off.reasons = off.problems.clone();
        off.healthy = false;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let result = runtime.map_err(|e| e.to_string()).and_then(|runtime| {
        runtime.block_on(async {
            let mut term = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
            let mut int = signal(SignalKind::interrupt()).map_err(|e| e.to_string())?;
            let restart = Arc::new(tokio::sync::Notify::new());
            let status: StatusJson = {
                let contract = contract.clone();
                Arc::new(move || {
                    let mut off = off.clone();
                    off.contract = contract.fields(ServiceState::Off);
                    serde_json::to_value(off).unwrap_or_default()
                })
            };
            let api = StateApi::new(config, ServiceState::Off, status.clone(), restart.clone());
            let router = Router::new()
                .route(
                    "/api/status",
                    get(move || {
                        let status = status.clone();
                        async move { Json(status()) }
                    }),
                )
                .merge(state_router(api));
            tracing::info!(
                "intercom-cambox is OFF: no card, no UDP port, no button; only the status and PUT /api/state"
            );
            let restarted = tokio::select! {
                _ = term.recv() => false,
                _ = int.recv() => false,
                () = serve_status(config.status_bind, router) => false,
                () = restart.notified() => true,
            };
            Ok::<_, String>(restarted)
        })
    });
    match result {
        Ok(true) => {
            tracing::info!("state: exiting with {RESTART_EXIT_CODE} so systemd starts the service in its new state");
            RESTART_EXIT_CODE
        }
        Ok(false) => 0,
        Err(error) => {
            tracing::error!("cannot start: {error}");
            exit_now(EXIT_FAULT)
        }
    }
}

async fn get_status(State(board): State<Board>) -> Response {
    match board.read(Instant::now()) {
        Some(status) => Json(status).into_response(),
        None => (StatusCode::SERVICE_UNAVAILABLE, "no status yet").into_response(),
    }
}

/// Serve the status on exactly `addr`. While it cannot be bound, the audio runs on and the same
/// address is tried again.
async fn serve_status(addr: SocketAddr, router: Router) {
    let mut logged = None;
    loop {
        let error = match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => {
                tracing::info!("status: http://{addr}/api/status");
                logged = None;
                let app = router
                    .clone()
                    .into_make_service_with_connect_info::<SocketAddr>();
                match axum::serve(listener, app).await {
                    Ok(()) => "the server ended".to_string(),
                    Err(e) => e.to_string(),
                }
            }
            Err(e) => e.to_string(),
        };
        if logged.as_ref() != Some(&error) {
            tracing::error!("status: {addr}: {error}; trying again every {STATUS_RETRY:?}");
        }
        logged = Some(error);
        tokio::time::sleep(STATUS_RETRY).await;
    }
}
