//! The service's life as a real child process on a fake card (design amendment 2 K): what it holds
//! and when, and how it ends. camera-box's switch order depends on it. The times that are printed
//! are FAKE-CARD times on the machine that runs the tests; a real card's close is not in them.

use std::fs::File;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use intercom_cambox::button_reader::monotonic_us;
use intercom_cambox::service::{EXIT_CONFIG, EXIT_FAULT};
use intercom_cambox::wire::return_packet;

const DEADLINE: Duration = Duration::from_secs(15);

struct Service {
    dir: tempfile::TempDir,
    listen: SocketAddrV4,
    hub: UdpSocket,
    status: SocketAddrV4,
    child: Option<Child>,
}

/// A free UDP or TCP port on `ip`. Every test has its own addresses, so nothing else takes it.
fn free_port(ip: Ipv4Addr, udp: bool) -> u16 {
    if udp {
        UdpSocket::bind((ip, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    } else {
        TcpListener::bind((ip, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }
}

impl Service {
    /// Everything but the process. The hub is 127.61.`test`.2 and the service 127.61.`test`.1.
    fn prepare(test: u8, by_name: bool) -> Self {
        let me = Ipv4Addr::new(127, 61, test, 1);
        let hub_ip = Ipv4Addr::new(127, 61, test, 2);
        let hub = UdpSocket::bind((hub_ip, 0)).unwrap();
        hub.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let status = SocketAddrV4::new(me, free_port(me, false));
        let config = format!(
            "stream_name = \"cam7\"\nhub = \"{}\"\nstatus_bind = \"{status}\"\n",
            if by_name {
                "a-name".to_string()
            } else {
                hub_ip.to_string()
            }
        );
        std::fs::write(dir.path().join("config.toml"), config).unwrap();
        let pipe = Command::new("mkfifo")
            .arg(dir.path().join("event0"))
            .status();
        assert!(pipe.unwrap().success());
        Service {
            dir,
            listen: SocketAddrV4::new(me, free_port(me, true)),
            hub,
            status,
            child: None,
        }
    }

    fn started(test: u8) -> Self {
        let mut service = Self::prepare(test, false);
        service.start();
        service.wait_running();
        service
    }

    fn start(&mut self) {
        let child = Command::new(env!("CARGO_BIN_EXE_cambox-fake-card"))
            .arg("--dir")
            .arg(self.dir.path())
            .args(["--listen", &self.listen.to_string()])
            .args([
                "--hub-port",
                &self.hub.local_addr().unwrap().port().to_string(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        self.child = Some(child.unwrap());
    }

    fn pid(&self) -> i32 {
        self.child.as_ref().unwrap().id() as i32
    }

    fn signal(&self, signal: i32) {
        // SAFETY: the child is ours and not reaped yet, so the pid is still its own.
        assert_eq!(unsafe { libc::kill(self.pid(), signal) }, 0);
    }

    fn fault(&self, name: &str) {
        std::fs::write(self.dir.path().join(name), "").unwrap();
    }

    fn port_free(&self) -> bool {
        UdpSocket::bind(self.listen).is_ok()
    }

    fn pcm_free(&self, name: &str) -> bool {
        let Ok(file) = File::open(self.dir.path().join(format!("pcm-{name}"))) else {
            return true; // never opened
        };
        // SAFETY: the file is open; its close frees the lock again.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) == 0 }
    }

    fn holds_nothing(&self) -> bool {
        self.port_free() && self.pcm_free("capture") && self.pcm_free("playback")
    }

    fn wait_running(&self) {
        until("the service holds the port and both PCMs", || {
            !self.port_free() && !self.pcm_free("capture") && !self.pcm_free("playback")
        });
    }

    /// Wait until everything is free, then for the exit. Returns how long each took and the code
    /// (`None` = ended by a signal).
    fn wait_end(&mut self, start: Instant) -> (Duration, Duration, Option<i32>) {
        until("everything is free", || self.holds_nothing());
        let free = start.elapsed();
        let mut child = self.child.take().unwrap();
        let mut status = None;
        until("the process ends", || {
            status = child.try_wait().unwrap();
            status.is_some()
        });
        (free, start.elapsed(), status.unwrap().code())
    }

    fn status(&self) -> Option<serde_json::Value> {
        get_status(self.status)
    }

    fn press(&self) {
        let now = monotonic_us();
        let mut event = Vec::new();
        event.extend(((now / 1_000_000) as i64).to_ne_bytes());
        event.extend(((now % 1_000_000) as i64).to_ne_bytes());
        event.extend(1u16.to_ne_bytes()); // EV_KEY
        event.extend(116u16.to_ne_bytes()); // KEY_POWER
        event.extend(1i32.to_ne_bytes());
        let mut pipe = File::options()
            .write(true)
            .open(self.dir.path().join("event0"))
            .unwrap();
        pipe.write_all(&event).unwrap();
    }

    /// Press until the service has sent something to the hub (a press in the quiet time does
    /// nothing).
    fn unmute(&self) {
        std::thread::sleep(Duration::from_secs(2));
        self.press();
        let mut data = [0u8; 2048];
        self.hub
            .recv(&mut data)
            .expect("an unmuted mic sends packets");
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn get_status(addr: SocketAddrV4) -> Option<serde_json::Value> {
    let mut stream = TcpStream::connect(addr).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let request = format!("GET /api/status HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).ok()?;
    let mut text = String::new();
    stream.read_to_string(&mut text).ok()?;
    let (head, body) = text.split_once("\r\n\r\n")?;
    head.starts_with("HTTP/1.1 200").then_some(())?;
    serde_json::from_str(body).ok()
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn sigterm_frees_both_pcms_and_the_port_within_a_second_and_exits_0() {
    for (test, signal) in [(1, libc::SIGTERM), (2, libc::SIGINT)] {
        let mut service = Service::started(test);
        let start = Instant::now();
        service.signal(signal);
        let (free, exit, code) = service.wait_end(start);
        println!("FAKE CARD: signal {signal}: free after {free:?}, exit after {exit:?}");
        assert!(free < Duration::from_secs(1), "{free:?}");
        assert!(exit < Duration::from_secs(1), "{exit:?}");
        assert_eq!(code, Some(0));
    }
}

#[test]
fn sigterm_ends_a_service_that_is_stuck_in_the_card_too() {
    let mut service = Service::started(3);
    service.fault("stuck");
    std::thread::sleep(Duration::from_millis(100));
    let start = Instant::now();
    service.signal(libc::SIGTERM);
    let (free, exit, code) = service.wait_end(start);
    println!("FAKE CARD: SIGTERM while stuck: free after {free:?}, exit after {exit:?}");
    assert!(free < Duration::from_secs(1), "{free:?}");
    assert_eq!(code, Some(0));
}

#[test]
fn sigkill_frees_everything() {
    let mut service = Service::started(4);
    let start = Instant::now();
    service.signal(libc::SIGKILL);
    let (free, exit, code) = service.wait_end(start);
    println!("FAKE CARD: SIGKILL: free after {free:?}, exit after {exit:?}");
    assert_eq!(code, None);
}

#[test]
fn a_panic_in_any_thread_ends_the_process_and_frees_everything() {
    for (test, thread) in [(5, "audio"), (6, "button"), (7, "dns")] {
        let mut service = Service::prepare(test, true);
        service.start();
        service.wait_running();
        // Wait until the thread has run once, so the panic comes in the middle of its work.
        until("the status answers", || service.status().is_some());
        let start = Instant::now();
        service.fault(&format!("panic-{thread}"));
        let (free, exit, code) = service.wait_end(start);
        println!("FAKE CARD: panic in {thread} (its next pass included): free after {free:?}, exit after {exit:?}");
        assert_eq!(code, Some(EXIT_FAULT), "{thread}");
    }
}

#[test]
fn a_taken_port_means_the_card_is_never_opened() {
    let mut service = Service::prepare(8, false);
    let holder = UdpSocket::bind(service.listen).unwrap();
    service.start();
    until("the status gives the reason", || {
        let status = service.status();
        status.is_some_and(|s| s["card"]["last_error"].to_string().contains("cannot bind"))
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        for name in ["capture", "playback"] {
            let path = service.dir.path().join(format!("pcm-{name}"));
            assert!(!path.exists(), "{name} was opened");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(holder);
    service.wait_running();
}

/// During the 2 s wait nothing is held. Each try itself holds the port for an instant, so the
/// whole wait is checked: at least 1.5 s in a row without either.
#[test]
fn a_card_that_does_not_open_leaves_port_and_card_free_during_the_wait() {
    for (test, name) in [(9, "capture"), (10, "playback")] {
        let mut service = Service::prepare(test, false);
        service.fault(&format!("refuse-{name}"));
        service.start();
        until("the status gives the reason", || {
            let status = service.status();
            status.is_some_and(|s| s["card"]["last_error"].to_string().contains("cannot open"))
        });
        let (mut longest, mut since) = (Duration::ZERO, Instant::now());
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            if !service.holds_nothing() {
                since = Instant::now();
            }
            longest = longest.max(since.elapsed());
            std::thread::sleep(Duration::from_millis(5));
        }
        println!("FAKE CARD: {name} refused: nothing held for {longest:?} in a row");
        assert!(
            longest >= Duration::from_millis(1500),
            "{name}: {longest:?}"
        );
        std::fs::remove_file(service.dir.path().join(format!("refuse-{name}"))).unwrap();
        service.wait_running();
    }
}

#[test]
fn a_config_error_has_its_own_exit_code_and_touches_nothing() {
    let mut service = Service::prepare(11, false);
    std::fs::write(service.dir.path().join("config.toml"), "hub = \"\"").unwrap();
    service.start();
    let code = service.child.take().unwrap().wait().unwrap().code();
    assert_eq!(code, Some(EXIT_CONFIG));
    assert!(!service.dir.path().join("pcm-capture").exists());
}

fn cambox(args: &[&str]) -> std::process::Output {
    let binary = env!("CARGO_BIN_EXE_intercom-cambox");
    Command::new(binary).args(args).output().unwrap()
}

#[test]
fn the_shipped_binary_checks_configs_and_shows_its_version_and_commit() {
    let example = concat!(env!("CARGO_MANIFEST_DIR"), "/intercom-cambox.example.toml");
    let good = cambox(&["--check-config", "--config", example]);
    assert_eq!(good.status.code(), Some(0));

    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.toml");
    std::fs::write(
        &bad,
        "stream_name = \"cam7\"\nhub = \"\"\nstatus_bind = \"127.0.0.1:1\"",
    )
    .unwrap();
    let bad = bad.to_str().unwrap();
    let check = cambox(&["--check-config", "--config", bad]);
    assert_eq!(check.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&check.stderr).contains("neither an IPv4 address nor a host name")
    );
    // The service itself, before it touches the card or UDP 6980.
    assert_eq!(cambox(&["--config", bad]).status.code(), Some(EXIT_CONFIG));

    let version = String::from_utf8(cambox(&["--version"]).stdout).unwrap();
    let (name, rest) = version.trim().split_once(' ').unwrap();
    let (number, commit) = rest.split_once(' ').unwrap();
    assert_eq!(
        (name, number),
        ("intercom-cambox", env!("CARGO_PKG_VERSION"))
    );
    assert!(
        commit.starts_with('(') && commit.ends_with(')') && commit.len() >= 9,
        "{commit}"
    );
}

/// camera-box finds the card's owner by its thread id, so these names are part of the contract.
#[test]
fn the_threads_have_their_names() {
    let mut service = Service::prepare(12, true);
    service.start();
    service.wait_running();
    let tasks = format!("/proc/{}/task", service.pid());
    let names = || -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(Path::new(&tasks))
            .unwrap()
            .filter_map(|task| std::fs::read_to_string(task.ok()?.path().join("comm")).ok())
            .map(|name| name.trim().to_string())
            .collect();
        names.sort();
        names
    };
    let expected = [
        "audio",
        "button",
        "cambox-fake-car",
        "dns",
        "monitor",
        "vban-rx",
    ];
    let deadline = Instant::now() + DEADLINE;
    while names() != expected && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(names(), expected);
}

/// The real mic's way out, with a real button press: zeros first, then audio, and after a stop of
/// the return stream zeros again. `--nocapture` shows the gap a hub restart makes.
#[test]
fn a_hub_restart_closes_the_mic_and_opens_it_again() {
    let service = Service::started(13);
    let hub = service.hub.try_clone().unwrap();
    let (to, sending) = (service.listen, Arc::new(AtomicBool::new(false)));
    let send = Arc::clone(&sending);
    let restarted = Arc::new(std::sync::Mutex::new(None));
    let first_packet = Arc::clone(&restarted);
    std::thread::spawn(move || {
        // The first run has been up for a while; a restarted hub counts from 0.
        let (mut first_counter, mut n) = (1_000_000u32, 0u32);
        let (mut was_sending, mut next) = (false, Instant::now());
        loop {
            let on = send.load(Ordering::SeqCst);
            if on && !was_sending {
                (n, first_counter) = (first_counter, 0);
                next = Instant::now();
                *first_packet.lock().unwrap() = Some(next);
            }
            if on {
                let _ = hub.send_to(&return_packet("cam7", n, 5), to);
                n += 1;
            }
            was_sending = on;
            next += Duration::from_nanos(5_333_333);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    });
    let first_return = || restarted.lock().unwrap().unwrap();
    // The next packet that is all zeros, or that is not.
    let next_packet = |zeros: bool| {
        let deadline = Instant::now() + DEADLINE;
        let mut data = [0u8; 2048];
        loop {
            assert!(Instant::now() < deadline, "no such mic packet");
            let len = service.hub.recv(&mut data).unwrap();
            if data[28..len].iter().all(|&b| b == 0) == zeros {
                return Instant::now();
            }
        }
    };

    service.unmute();
    next_packet(true);
    sending.store(true, Ordering::SeqCst);
    next_packet(false);

    for down in [Duration::from_millis(500), Duration::from_secs(4)] {
        let stop = Instant::now();
        sending.store(false, Ordering::SeqCst);
        std::thread::sleep(down);
        // Skip what queued up, then start the hub again with its counter at 0.
        service.hub.set_nonblocking(true).unwrap();
        while service.hub.recv(&mut [0u8; 2048]).is_ok() {}
        service.hub.set_nonblocking(false).unwrap();
        sending.store(true, Ordering::SeqCst);
        let closed = next_packet(true);
        let opened = next_packet(false);
        let returned = first_return();
        println!(
            "MIC GAP, hub down {down:?}: its first return packet came {:?} after the stop, real \
             audio {:?} after that packet; a zero packet was seen {:?} after the stop",
            returned - stop,
            opened - returned,
            closed - stop
        );
        let limit = if down < Duration::from_secs(2) {
            2500
        } else {
            500
        };
        assert!(opened - returned < Duration::from_millis(limit));
    }
    // The status is made once a second.
    until("the status shows the open gate", || {
        let status = service.status().unwrap();
        status["hub"]["mic_tx"] == "open" && status["mute"]["muted"] == false
    });
}

#[test]
fn a_taken_status_port_never_stops_the_audio_and_no_other_port_is_used() {
    let mut service = Service::prepare(14, false);
    let holder = TcpListener::bind(service.status).unwrap();
    service.start();
    service.wait_running();
    std::thread::sleep(Duration::from_secs(1));
    let listening = |service: &Service| {
        let tcp = std::fs::read_to_string(format!("/proc/{}/net/tcp", service.pid())).unwrap();
        let ip = u32::from_ne_bytes(service.status.ip().octets());
        let mine = format!(" {ip:08X}:");
        tcp.lines()
            .filter(|l| l.contains(&mine) && l.contains(" 0A "))
            .count()
    };
    assert_eq!(listening(&service), 1, "only the holder listens there");
    drop(holder);
    until("the same port answers", || service.status().is_some());
    service.wait_running();
}

fn put_state(addr: SocketAddrV4, state: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let body = format!("{{\"state\":\"{state}\"}}");
    let request = format!(
        "PUT /api/state HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let code = head.split(' ').nth(1).unwrap().parse().unwrap();
    (code, body.to_string())
}

/// intercom#86: dcontroller switches the service off and on. Each change is written, answered
/// 202 and ends the process with 75 (systemd restarts it); the off service holds no card, no port
/// and no button and survives the "restart", and on brings the audio back.
#[test]
fn off_and_on_go_through_a_restart_and_off_holds_nothing_86() {
    let mut service = Service::prepare(40, false);
    // Not under /tmp: the config refuses a state file there (a private /tmp per run).
    let state_dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let file = state_dir.path().join("cambox-state.json");
    let mut config = std::fs::read_to_string(service.dir.path().join("config.toml")).unwrap();
    config.push_str(&format!(
        "state_file = \"{}\"\nmachine_name = \"linux-cam7\"\n",
        file.display()
    ));
    std::fs::write(service.dir.path().join("config.toml"), config).unwrap();
    service.start();
    service.wait_running();
    until("the status answers", || service.status().is_some());
    let on = service.status().unwrap();
    assert_eq!(on["state"], "on");
    assert_eq!(on["switchable"], true);
    assert_eq!(on["contract"], 2);
    assert_eq!(on["machine"]["name"], "linux-cam7");

    let start = Instant::now();
    let (code, body) = put_state(service.status, "off");
    assert_eq!(code, 202, "{body}");
    assert!(body.contains("\"state\":\"off\""), "{body}");
    let (_, _, exit) = service.wait_end(start);
    assert_eq!(exit, Some(intercom_rig::RESTART_EXIT_CODE));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "{\"state\":\"off\"}\n"
    );

    // systemd starts it again: off, only the status listener.
    service.start();
    until("the off status answers", || service.status().is_some());
    let off = service.status().unwrap();
    assert_eq!(off["state"], "off");
    assert_eq!(off["health"], "ok");
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        service.holds_nothing(),
        "an off service holds the card or the port"
    );

    let start = Instant::now();
    let (code, body) = put_state(service.status, "on");
    assert_eq!(code, 202, "{body}");
    let (_, _, exit) = service.wait_end(start);
    assert_eq!(exit, Some(intercom_rig::RESTART_EXIT_CODE));
    service.start();
    service.wait_running();
    until("the on status answers", || service.status().is_some());
    assert_eq!(service.status().unwrap()["state"], "on");
}

/// Without a state file the service is not switchable: a PUT is refused and changes nothing.
#[test]
fn without_a_state_file_a_put_is_refused_86() {
    let service = Service::started(41);
    until("the status answers", || service.status().is_some());
    assert_eq!(service.status().unwrap()["switchable"], false);
    let (code, body) = put_state(service.status, "off");
    assert_eq!(code, 400, "{body}");
    std::thread::sleep(Duration::from_millis(600));
    assert!(!service.port_free(), "the service must still run");
}

/// Off, and the state file's directory is no longer writable (another dynamic uid, a changed
/// mount): nothing could switch it on, so the off status warns and names the file (review round 2).
#[test]
fn an_off_service_that_cannot_write_its_state_warns_86() {
    use std::os::unix::fs::PermissionsExt;
    let mut service = Service::prepare(42, false);
    let keep = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let state_dir = keep.path().join("state");
    std::fs::create_dir(&state_dir).unwrap();
    let file = state_dir.join("cambox-state.json");
    std::fs::write(&file, "{\"state\":\"off\"}\n").unwrap();
    std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let mut config = std::fs::read_to_string(service.dir.path().join("config.toml")).unwrap();
    config.push_str(&format!("state_file = \"{}\"\n", file.display()));
    std::fs::write(service.dir.path().join("config.toml"), config).unwrap();
    service.start();
    until("the off status answers", || service.status().is_some());
    let off = service.status().unwrap();
    std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(off["state"], "off");
    assert_eq!(off["switchable"], false);
    assert_eq!(off["health"], "warn", "{off}");
    let problem = off["problems"][0].as_str().unwrap();
    assert!(problem.contains("cambox-state.json"), "{problem}");
    assert!(service.holds_nothing());
}
