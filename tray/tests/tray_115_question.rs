//! intercom#115: the question about a new cameraman. What the tray reads and posts, which newcomer
//! it shows and where; the GTK window is `src/linux_question.rs`.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use intercom_tray::mix_window::{bottom_right, Rect, QUESTION_MARGIN};
use intercom_tray::{fetch_newcomers, post_answer, question_for, Newcomer};

const T: Duration = Duration::from_secs(2);

/// One connection answered with `status` and `body`; its request comes back on the channel.
fn one(status: &'static str, body: &'static str) -> (SocketAddr, Receiver<String>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(T)).unwrap();
        let mut buf = [0u8; 4096];
        let n = s.read(&mut buf).unwrap();
        let answer = format!("HTTP/1.0 {status}\r\n\r\n{body}");
        s.write_all(answer.as_bytes()).unwrap();
        let _ = tx.send(String::from_utf8_lossy(&buf[..n]).to_string());
    });
    (addr, rx)
}

fn n(id: &str) -> Newcomer {
    Newcomer {
        id: id.into(),
        name: format!("name {id}"),
    }
}

#[test]
fn the_waiting_phones_are_read_from_the_control_listener() {
    let (addr, rx) = one("200 OK", r#"[{"id":"a1","name":"Jožo"},{"id":"b2"}]"#);
    let got = fetch_newcomers(addr, T).unwrap();
    assert_eq!(got.len(), 1, "one without a name is no question");
    assert_eq!((got[0].id.as_str(), got[0].name.as_str()), ("a1", "Jožo"));
    let req = rx.recv_timeout(T).unwrap();
    let line = "GET /api/access/waiting HTTP/1.0\r\n";
    assert!(req.starts_with(line), "{req}");
    assert!(req.contains(&format!("Host: {addr}\r\n")), "{req}");
    let (addr, _rx) = one("404 Not Found", "");
    assert_eq!(fetch_newcomers(addr, T), Err("HTTP 404".into()));
    let (addr, _rx) = one("200 OK", "<html>");
    assert!(fetch_newcomers(addr, T).is_err());
}

#[test]
fn the_answer_is_posted_and_a_phone_that_left_needs_none() {
    let (addr, rx) = one("204 No Content", "");
    post_answer(addr, "a1", true, T).unwrap();
    let req = rx.recv_timeout(T).unwrap();
    assert!(req.starts_with("POST /api/access/a1 HTTP/1.0\r\n"), "{req}");
    assert!(req.ends_with("{\"approve\":true}"), "{req}");
    let (addr, _rx) = one("404 Not Found", "");
    assert_eq!(post_answer(addr, "a1", false, T), Ok(()));
    let (addr, _rx) = one("500 Oops", "");
    assert_eq!(post_answer(addr, "a1", false, T), Err("HTTP 500".into()));
}

#[test]
fn the_question_does_not_change_under_the_mouse() {
    let all = [n("a"), n("b"), n("c")];
    let gone = ["a".to_string()];
    let ask = |w: &[Newcomer], shown: Option<&str>, answered: &[String]| {
        question_for(w, shown, answered).map(|n| n.id.clone())
    };
    assert_eq!(ask(&all, None, &[]).as_deref(), Some("a"));
    assert_eq!(ask(&all, Some("b"), &[]).as_deref(), Some("b"));
    // The shown one left: the oldest. One just answered is not asked about again.
    assert_eq!(ask(&all, Some("x"), &[]).as_deref(), Some("a"));
    assert_eq!(ask(&all, None, &gone).as_deref(), Some("b"));
    assert_eq!(ask(&all[..1], Some("a"), &gone), None);
    assert_eq!(ask(&[], Some("a"), &[]), None);
}

#[test]
fn the_window_sits_in_the_bottom_right_above_the_taskbar() {
    let area = |x, y, width, height| Rect {
        x,
        y,
        width,
        height,
    };
    // strih-snv, 23.12.2026: 2560x1600 with a 30 px taskbar.
    assert_eq!(
        bottom_right((380, 140), &[area(0, 0, 2560, 1570)]),
        Some((2560 - 380 - QUESTION_MARGIN, 1570 - 140 - QUESTION_MARGIN))
    );
    let small = area(100, 50, 200, 100);
    assert_eq!(bottom_right((380, 140), &[small]), Some((100, 50)));
    assert_eq!(bottom_right((380, 140), &[]), None);
}
