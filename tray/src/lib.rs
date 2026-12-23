//! The strih notebook's tray icon for the intercom hub (intercom#34, owner 19.11.2026: "musi byt
//! tale ikonka na otvorenie dole v bare"). The cutter opens the hub's level page from it instead of
//! typing a URL; it also shows whether the hub answers.
//!
//! This library is the pure part, tested without a desktop: the page's address, the browser it
//! opens, the hub's status read from `/api/version`, the icon's pixels and the session lock's path.
//! `src/linux.rs` is the thin GTK + `tray-icon` shell around it (dstack's dtray pattern, which the
//! strih boxes' tint2 systray already shows).

pub mod mix_window;

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The hub's loopback control listener (`[hub] control_bind`), where the level page lives.
pub const DEFAULT_URL: &str = "http://127.0.0.1:8791/";
/// How long one status read may take, connect and answer each.
pub const POLL_TIMEOUT: Duration = Duration::from_secs(2);
/// The longest `/api/version` answer read; the real one is about 150 bytes.
const MAX_ANSWER: u64 = 16 * 1024;

/// The page's address and the socket its status is read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlUrl {
    /// What the browser opens, exactly as given.
    pub url: String,
    /// The listener `/api/version` is read from.
    pub addr: SocketAddr,
}

/// `http://<loopback ip>:<port>/...` only: the control listener is loopback by design, so any
/// other address is a mistake, refused at start.
pub fn parse_url(url: &str) -> Result<ControlUrl, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("the level page URL must start with http://, got {url:?}"))?;
    let authority = rest.split('/').next().unwrap_or_default();
    let addr: SocketAddr = authority.parse().map_err(|_| {
        format!("the level page URL needs a numeric loopback address and port, got {url:?}")
    })?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "the level page is served on loopback only, got {} in {url:?}",
            addr.ip()
        ));
    }
    Ok(ControlUrl {
        url: url.to_string(),
        addr,
    })
}

/// A program to start and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// Directories searched after `PATH`: the strih boxes' only browser is the snap Firefox
/// (camera-box 19.11.2026), and a session unit's `PATH` may lack `/snap/bin`.
pub const EXTRA_DIRS: &[&str] = &["/snap/bin"];

/// The browser for `url`, the first found of: Firefox in a new window (the strih boxes), a
/// Chrome or Chromium app window (no address bar), else `xdg-open`. `exists` says whether a path is
/// an executable file (the real one checks the file system; tests pass a list).
pub fn choose_launch(
    path_var: Option<&OsStr>,
    url: &str,
    exists: impl Fn(&Path) -> bool,
) -> Launch {
    let mut dirs: Vec<PathBuf> = path_var
        .map(|p| std::env::split_paths(p).collect())
        .unwrap_or_default();
    dirs.extend(EXTRA_DIRS.iter().map(PathBuf::from));
    let find = |name: &str| dirs.iter().map(|d| d.join(name)).find(|p| exists(p));
    if let Some(p) = find("firefox") {
        return Launch {
            program: p,
            args: vec!["--new-window".into(), url.into()],
        };
    }
    for name in ["google-chrome", "chromium", "chromium-browser"] {
        if let Some(p) = find(name) {
            return Launch {
                program: p,
                args: vec![format!("--app={url}")],
            };
        }
    }
    Launch {
        program: find("xdg-open").unwrap_or_else(|| PathBuf::from("xdg-open")),
        args: vec![url.into()],
    }
}

/// Whether `p` is a file with an execute bit (what `choose_launch` is given at run time).
pub fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// What the tray shows about the hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubStatus {
    /// No read finished yet.
    Unknown,
    /// The control listener answered with this version.
    Up(String),
    /// It did not; why.
    Down(String),
}

impl HubStatus {
    /// The menu's status line (Slovak, the cutter reads it).
    pub fn line(&self) -> String {
        match self {
            HubStatus::Unknown => "Hub: zisťujem…".to_string(),
            HubStatus::Up(v) => format!("Hub v{v} beží"),
            HubStatus::Down(why) => format!("Hub nedostupný ({why})"),
        }
    }

    /// The icon's tooltip.
    pub fn tooltip(&self) -> String {
        format!("Interkom: hlasitosti strihača — {}", self.line())
    }

    /// Whether the icon is drawn as up.
    pub fn is_up(&self) -> bool {
        matches!(self, HubStatus::Up(_))
    }
}

/// The status from one finished read.
pub fn status_from(read: Result<String, String>) -> HubStatus {
    match read {
        Ok(v) => HubStatus::Up(v),
        Err(e) => HubStatus::Down(e),
    }
}

/// Reads `GET /api/version` from `addr` (HTTP/1.0, so the hub closes after the answer).
pub fn fetch_version(addr: SocketAddr, timeout: Duration) -> Result<String, String> {
    let mut s = TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("{addr}: {e}"))?;
    s.set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    s.set_write_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    // The control listener answers only a loopback Host (its DNS-rebinding guard).
    let req =
        format!("GET /api/version HTTP/1.0\r\nHost: {addr}\r\nAccept: application/json\r\n\r\n");
    s.write_all(req.as_bytes())
        .map_err(|e| format!("{addr}: {e}"))?;
    let mut raw = Vec::new();
    s.take(MAX_ANSWER)
        .read_to_end(&mut raw)
        .map_err(|e| format!("{addr}: {e}"))?;
    parse_version_answer(&raw)
}

/// The tray menu's controls as the hub's usage log names them (intercom#75): page `tray`, kind
/// `click`. The level page the menu opens records its own controls.
pub const USAGE_OPEN: &str = "open";
pub const USAGE_COPY_URL: &str = "copy-url";
pub const USAGE_EXIT: &str = "exit";
pub const USAGE_YES: &str = "access-yes";
pub const USAGE_NO: &str = "access-no";

/// The timeout of each step of one usage post (connect, write, each read). Exit waits for its post
/// inline: about 1 s at worst against a hub that accepts and then hangs, nothing when none
/// listens.
pub const USAGE_TIMEOUT: Duration = Duration::from_millis(300);

/// The JSON batch of one menu click at `ts_ms` (UTC unix ms): the hub's `/api/ui-usage` wire.
pub fn usage_body(control: &str, ts_ms: i64) -> String {
    serde_json::json!({
        "events": [{"ts_ms": ts_ms, "page": "tray", "control": control, "kind": "click"}]
    })
    .to_string()
}

/// `POST /api/ui-usage` of one menu click to the control listener at `addr` (HTTP/1.0, a loopback
/// Host for its DNS-rebinding guard); `Ok` when the hub stored it (204).
pub fn post_usage(
    addr: SocketAddr,
    control: &str,
    ts_ms: i64,
    timeout: Duration,
) -> Result<(), String> {
    let body = usage_body(control, ts_ms);
    let mut s = TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("{addr}: {e}"))?;
    s.set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    s.set_write_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    let req = format!(
        "POST /api/ui-usage HTTP/1.0\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes())
        .map_err(|e| format!("{addr}: {e}"))?;
    let mut raw = Vec::new();
    s.take(MAX_ANSWER)
        .read_to_end(&mut raw)
        .map_err(|e| format!("{addr}: {e}"))?;
    let text = String::from_utf8_lossy(&raw);
    let code = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("?");
    if code == "204" {
        Ok(())
    } else {
        Err(format!("HTTP {code}"))
    }
}

/// Now, UTC unix ms.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Record one menu click without holding the menu: posted from its own short-lived thread. A
/// failure is a debug line (usage is statistics; the hub may be down, the status line shows it).
pub fn record_use(addr: SocketAddr, control: &'static str) {
    let ts = now_ms();
    let spawned = std::thread::Builder::new()
        .name("tray-usage".into())
        .spawn(move || record_use_now(addr, control, ts));
    if let Err(e) = spawned {
        tracing::debug!(error = %e, control, "usage: no thread for the post");
    }
}

/// Record one menu click now, on this thread (Exit: the process ends right after).
pub fn record_use_now(addr: SocketAddr, control: &str, ts_ms: i64) {
    match post_usage(addr, control, ts_ms, USAGE_TIMEOUT) {
        Ok(()) => tracing::debug!(control, "usage: menu click recorded"),
        Err(e) => tracing::debug!(control, error = %e, "usage: menu click not recorded"),
    }
}

/// One newcomer waiting for the cutter (intercom#115).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Newcomer {
    pub id: String,
    pub name: String,
}

/// One request to the control listener (HTTP/1.0, a loopback Host): the status and the body.
fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: &str,
    timeout: Duration,
) -> Result<(String, String), String> {
    let fail = |e: std::io::Error| format!("{addr}: {e}");
    let mut s = TcpStream::connect_timeout(&addr, timeout).map_err(fail)?;
    s.set_read_timeout(Some(timeout)).map_err(fail)?;
    s.set_write_timeout(Some(timeout)).map_err(fail)?;
    let req = format!(
        "{method} {path} HTTP/1.0\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).map_err(fail)?;
    let mut raw = Vec::new();
    s.take(MAX_ANSWER).read_to_end(&mut raw).map_err(fail)?;
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| "no HTTP answer".to_string())?;
    let code = head.split_whitespace().nth(1).unwrap_or("?");
    Ok((code.to_string(), body.to_string()))
}

/// The newcomers that wait (`GET /api/access/waiting`), the oldest first; none on a hub that lets
/// every phone in.
pub fn fetch_newcomers(addr: SocketAddr, timeout: Duration) -> Result<Vec<Newcomer>, String> {
    let (code, body) = request(addr, "GET", "/api/access/waiting", "", timeout)?;
    if code != "200" {
        return Err(format!("HTTP {code}"));
    }
    let v: serde_json::Value =
        serde_json::from_str(body.trim()).map_err(|e| format!("not JSON: {e}"))?;
    let text = |w: &serde_json::Value, k: &str| w.get(k)?.as_str().map(str::to_string);
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            Some(Newcomer {
                id: text(w, "id")?,
                name: text(w, "name")?,
            })
        })
        .collect())
}

/// Send the cutter's answer; a newcomer who is not waiting any more (404) is answered too.
pub fn post_answer(addr: SocketAddr, id: &str, yes: bool, timeout: Duration) -> Result<(), String> {
    let body = format!("{{\"approve\":{yes}}}");
    let (code, _) = request(addr, "POST", &format!("/api/access/{id}"), &body, timeout)?;
    match code.as_str() {
        "204" | "404" => Ok(()),
        c => Err(format!("HTTP {c}")),
    }
}

/// Which newcomer the question window shows: the one it already shows while they wait (a question
/// must not change under the cutter's mouse), else the oldest; never one just answered, which the
/// hub may still list for one read.
pub fn question_for<'a>(
    waiting: &'a [Newcomer],
    shown: Option<&str>,
    answered: &[String],
) -> Option<&'a Newcomer> {
    let open = |n: &&Newcomer| !answered.contains(&n.id);
    waiting
        .iter()
        .filter(open)
        .find(|n| Some(n.id.as_str()) == shown)
        .or_else(|| waiting.iter().find(open))
}

/// The version from a raw HTTP answer: status 200 and a JSON body `{"version": "..."}`.
pub fn parse_version_answer(raw: &[u8]) -> Result<String, String> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| "no HTTP answer".to_string())?;
    let status = head.lines().next().unwrap_or_default();
    let code = status.split_whitespace().nth(1).unwrap_or_default();
    if code != "200" {
        return Err(format!("HTTP {}", if code.is_empty() { "?" } else { code }));
    }
    let v: serde_json::Value =
        serde_json::from_str(body.trim()).map_err(|e| format!("not JSON: {e}"))?;
    v.get("version")
        .and_then(|x| x.as_str())
        .map(str::to_string)
        .ok_or_else(|| "no version in the answer".to_string())
}

/// The icon's width and height, pixels.
pub const ICON_SIZE: u32 = 32;

/// The icon: a headphone band and two ear cups, green while the hub answers, grey otherwise, on a
/// clear ground. RGBA row by row, [`ICON_SIZE`] × [`ICON_SIZE`]; made in code, no image file.
pub fn icon_rgba(up: bool) -> Vec<u8> {
    let rgb: [u8; 3] = if up { [46, 160, 67] } else { [128, 128, 128] };
    let n = ICON_SIZE as i32;
    let (cx, cy) = (n / 2, n / 2 + 2);
    let mut out = Vec::with_capacity((ICON_SIZE * ICON_SIZE * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let (dx, dy) = (x - cx, y - cy);
            let d2 = dx * dx + dy * dy;
            // The band: an upper half ring of radius 11..14.
            let band = dy <= 0 && (11 * 11..=14 * 14).contains(&d2);
            // The cups: two blocks at the ring's ends, below its centre line.
            let cup = (2..=8).contains(&(y - cy + 6))
                && ((x - (cx - 13)).abs() <= 2 || (x - (cx + 13)).abs() <= 2);
            let on = band || cup;
            out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], if on { 255 } else { 0 }]);
        }
    }
    out
}

/// The session's single-instance lock file: one tray per desktop session.
pub fn lock_path(runtime_dir: Option<&Path>) -> Option<PathBuf> {
    runtime_dir.map(|d| d.join("intercom-tray.lock"))
}
