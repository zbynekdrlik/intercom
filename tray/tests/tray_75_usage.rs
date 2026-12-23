//! intercom#75: the tray menu's clicks go to the hub's usage log. The body is the hub's wire (page
//! `tray`, kind `click`), posted to the control listener with a loopback Host; a 204 is stored,
//! anything else (or nothing listening) is an error the tray only logs.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

use intercom_tray::{
    post_usage, record_use_now, usage_body, USAGE_COPY_URL, USAGE_EXIT, USAGE_NO, USAGE_OPEN,
    USAGE_TIMEOUT, USAGE_YES,
};

/// One connection answered with `status`; the request it read comes back on the channel.
fn one_answer(status: &'static str) -> (std::net::SocketAddr, std::sync::mpsc::Receiver<String>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut buf = vec![0u8; 4096];
        let mut got = Vec::new();
        // Read the head and the whole body (Content-Length).
        loop {
            let n = s.read(&mut buf).unwrap();
            got.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&got).to_string();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("Content-Length: "))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                if body.len() >= len {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        s.write_all(format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\n\r\n").as_bytes())
            .unwrap();
        tx.send(String::from_utf8_lossy(&got).to_string()).unwrap();
    });
    (addr, rx)
}

#[test]
fn the_body_is_the_hubs_wire() {
    let v: serde_json::Value =
        serde_json::from_str(&usage_body("copy-url", 1_765_450_000_000)).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"events": [{"ts_ms": 1_765_450_000_000i64, "page": "tray",
            "control": "copy-url", "kind": "click"}]})
    );
    // The hub's control alphabet: a-z 0-9 _ : < > -.
    for c in [USAGE_OPEN, USAGE_COPY_URL, USAGE_EXIT, USAGE_YES, USAGE_NO] {
        assert!(
            c.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'),
            "{c}"
        );
    }
}

#[test]
fn a_click_is_posted_to_the_control_listener() {
    let (addr, rx) = one_answer("204 No Content");
    post_usage(addr, USAGE_OPEN, 42, USAGE_TIMEOUT).unwrap();
    let req = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(req.starts_with("POST /api/ui-usage HTTP/1.0\r\n"), "{req}");
    assert!(req.contains(&format!("Host: {addr}\r\n")), "{req}");
    assert!(req.contains("Content-Type: application/json\r\n"), "{req}");
    let body = req.split_once("\r\n\r\n").unwrap().1;
    assert_eq!(body, usage_body(USAGE_OPEN, 42));
}

#[test]
fn a_refusal_or_no_hub_is_an_error() {
    let (addr, _rx) = one_answer("400 Bad Request");
    assert_eq!(
        post_usage(addr, USAGE_EXIT, 1, USAGE_TIMEOUT),
        Err("HTTP 400".into())
    );
    let free = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    assert!(post_usage(free, USAGE_EXIT, 1, USAGE_TIMEOUT).is_err());
    // The logging wrapper never panics either way.
    record_use_now(free, USAGE_EXIT, 1);
}

#[test]
fn a_menu_click_is_recorded_without_holding_the_menu() {
    let (addr, rx) = one_answer("204 No Content");
    intercom_tray::record_use(addr, USAGE_COPY_URL);
    let req = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let body: serde_json::Value =
        serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["events"][0]["control"], "copy-url");
    let ts = body["events"][0]["ts_ms"].as_i64().unwrap();
    assert!((intercom_tray::now_ms() - ts).abs() < 60_000);
}
