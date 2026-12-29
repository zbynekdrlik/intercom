//! intercom#115, strih-snv 29.12.2026: the question about a new cameraman was up, but under
//! vswitcher's full-screen window. Openbox puts the focused full-screen window over every other
//! one, also one "always on top". The real tray program under a real Openbox: the cutter's click
//! on Áno has to reach it. Needs Xvfb, openbox, xterm, xdotool and
//! xrandr.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(20);
const TITLE: &str = "Interkom — nový kameraman";

/// Ends its program with the test.
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Desktop {
    display: String,
    home: std::path::PathBuf,
}

impl Desktop {
    fn start(&self, program: &str, args: &[&str]) -> Running {
        let child = self.command(program).args(args).spawn();
        Running(child.unwrap_or_else(|e| panic!("cannot start {program}: {e}")))
    }

    fn command(&self, program: &str) -> Command {
        let mut c = Command::new(program);
        c.env("DISPLAY", &self.display)
            .env("HOME", &self.home)
            .env("XDG_RUNTIME_DIR", &self.home)
            .env("GDK_BACKEND", "x11")
            .env("NO_AT_BRIDGE", "1")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS");
        c
    }

    fn xdotool(&self, args: &[&str]) -> String {
        let out = self.command("xdotool").args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn until(&self, what: &str, mut done: impl FnMut() -> bool) {
        let end = Instant::now() + WAIT;
        while !done() {
            assert!(Instant::now() < end, "not in time: {what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// A full-screen window with the keyboard focus, like vswitcher's.
    fn full_screen(&self, title: &str) -> Running {
        let args = ["-fullscreen", "-T", title, "-e", "sleep", "120"];
        let window = self.start("xterm", &args);
        // Activated by hand, as by a click into it: a window that opens while openbox still starts
        // is not given the focus.
        self.until(title, || {
            self.xdotool(&["search", "--name", title, "windowactivate"]);
            self.xdotool(&["getactivewindow", "getwindowname"]) == title
        });
        window
    }
}

fn x_server() -> (Running, String) {
    let mut child = Command::new("Xvfb")
        .args(["-displayfd", "1", "-screen", "0", "1280x800x24"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("Xvfb");
    let mut number = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut number)
        .unwrap();
    (Running(child), format!(":{}", number.trim()))
}

/// The hub's loopback listener with one waiting phone; the answers to it come on the channel.
fn hub() -> (SocketAddr, Receiver<String>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut s = s.unwrap();
            s.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = if request.starts_with("GET /api/version") {
                r#"{"version":"1.2.3"}"#
            } else if request.starts_with("GET /api/access/waiting") {
                r#"[{"id":"a1","name":"Jozef"}]"#
            } else {
                if request.starts_with("POST /api/access/") {
                    let _ = tx.send(request);
                }
                ""
            };
            let status = if body.is_empty() {
                "204 No Content"
            } else {
                "200 OK"
            };
            let _ = s.write_all(format!("HTTP/1.0 {status}\r\n\r\n{body}").as_bytes());
        }
    });
    (addr, rx)
}

fn field(shell: &str, name: &str) -> i32 {
    let line = shell.lines().find_map(|l| l.strip_prefix(name));
    line.unwrap_or_else(|| panic!("no {name} in {shell:?}"))
        .parse()
        .unwrap()
}

#[test]
fn the_question_is_answered_over_a_full_screen_window() {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("q115-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let (_x, display) = x_server();
    let desk = Desktop { display, home };
    let _wm = desk.start("openbox", &[]);
    // Only a window manager says which desktop is shown.
    desk.until("openbox", || !desk.xdotool(&["get_desktop"]).is_empty());
    let _first = desk.full_screen("cover one");

    let (addr, answers) = hub();
    let url = format!("http://{addr}/");
    let _tray = desk.start(env!("CARGO_BIN_EXE_intercom-tray"), &["--url", &url]);
    let mut id = String::new();
    desk.until("the question's window", || {
        id = desk.xdotool(&["search", "--onlyvisible", "--name", TITLE]);
        !id.is_empty()
    });
    assert_eq!(
        desk.xdotool(&["getactivewindow", "getwindowname"]),
        "cover one",
        "the question never takes the focus"
    );
    // vswitcher started again while a question is up.
    let _second = desk.full_screen("cover two");

    // The screen gets smaller while the question is up: it follows. Later than the second after
    // which the buttons come alive, because that lays the window out anew anyway.
    std::thread::sleep(Duration::from_secs(2));
    let small = "0 800 0 0 800 600 0 0 600";
    let mode: Vec<&str> = ["--newmode", "800x600"]
        .into_iter()
        .chain(small.split(' '))
        .collect();
    for args in [
        &mode[..],
        &["--addmode", "screen", "800x600"],
        &["--output", "screen", "--mode", "800x600"],
    ] {
        let done = desk.command("xrandr").args(args).status().unwrap();
        assert!(done.success(), "xrandr {args:?}");
    }
    desk.until("the question inside the smaller screen", || {
        let at = desk.xdotool(&["getwindowgeometry", "--shell", &id]);
        field(&at, "X=") + field(&at, "WIDTH=") <= 800
            && field(&at, "Y=") + field(&at, "HEIGHT=") <= 600
    });

    let at = desk.xdotool(&["getwindowgeometry", "--shell", &id]);
    let (x, y) = (
        field(&at, "X=") + field(&at, "WIDTH=") / 4,
        field(&at, "Y=") + field(&at, "HEIGHT=") - 30,
    );
    desk.xdotool(&["mousemove", &x.to_string(), &y.to_string()]);
    let answer = (0..10).find_map(|_| {
        desk.xdotool(&["click", "1"]);
        answers.recv_timeout(Duration::from_secs(1)).ok()
    });
    let answer = answer.expect("the click on Áno did not reach the question");
    assert!(answer.starts_with("POST /api/access/a1 "), "{answer}");
    assert!(answer.ends_with("{\"approve\":true}"), "{answer}");
    assert_eq!(
        desk.xdotool(&["getactivewindow", "getwindowname"]),
        "cover two",
        "the answer does not take the focus either"
    );
}
