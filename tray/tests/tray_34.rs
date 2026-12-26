//! intercom#34: the tray's pure parts — the page's address, the hub's status read from
//! `/api/version` (against a real local listener) and the icon.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

use intercom_tray::*;

#[test]
fn the_default_url_is_the_hubs_loopback_control_listener() {
    let c = parse_url(DEFAULT_URL).unwrap();
    assert_eq!(c.url, "http://127.0.0.1:8791/");
    assert_eq!(c.addr, "127.0.0.1:8791".parse().unwrap());
}

#[test]
fn a_url_off_loopback_or_without_http_or_a_numeric_port_is_refused() {
    for bad in [
        "https://127.0.0.1:8791/",
        "http://10.77.9.202:8791/",
        "http://strih-snv:8791/",
        "http://127.0.0.1/",
        "127.0.0.1:8791",
    ] {
        assert!(parse_url(bad).is_err(), "{bad} must be refused");
    }
    assert_eq!(
        parse_url("http://[::1]:9000/x").unwrap().addr,
        "[::1]:9000".parse().unwrap()
    );
}

#[test]
fn the_status_lines_say_what_the_cutter_needs() {
    assert_eq!(HubStatus::Unknown.line(), "Hub: zisťujem…");
    let up = status_from(Ok("1.9.26".into()));
    assert_eq!(up, HubStatus::Up("1.9.26".into()));
    assert_eq!(up.line(), "Hub v1.9.26 beží");
    assert!(up.is_up());
    let down = status_from(Err("127.0.0.1:8791: Connection refused".into()));
    assert_eq!(
        down.line(),
        "Hub nedostupný (127.0.0.1:8791: Connection refused)"
    );
    assert!(!down.is_up());
    assert!(!HubStatus::Unknown.is_up());
}

#[test]
fn an_answer_is_parsed_only_when_it_is_a_200_with_a_version() {
    let ok = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{\"version\":\"1.9.26\"}";
    assert_eq!(parse_version_answer(ok).unwrap(), "1.9.26");
    assert_eq!(
        parse_version_answer(b"HTTP/1.1 403 Forbidden\r\n\r\nno").unwrap_err(),
        "HTTP 403"
    );
    assert!(parse_version_answer(b"HTTP/1.1 200 OK\r\n\r\nnot json")
        .unwrap_err()
        .starts_with("not JSON"));
    assert_eq!(
        parse_version_answer(b"HTTP/1.1 200 OK\r\n\r\n{\"v\":1}").unwrap_err(),
        "no version in the answer"
    );
    assert_eq!(
        parse_version_answer(b"garbage").unwrap_err(),
        "no HTTP answer"
    );
}

/// A one-shot HTTP server on a free loopback port: returns its address and the request it saw.
fn serve_once(answer: &'static [u8]) -> (std::net::SocketAddr, std::thread::JoinHandle<String>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let h = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut buf = [0u8; 1024];
        let n = s.read(&mut buf).unwrap();
        s.write_all(answer).unwrap();
        String::from_utf8_lossy(&buf[..n]).into_owned()
    });
    (addr, h)
}

#[test]
fn the_status_read_asks_the_listener_with_a_loopback_host_and_reads_its_version() {
    let (addr, h) = serve_once(b"HTTP/1.1 200 OK\r\n\r\n{\"version\":\"1.9.26\"}");
    assert_eq!(
        fetch_version(addr, Duration::from_secs(2)).unwrap(),
        "1.9.26"
    );
    let req = h.join().unwrap();
    assert!(req.starts_with("GET /api/version HTTP/1.0\r\n"), "{req}");
    // The hub's control listener refuses a non-loopback Host (its DNS-rebinding guard).
    assert!(req.contains(&format!("Host: {addr}\r\n")), "{req}");
}

#[test]
fn a_refused_connection_is_a_down_status_naming_the_address() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    let e = fetch_version(addr, Duration::from_millis(500)).unwrap_err();
    assert!(e.starts_with(&addr.to_string()), "{e}");
}

#[test]
fn the_icon_is_headphones_on_a_clear_ground_green_when_up_grey_when_down() {
    let all = || (0..ICON_SIZE).flat_map(|y| (0..ICON_SIZE).map(move |x| (x, y)));
    let lit = |up| {
        all()
            .filter(|&(x, y)| icon_pixel(up, x, y).is_some())
            .collect::<Vec<_>>()
    };
    assert_eq!(lit(true), lit(false), "the same shape both ways");
    // The picture as it was before intercom#131: its size, the band's top, both cups, the clear middle.
    assert_eq!(lit(true).len(), 162);
    for (x, y) in [(16, 5), (3, 16), (29, 16)] {
        assert_eq!(icon_pixel(true, x, y), Some([46, 160, 67]), "{x} {y}");
        assert_eq!(icon_pixel(false, x, y), Some([128, 128, 128]), "{x} {y}");
    }
    for (x, y) in [(0, 0), (16, 18), (31, 31)] {
        assert_eq!(icon_pixel(true, x, y), None, "{x} {y}");
    }
}

#[test]
fn an_old_and_a_new_tray_share_the_sessions_lock() {
    // The trays up to 2.0.6 locked intercom-tray.lock.
    assert_eq!(NAME, "intercom-tray");
}

#[test]
fn the_tray_version_equals_the_workspace_version() {
    // The release ships both binaries from one tag; the tray is its own workspace (no inheritance).
    let root =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../Cargo.toml")).unwrap();
    let want = root
        .lines()
        .skip_while(|l| l.trim() != "[workspace.package]")
        .find_map(|l| {
            l.trim()
                .strip_prefix("version = ")
                .map(|v| v.trim_matches('"').to_string())
        })
        .expect("the root workspace version");
    assert_eq!(env!("CARGO_PKG_VERSION"), want);
}
