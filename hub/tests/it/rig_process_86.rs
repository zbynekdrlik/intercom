//! intercom#86 on the real hub binary: `PUT /api/state` from a site controller writes the state,
//! ends the process with 75 (systemd restarts it) even while a client holds a connection open,
//! the restarted OFF hub holds no VBAN socket, and ON brings it back.
//!
//! The controller must not be loopback (the site file refuses it), so the test talks to the hub
//! over this machine's own LAN address (`intercom_rig::live_ipv4`); a machine without one FAILS.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

fn free_tcp() -> u16 {
    std::net::TcpListener::bind("0.0.0.0:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn free_udp() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn lan_ip() -> Ipv4Addr {
    *intercom_rig::live_ipv4()
        .iter()
        .find(|ip| intercom_rig::is_rig_address(**ip))
        .expect("TEST FAILED: this machine has no non-loopback IPv4 address to act as a controller")
}

struct Hub {
    dir: tempfile::TempDir,
    http: SocketAddr,
    vban: u16,
    child: Option<Child>,
    /// Unique per hub of this run, so a status from another test's hub is never taken.
    machine: String,
}

static NEXT_HUB: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl Hub {
    fn new() -> Self {
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let ip = lan_ip();
        let port = free_tcp();
        let vban = free_udp();
        std::fs::write(
            dir.path().join("site.toml"),
            format!("[control]\ncontrollers = [\"{ip}\"]\n"),
        )
        .unwrap();
        let hub = Hub {
            dir,
            http: SocketAddr::new(ip.into(), port),
            vban,
            child: None,
            machine: format!(
                "test-box-{}-{}",
                std::process::id(),
                NEXT_HUB.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            ),
        };
        hub.write_config();
        hub
    }

    /// The routing TOML for the current ports.
    fn write_config(&self) {
        let (dir, port, vban) = (&self.dir, self.http.port(), self.vban);
        let toml = format!(
            "[hub]\nbind = \"0.0.0.0:{port}\"\nvban_bind = \"127.0.0.1:{vban}\"\nsample_rate = 48000\nblock_frames = 256\nmachine = \"{machine}\"\nstate_file = \"{state}\"\nsite_file = \"{site}\"\nlevels_file = \"{levels}\"\n\n[[participant]]\nname = \"mbc\"\nrole = \"program_ref\"\nadapter = \"vban\"\nhost = \"127.0.0.1\"\nin_stream = \"stream\"\nin_channels = 2\nout_channels = 0\n\n[[participant]]\nname = \"cutters\"\nrole = \"cutters\"\nadapter = \"none\"\nin_channels = 0\nout_channels = 2\n\n[[point]]\nsrc = \"mbc\"\nin_ch = 1\ndst = \"cutters\"\nout_ch = 1\n",
            machine = self.machine,
            state = dir.path().join("service-state.json").display(),
            site = dir.path().join("site.toml").display(),
            levels = dir.path().join("levels.toml").display(),
        );
        std::fs::write(dir.path().join("hub.toml"), toml).unwrap();
    }

    /// Start the hub and wait for its status. The free ports are released before the hub binds
    /// them, so another test may take one in between: a start that fails to bind picks new ports
    /// and tries again (at most three times).
    fn start(&mut self) {
        for _ in 0..3 {
            if self.try_start() {
                return;
            }
            let log = self.log();
            assert!(log.contains("bind"), "the hub ended at start:\n{log}");
            self.http.set_port(free_tcp());
            self.vban = free_udp();
            self.write_config();
        }
        panic!(
            "the hub could not bind free ports three times:\n{}",
            self.log()
        );
    }

    /// `false` = the hub ended before answering.
    fn try_start(&mut self) -> bool {
        let log = std::fs::File::create(self.dir.path().join("hub.log")).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_intercom-hub"))
            .arg("--config")
            .arg(self.dir.path().join("hub.toml"))
            .arg("--turn-config")
            .arg(self.dir.path().join("no-turn.toml"))
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.child = Some(child);
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            // Exit first: a hub that lost its port to another test's hub must never take that
            // hub's answer as its own (review round 3); the machine name tells them apart too.
            if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                self.child = None;
                eprintln!("the hub ended at start ({status})");
                return false;
            }
            if self
                .status()
                .is_some_and(|s| s["machine"]["name"] == self.machine.as_str())
            {
                return true;
            }
            assert!(
                Instant::now() < end,
                "the hub answers /api/status with machine.name {} (last seen: {:?}; a host with {} names its own machine):\n{}",
                self.machine,
                self.status().map(|s| s["machine"]["name"].clone()),
                intercom_rig::MEDIABOX_MACHINE_FILE,
                self.log()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn wait_exit(&mut self, within: Duration) -> ExitStatus {
        let mut child = self.child.take().unwrap();
        let end = Instant::now() + within;
        loop {
            if let Some(s) = child.try_wait().unwrap() {
                return s;
            }
            if Instant::now() > end {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "the hub did not exit within {within:?} after the state change; log:\n{}",
                    self.log()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("hub.log")).unwrap_or_default()
    }

    fn vban_held(&self) -> bool {
        UdpSocket::bind(("127.0.0.1", self.vban)).is_err()
    }

    fn request(&self, method: &str, path: &str, body: &str) -> Option<(u16, String)> {
        let mut s = TcpStream::connect_timeout(&self.http, Duration::from_secs(2)).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.http,
            body.len()
        );
        s.write_all(req.as_bytes()).ok()?;
        let mut text = String::new();
        s.read_to_string(&mut text).ok()?;
        let (head, body) = text.split_once("\r\n\r\n")?;
        let code = head.split(' ').nth(1)?.parse().ok()?;
        Some((code, body.to_string()))
    }

    fn status(&self) -> Option<serde_json::Value> {
        let (code, body) = self.request("GET", "/api/status", "")?;
        (code == 200).then_some(())?;
        serde_json::from_str(&body).ok()
    }

    fn put(&self, state: &str) -> (u16, String) {
        self.request("PUT", "/api/state", &format!("{{\"state\":\"{state}\"}}"))
            .expect("PUT /api/state answered")
    }

    /// A request whose body never finishes (a slow or stuck client): its handler is in flight, so
    /// a graceful server end waits for it.
    fn hold_request(&self) -> TcpStream {
        let mut s = TcpStream::connect(self.http).unwrap();
        let req = format!(
            "PUT /api/state HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{{\"sta",
            self.http
        );
        s.write_all(req.as_bytes()).unwrap();
        s
    }

    /// A WebSocket on `/ws`: the hub pushes its state into it for as long as it lives.
    fn hold_ws(&self) -> TcpStream {
        let mut s = TcpStream::connect(self.http).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let req = format!(
            "GET /ws HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            self.http
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = [0u8; 256];
        let n = s.read(&mut buf).unwrap();
        assert!(
            String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 101"),
            "{}",
            String::from_utf8_lossy(&buf[..n])
        );
        s
    }
}

impl Hub {
    /// End the hub (SIGKILL) and wait for it.
    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.stop();
        // A test that made the directory read-only and failed still leaves it removable.
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(self.dir.path(), std::fs::Permissions::from_mode(0o700));
    }
}

fn until(what: &str, within: Duration, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + within;
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn off_and_on_restart_the_real_hub_even_with_a_client_holding_a_connection_86() {
    let mut hub = Hub::new();
    hub.start();
    let on = hub.status().unwrap();
    assert_eq!(on["state"], "on");
    assert_eq!(on["contract"], 2);
    assert_eq!(on["switchable"], true);
    assert_eq!(on["machine"]["name"], hub.machine.as_str());
    assert!(hub.vban_held(), "an on hub holds its VBAN socket");

    // A client that never lets go (a phone's /ws, or the endless /interkom.mjpeg).
    let _ws = hub.hold_ws();
    let _stuck = hub.hold_request();
    std::thread::sleep(Duration::from_millis(200));
    let (code, body) = hub.put("off");
    assert_eq!(code, 202, "{body}");
    assert!(body.contains("\"state\":\"off\""), "{body}");
    let exit = hub.wait_exit(intercom_hub::rig_api::RESTART_DEADLINE + Duration::from_secs(2));
    assert_eq!(
        exit.code(),
        Some(intercom_rig::RESTART_EXIT_CODE),
        "{}",
        hub.log()
    );
    assert_eq!(
        std::fs::read_to_string(hub.dir.path().join("service-state.json")).unwrap(),
        "{\"state\":\"off\"}\n"
    );

    // systemd starts it again: off, the API only.
    hub.start();
    let off = hub.status().unwrap();
    assert_eq!(off["state"], "off");
    assert_eq!(off["health"], "ok", "{off}");
    assert!(!hub.vban_held(), "an off hub must not hold the VBAN socket");
    assert!(Path::new(&hub.dir.path().join("hub.log")).exists());

    let (code, body) = hub.put("on");
    assert_eq!(code, 202, "{body}");
    let exit = hub.wait_exit(intercom_hub::rig_api::RESTART_DEADLINE + Duration::from_secs(2));
    assert_eq!(
        exit.code(),
        Some(intercom_rig::RESTART_EXIT_CODE),
        "{}",
        hub.log()
    );
    hub.start();
    assert_eq!(hub.status().unwrap()["state"], "on");
    until(
        "the on hub holds its VBAN socket again",
        Duration::from_secs(5),
        || hub.vban_held(),
    );
}

/// Off with no controller in the site file: nothing could switch it on, so the off status warns
/// and says how to get out (review round 1).
#[test]
fn an_off_hub_without_a_controller_warns_86() {
    let mut hub = Hub::new();
    std::fs::remove_file(hub.dir.path().join("site.toml")).unwrap();
    std::fs::write(
        hub.dir.path().join("service-state.json"),
        "{\"state\":\"off\"}\n",
    )
    .unwrap();
    hub.start();
    let off = hub.status().unwrap();
    assert_eq!(off["state"], "off");
    assert_eq!(off["health"], "warn", "{off}");
    let problem = off["problems"][0].as_str().unwrap();
    assert!(problem.contains("no controller"), "{problem}");
    assert!(!hub.vban_held());
    assert_eq!(hub.put("on").0, 403);
    assert!(
        hub.log().contains("nothing can switch it on"),
        "{}",
        hub.log()
    );
}

/// A hub whose state directory it cannot write (another uid, a read-only mount) reads
/// `switchable: false` on both paths and refuses every PUT with 400; OFF it also warns, since
/// nothing can switch it on (review round 5: the main.rs wiring on the real binary).
#[test]
fn a_hub_that_cannot_write_its_state_directory_is_not_switchable_86() {
    use std::os::unix::fs::PermissionsExt;
    let mut hub = Hub::new();
    std::fs::write(hub.dir.path().join("hub.log"), "").unwrap();
    let dir = hub.dir.path().to_path_buf();
    let read_only = |on: bool| {
        let mode = if on { 0o500 } else { 0o700 };
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    read_only(true);
    hub.start();
    let on = hub.status().unwrap();
    assert_eq!(on["state"], "on");
    assert_eq!(on["switchable"], false, "{on}");
    assert_eq!(hub.put("off").0, 400);
    hub.stop();
    read_only(false);
    std::fs::write(dir.join("service-state.json"), "{\"state\":\"off\"}\n").unwrap();
    read_only(true);
    hub.start();
    let off = hub.status().unwrap();
    read_only(false);
    assert_eq!(off["state"], "off");
    assert_eq!(off["switchable"], false);
    assert_eq!(off["health"], "warn", "{off}");
    assert!(
        off["problems"].to_string().contains("not writable"),
        "{off}"
    );
    assert_eq!(hub.put("on").0, 400);
    assert!(!hub.vban_held());
}
