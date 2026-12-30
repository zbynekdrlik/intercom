//! The in-hub WebRTC phone leg's pure parts (intercom#42): the `[webrtc]` table and the `webrtc`
//! adapter in `Matrix::from_toml`, the phone ids, the signalling limits, the slot lifecycle and the
//! transport seam the page reads.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use intercom_hub::matrix::{Matrix, ADAPTER_WEBRTC, JANUS_REMOVED};
use intercom_hub::webrtc_http::transport_json;
use intercom_hub::webrtc_signal::{
    clean_display, client_key, filter_offer_candidates, is_json_content_type, is_lan_candidate,
    offer_candidate_ips, offer_rate, parse_display_body, parse_offer_body, pending_cap, PhoneId,
    RateLimiter, RefusalLog, SignalError, SlotTable, TurnMode, WebrtcConfig, DEFAULT_DISPLAY,
    DEFAULT_MAX_PHONES, DEFAULT_UDP_BIND, MAX_DISPLAY_CHARS, MAX_OFFER_CANDIDATES, MAX_SDP_BYTES,
    MAX_SIGNAL_BODY_BYTES,
};

fn hub_toml(phones_role: &str, phones_adapter: &str, ch: (usize, usize), extra: &str) -> String {
    format!(
        r#"
[hub]
bind = "0.0.0.0:8790"
vban_bind = "0.0.0.0:6980"
sample_rate = 48000
block_frames = 256
{extra}

[[participant]]
name = "cam1"
role = "cambox"
adapter = "vban"
host = "cam1.lan"
in_stream = "cam1"
out_stream = "cam1"
in_channels = 2
out_channels = 2

[[participant]]
name = "phones"
role = "{phones_role}"
adapter = "{phones_adapter}"
in_channels = {}
out_channels = {}

[[point]]
src = "cam1"
in_ch = 1
dst = "phones"
out_ch = 1

[[point]]
src = "phones"
in_ch = 1
dst = "cam1"
out_ch = 1
"#,
        ch.0, ch.1
    )
}

fn load(toml: &str) -> Result<Matrix, String> {
    Matrix::from_toml(toml).map_err(|e| format!("{e:#}"))
}

#[test]
fn the_webrtc_adapter_loads_on_the_phones_role_with_its_table() {
    let m = load(&hub_toml("phones", "webrtc", (2, 2), "[webrtc]\n")).expect("loads");
    let pid = m.webrtc_participant().expect("the webrtc participant");
    assert_eq!(m.participants[pid].adapter, ADAPTER_WEBRTC);
    let w = m.webrtc.expect("the table");
    assert_eq!(w.udp_bind, DEFAULT_UDP_BIND);
    assert_eq!(w.udp_bind, "0.0.0.0:6992");
    assert_eq!(w.max_phones, DEFAULT_MAX_PHONES);
    assert_eq!(w.max_phones, 16);
    assert!(w.host_ips.is_empty());
}

#[test]
fn the_webrtc_adapter_is_refused_off_the_phones_role_and_with_other_channels() {
    let e = load(&hub_toml("cutters", "webrtc", (2, 2), "[webrtc]\n")).unwrap_err();
    assert!(e.contains("only allowed on role 'phones'"), "{e}");
    let e = load(&hub_toml("phones", "webrtc", (1, 2), "[webrtc]\n")).unwrap_err();
    assert!(e.contains("2 in / 2 out"), "{e}");
}

#[test]
fn the_webrtc_adapter_needs_its_table_and_the_table_needs_the_adapter() {
    let e = load(&hub_toml("phones", "webrtc", (2, 2), "")).unwrap_err();
    assert!(e.contains("needs a [webrtc] table"), "{e}");
    let e = load(&hub_toml("phones", "none", (2, 2), "[webrtc]\n")).unwrap_err();
    assert!(e.contains("no participant has adapter 'webrtc'"), "{e}");
}

/// Janus was removed in 1.9.43 (intercom#42): an old config naming it fails the load loudly with
/// the reason and the way back, never a hub that silently ignores the phones' leg.
#[test]
fn a_janus_adapter_or_table_is_refused_with_the_removal_named() {
    let e = load(&hub_toml("phones", "janus", (2, 2), "")).unwrap_err();
    assert!(
        e.contains("participant 'phones': adapter 'janus' is no longer supported"),
        "{e}"
    );
    assert!(e.contains("removed in intercom 1.9.43"), "{e}");
    assert!(e.contains("pin intercom v1.9.42"), "{e}");
    assert!(e.contains(JANUS_REMOVED), "{e}");

    // The shape both strih TOMLs had up to 1.9.42: phones on webrtc, [janus] kept as the
    // fallback. The table alone is refused too.
    let old = "[janus]\napi_url = \"http://127.0.0.1:8088/janus\"\nroom = 1000\n\n[webrtc]\n";
    let e = load(&hub_toml("phones", "webrtc", (2, 2), old)).unwrap_err();
    assert!(e.contains("[janus] is no longer supported"), "{e}");
    assert!(e.contains(JANUS_REMOVED), "{e}");
    // An empty [janus] table is still a [janus] table.
    let e = load(&hub_toml("phones", "webrtc", (2, 2), "[janus]\n[webrtc]\n")).unwrap_err();
    assert!(e.contains("[janus] is no longer supported"), "{e}");
    // The deployed strih-pp TOML with its 1.9.42 [janus] table put back is refused.
    let pp = include_str!("../../../intercom.strih-pp.toml").replace(
        "[webrtc]\n",
        "[janus]\nroom = 1000\ncodec = \"opus\"\n\n[webrtc]\n",
    );
    assert!(pp.contains("[janus]"));
    let e = load(&pp).unwrap_err();
    assert!(e.contains("[janus] is no longer supported"), "{e}");
}

#[test]
fn at_most_one_webrtc_phones_leg() {
    let mut t = hub_toml("phones", "webrtc", (2, 2), "[webrtc]\n");
    t.push_str(
        r#"
[[participant]]
name = "phones2"
role = "phones"
adapter = "webrtc"
in_channels = 2
out_channels = 2
"#,
    );
    let e = load(&t).unwrap_err();
    assert!(e.contains("at most one 'webrtc'"), "{e}");
}

#[test]
fn the_webrtc_table_is_validated_at_load() {
    for (extra, needle) in [
        ("[webrtc]\nudp_bind = \"nonsense\"\n", "webrtc.udp_bind"),
        ("[webrtc]\nudp_bind = \"0.0.0.0:0\"\n", "fixed port"),
        ("[webrtc]\nmax_phones = 0\n", "max_phones must be 1..=64"),
        ("[webrtc]\nmax_phones = 65\n", "max_phones must be 1..=64"),
        (
            "[webrtc]\nhost_ips = [\"0.0.0.0\"]\n",
            "not an address a phone can send to",
        ),
        // Phase 3: `turn` names the relay's credential source, "cloudflare" or "off".
        (
            "[webrtc]\nturn = { url = \"turn:x\" }\n",
            "webrtc.turn must be \"cloudflare\" or \"off\"",
        ),
        (
            "[webrtc]\nturn = \"coturn\"\n",
            "webrtc.turn must be \"cloudflare\" or \"off\"",
        ),
        ("[webrtc]\nunknown_key = 1\n", "unknown field"),
        // [::] would deliver v4-mapped sources (review round 2).
        (
            "[webrtc]\nudp_bind = \"[::]:6992\"\n",
            "must be an IPv4 address",
        ),
    ] {
        let e = load(&hub_toml("phones", "webrtc", (2, 2), extra)).unwrap_err();
        assert!(e.contains(needle), "{extra}: {e}");
    }
    let m = load(&hub_toml(
        "phones",
        "webrtc",
        (2, 2),
        "[webrtc]\nudp_bind = \"10.0.0.5:7000\"\nmax_phones = 64\nhost_ips = [\"10.0.0.5\"]\n",
    ))
    .expect("a full table loads");
    let w = m.webrtc.unwrap();
    assert_eq!(w.validate().unwrap(), "10.0.0.5:7000".parse().unwrap());
    assert_eq!(w.host_ips, vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))]);
}

#[test]
fn the_turn_key_selects_the_hub_side_relay_and_defaults_to_off() {
    for (extra, mode) in [
        ("[webrtc]\n", TurnMode::Off),
        ("[webrtc]\nturn = \"off\"\n", TurnMode::Off),
        ("[webrtc]\nturn = \"cloudflare\"\n", TurnMode::Cloudflare),
    ] {
        let m = load(&hub_toml("phones", "webrtc", (2, 2), extra))
            .unwrap_or_else(|e| panic!("{extra}: {e}"));
        let w = m.webrtc.unwrap();
        w.validate().unwrap();
        assert_eq!(w.turn_mode(), mode, "{extra}");
    }
    assert_eq!(WebrtcConfig::default().turn_mode(), TurnMode::Off);
}

#[test]
fn both_strih_hubs_are_on_webrtc_with_the_cloudflare_relay() {
    // Phase 4 switched strih-snv; intercom#42 (owner 6.12.2026, no more double track) switched
    // strih-pp too (v1.9.42), and 1.9.43 removed Janus with both TOMLs' [janus] tables: going back
    // is the previous release (camera-box pins v1.9.42).
    for (box_name, toml) in [
        (
            "strih-snv",
            include_str!("../../../intercom.strih-snv.toml"),
        ),
        ("strih-pp", include_str!("../../../intercom.strih-pp.toml")),
    ] {
        let m = load(toml).expect(box_name);
        assert!(
            m.webrtc_participant().is_some(),
            "{box_name}: phones on webrtc"
        );
        let w = m.webrtc.as_ref().expect("the [webrtc] table");
        assert_eq!(w.turn_mode(), TurnMode::Cloudflare, "{box_name}");
        assert!(!toml.contains("\n[janus]"), "{box_name}: no [janus] table");
        assert!(!toml.contains("\"janus\""), "{box_name}: no janus adapter");
    }
}

#[test]
fn phone_ids_are_128_random_bits_in_32_hex() {
    let a = PhoneId::random().unwrap();
    let b = PhoneId::random().unwrap();
    assert_ne!(a, b);
    let s = a.to_string();
    assert_eq!(s.len(), 32);
    assert!(s
        .bytes()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert_eq!(PhoneId::parse(&s), Some(a));
    assert_eq!(a.short(), s[..8]);
    let fixed = PhoneId::from_bytes([0xab; 16]);
    assert_eq!(fixed.to_string(), "ab".repeat(16));
    for bad in [
        "",
        "ab",
        &"AB".repeat(16),
        &"zz".repeat(16),
        &"ab".repeat(17),
        "../etc/passwd",
    ] {
        assert_eq!(PhoneId::parse(bad), None, "{bad}");
    }
}

fn offer_body(sdp: &str, display: Option<&str>) -> Vec<u8> {
    let mut v = serde_json::json!({ "sdp": sdp });
    if let Some(d) = display {
        v["display"] = serde_json::json!(d);
    }
    serde_json::to_vec(&v).unwrap()
}

#[test]
fn an_offer_body_is_size_checked_before_and_after_parsing() {
    let ok = parse_offer_body(&offer_body(
        "v=0\r\no=- 1 1 IN IP4 0.0.0.0\r\n",
        Some("Kamera 1"),
    ))
    .unwrap();
    assert_eq!(ok.display, "Kamera 1");
    assert!(ok.sdp.starts_with("v=0"));
    // An SDP of exactly the limit passes the size check; one byte more is 413.
    let at_limit = format!("v=0{}", "x".repeat(MAX_SDP_BYTES - 3));
    assert!(parse_offer_body(&offer_body(&at_limit, None)).is_ok());
    let over = format!("v=0{}", "x".repeat(MAX_SDP_BYTES - 2));
    assert_eq!(
        parse_offer_body(&offer_body(&over, None)),
        Err(SignalError::TooLarge)
    );
    // A body over the transport limit is refused before any JSON is parsed.
    let huge = vec![b' '; MAX_SIGNAL_BODY_BYTES + 1];
    assert_eq!(parse_offer_body(&huge), Err(SignalError::TooLarge));
    assert!(matches!(
        parse_offer_body(b"{not json"),
        Err(SignalError::BadRequest(_))
    ));
    assert!(matches!(
        parse_offer_body(b"{\"display\":\"x\"}"),
        Err(SignalError::BadRequest(_))
    ));
    assert!(matches!(
        parse_offer_body(&offer_body("hello", None)),
        Err(SignalError::BadOffer(_))
    ));
    // No display: the default name.
    assert_eq!(
        parse_offer_body(&offer_body("v=0", None)).unwrap().display,
        DEFAULT_DISPLAY
    );
}

#[test]
fn signal_errors_map_to_their_http_status() {
    assert_eq!(SignalError::BadRequest("x".into()).status(), 400);
    assert_eq!(SignalError::BadOffer("x".into()).status(), 400);
    assert_eq!(SignalError::TooLarge.status(), 413);
    assert_eq!(SignalError::Full.status(), 503);
    assert_eq!(SignalError::Unavailable.status(), 503);
    assert_eq!(SignalError::UnknownPhone.status(), 404);
    assert!(SignalError::TooLarge.to_string().contains("16384"));
}

#[test]
fn display_names_are_cleaned_never_refused() {
    assert_eq!(clean_display("  Kamera   4 \n"), "Kamera 4");
    assert_eq!(clean_display("a\u{0}b\u{7}c"), "abc");
    assert_eq!(clean_display(""), DEFAULT_DISPLAY);
    assert_eq!(clean_display(" \t "), DEFAULT_DISPLAY);
    let long = "ž".repeat(200);
    assert_eq!(clean_display(&long).chars().count(), MAX_DISPLAY_CHARS);
    assert_eq!(
        parse_display_body(" {\"display\":\" Réžia \"}".as_bytes()).unwrap(),
        "Réžia"
    );
    assert!(matches!(
        parse_display_body(b"{}"),
        Err(SignalError::BadRequest(_))
    ));
    assert_eq!(
        parse_display_body(&vec![b'x'; MAX_SIGNAL_BODY_BYTES + 1]),
        Err(SignalError::TooLarge)
    );
}

#[test]
fn slots_are_allocated_lowest_first_up_to_the_cap_and_freed_by_generation() {
    let mut t = SlotTable::new(3);
    assert_eq!(t.capacity(), 3);
    let a = t.allocate().unwrap();
    let b = t.allocate().unwrap();
    let c = t.allocate().unwrap();
    assert_eq!((a.0, b.0, c.0), (0, 1, 2));
    assert!(
        a.1 < b.1 && b.1 < c.1,
        "every allocation gets a new generation"
    );
    assert_eq!(t.in_use(), 3);
    assert_eq!(t.allocate(), None, "full: the 503 case");
    // A stale free (an old generation) changes nothing.
    assert!(!t.free(1, b.1 + 100));
    assert_eq!(t.generation(1), Some(b.1));
    assert!(t.free(1, b.1));
    assert!(!t.free(1, b.1), "freed once only");
    assert_eq!(t.generation(1), None);
    let d = t.allocate().unwrap();
    assert_eq!(d.0, 1, "the freed slot is reused");
    assert!(d.1 > c.1, "with a fresh generation");
    assert!(!t.free(7, d.1), "out of range");
    assert_eq!(t.generation(7), None);
}

#[test]
fn api_phone_always_names_the_webrtc_transport() {
    // The only transport since Janus was removed in 1.9.43 (a page from before still asks).
    assert_eq!(transport_json(), serde_json::json!({"transport": "webrtc"}));
}

// intercom#42 review 🟡5: the answer goes to anonymous POSTers, so the default host candidates are
// the box's LAN addresses only.
#[test]
fn host_candidates_come_from_the_config_then_the_bind_then_the_lan() {
    let bind_any: SocketAddr = "0.0.0.0:6992".parse().unwrap();
    let ip = |s: &str| -> IpAddr { s.parse().unwrap() };
    let box_addrs: Vec<(String, IpAddr)> = [
        ("lo", "127.0.0.1"),
        ("enp3s0", "10.77.9.202"),
        ("enp3s0", "10.77.9.202"),
        ("enp5s0", "192.168.50.2"), // the Dante NIC (the guard says so)
        ("enp6s0", "169.254.10.2"), // link-local
        ("docker0", "172.17.0.1"),
        ("br-1a2b3c", "172.18.0.1"),
        ("veth12ab", "172.19.0.1"),
        ("tailscale0", "100.104.8.125"),
        ("wlp2s0", "100.64.3.4"), // CGNAT range on a real NIC: still not the LAN
        ("wlp2s0", "84.16.1.2"),  // a public address
        ("enp7s0", "172.16.5.5"),
    ]
    .iter()
    .map(|(n, a)| (n.to_string(), ip(a)))
    .collect();
    let cfg = WebrtcConfig::default();
    let got = cfg.candidate_ips(bind_any, &box_addrs, |a| a == ip("192.168.50.2"));
    assert_eq!(got, vec![ip("10.77.9.202"), ip("172.16.5.5")]);
    // A specific bind is the only candidate.
    let got = cfg.candidate_ips("127.0.0.1:6992".parse().unwrap(), &box_addrs, |_| false);
    assert_eq!(got, vec![ip("127.0.0.1")]);
    // Configured host_ips win over both.
    let cfg = WebrtcConfig {
        host_ips: vec![ip("84.16.1.2")],
        ..WebrtcConfig::default()
    };
    assert_eq!(
        cfg.candidate_ips(bind_any, &box_addrs, |_| true),
        vec![ip("84.16.1.2")]
    );
    assert!(is_lan_candidate("eth0", ip("192.168.1.10")));
    assert!(!is_lan_candidate("tun0", ip("10.8.0.2")));
    assert!(!is_lan_candidate("eth0", ip("::1")));
}

#[test]
fn unconnected_offers_may_hold_at_most_half_the_slots() {
    assert_eq!(pending_cap(16), 8);
    assert_eq!(pending_cap(4), 2);
    assert_eq!(pending_cap(3), 1);
    assert_eq!(pending_cap(1), 1);
}

#[test]
fn the_rate_limit_is_a_token_bucket_per_client_sized_for_a_whole_crew() {
    // Review round 3: a venue's crew shares ONE key through cloudflared, so a hub of N slots lets N
    // fresh offers in at once from one key, then one a second.
    assert_eq!(offer_rate(16), (16.0, 1.0));
    assert_eq!(offer_rate(2), (5.0, 1.0), "never under 5");
    let (burst, per_s) = offer_rate(16);
    let t0 = Instant::now();
    let mut r = RateLimiter::new(burst, per_s);
    for _ in 0..16 {
        assert!(r.allow("203.0.113.1", t0));
    }
    assert!(!r.allow("203.0.113.1", t0), "the burst is spent");
    assert!(
        r.allow("203.0.113.2", t0),
        "another client has its own bucket"
    );
    assert!(!r.allow("203.0.113.1", t0 + Duration::from_millis(900)));
    assert!(
        r.allow("203.0.113.1", t0 + Duration::from_millis(1000)),
        "one a second"
    );
    // A long pause refills to the burst, never beyond it.
    let later = t0 + Duration::from_secs(3600);
    for _ in 0..16 {
        assert!(r.allow("203.0.113.1", later));
    }
    assert!(!r.allow("203.0.113.1", later));
}

#[test]
fn a_peek_spends_nothing_and_a_spend_takes_exactly_one_token() {
    let t0 = Instant::now();
    let mut r = RateLimiter::new(2.0, 0.001);
    for _ in 0..10 {
        assert!(r.peek("k", t0), "looking never spends");
    }
    r.spend("k", t0);
    assert!(r.peek("k", t0));
    r.spend("k", t0);
    assert!(!r.peek("k", t0), "two spends empty a 2-token bucket");
    r.spend("k", t0); // a spend on an empty bucket is a no-op, never a debt
    assert!(!r.allow("k", t0));
    assert!(r.allow("k", t0 + Duration::from_secs(1000)), "it refills");
}

#[test]
fn the_client_key_trusts_headers_only_from_the_boxs_own_nginx_and_cloudflared() {
    let ip = |s: &str| -> Option<IpAddr> { Some(s.parse().unwrap()) };
    let lan = ip("10.77.9.1");
    let lo = ip("127.0.0.1");
    // A LAN client that skips nginx (the hub listens on 0.0.0.0:8790) cannot pick its key: its
    // headers are ignored, its own address counts (review round 2 🟡1).
    assert_eq!(
        client_key(Some("203.0.113.9"), Some("127.0.0.1"), lan),
        "10.77.9.1"
    );
    assert_eq!(client_key(None, Some("6.6.6.6"), lan), "10.77.9.1");
    // Through the box's nginx (peer loopback): nginx's X-Forwarded-For $remote_addr.
    assert_eq!(client_key(None, Some("10.77.9.50"), lo), "10.77.9.50");
    assert_eq!(
        client_key(Some("203.0.113.9"), Some("10.77.9.50"), lo),
        "10.77.9.50"
    );
    // A client cannot pick its key by prepending to X-Forwarded-For: the last hop counts.
    assert_eq!(
        client_key(None, Some("6.6.6.6, 10.77.9.50"), lo),
        "10.77.9.50"
    );
    // cloudflared -> nginx -> hub: nginx saw 127.0.0.1, so CF-Connecting-IP is the phone.
    assert_eq!(
        client_key(Some(" 203.0.113.9 "), Some("127.0.0.1"), lo),
        "203.0.113.9"
    );
    // Garbage in a header is no key: the peer (or nginx's hop) counts.
    assert_eq!(client_key(Some("evil"), Some("127.0.0.1"), lo), "127.0.0.1");
    assert_eq!(client_key(None, Some("not-an-ip"), lo), "127.0.0.1");
    assert_eq!(client_key(None, None, None), "unknown");
    // IPv6 is keyed by its /64: rotating inside the prefix is the same client.
    assert_eq!(
        client_key(None, None, ip("2001:db8:1:2:aaaa::1")),
        client_key(None, None, ip("2001:db8:1:2:bbbb:cccc:dddd:eeee"))
    );
    assert_eq!(
        client_key(None, None, ip("2001:db8:1:2::1")),
        "2001:db8:1:2::/64"
    );
    assert_ne!(
        client_key(None, None, ip("2001:db8:1:2::1")),
        client_key(None, None, ip("2001:db8:1:3::1"))
    );
    assert_eq!(
        client_key(Some("2001:db8:9:9::42"), Some("127.0.0.1"), lo),
        "2001:db8:9:9::/64"
    );
    // A v4-mapped peer is its IPv4 address.
    assert_eq!(client_key(None, None, ip("::ffff:10.77.9.7")), "10.77.9.7");
    // Canonical before the loopback checks (review round 3): a v4-mapped loopback peer is the
    // box's nginx, and a v4-mapped loopback hop is cloudflared.
    let mapped_lo = ip("::ffff:127.0.0.1");
    assert_eq!(
        client_key(None, Some("10.77.9.50"), mapped_lo),
        "10.77.9.50"
    );
    assert_eq!(
        client_key(Some("203.0.113.9"), Some("::ffff:127.0.0.1"), lo),
        "203.0.113.9"
    );
    assert_eq!(
        client_key(Some("::ffff:203.0.113.9"), Some("127.0.0.1"), lo),
        "203.0.113.9"
    );
}

#[test]
fn a_full_rate_limiter_evicts_the_least_recently_used_bucket_never_shares_one() {
    let t0 = Instant::now();
    let mut r = RateLimiter::with_capacity(2.0, 0.001, 3);
    // "a" spends its bucket; "b" and "c" are seen later.
    assert!(r.allow("a", t0));
    assert!(r.allow("a", t0));
    assert!(!r.allow("a", t0));
    assert!(r.allow("b", t0 + Duration::from_millis(1)));
    assert!(r.allow("c", t0 + Duration::from_millis(2)));
    // "a" is touched again (refused, still drained): now "b" is the least recently used.
    assert!(!r.allow("a", t0 + Duration::from_millis(3)));
    // A new client gets a full bucket of its own, never a shared one; "b" is evicted.
    for _ in 0..2 {
        assert!(r.allow("d", t0 + Duration::from_millis(4)));
    }
    assert!(!r.allow("d", t0 + Duration::from_millis(4)));
    assert_eq!(r.len(), 3);
    // Every new client keeps getting its own bucket, however many there are.
    for i in 0..100 {
        assert!(r.allow(&format!("n{i}"), t0 + Duration::from_millis(10 + i)));
    }
    assert_eq!(r.len(), 3);
}

#[test]
fn refused_offers_are_logged_at_most_every_ten_seconds_with_the_count() {
    let t0 = Instant::now();
    let mut log = RefusalLog::default();
    assert_eq!(log.note(t0), Some(1));
    for i in 1..50 {
        assert_eq!(log.note(t0 + Duration::from_millis(100 * i)), None);
    }
    assert_eq!(log.note(t0 + Duration::from_secs(10)), Some(50));
    assert_eq!(log.note(t0 + Duration::from_secs(11)), None);
}

#[test]
fn only_a_json_body_is_an_offer() {
    assert!(is_json_content_type(Some("application/json")));
    assert!(is_json_content_type(Some(
        "Application/JSON; charset=utf-8"
    )));
    assert!(!is_json_content_type(Some("text/plain")));
    assert!(!is_json_content_type(Some(
        "application/x-www-form-urlencoded"
    )));
    assert!(!is_json_content_type(None));
    assert_eq!(SignalError::RateLimited.status(), 429);
    assert_eq!(SignalError::UnsupportedMediaType.status(), 415);
}

#[test]
fn an_offer_may_name_the_phones_previous_id() {
    let id = PhoneId::from_bytes([7; 16]);
    let body = serde_json::json!({"sdp": "v=0", "replaces": id.to_string()});
    let req = parse_offer_body(&serde_json::to_vec(&body).unwrap()).unwrap();
    assert_eq!(req.replaces, Some(id));
    let body = serde_json::json!({"sdp": "v=0", "replaces": "not an id"});
    let req = parse_offer_body(&serde_json::to_vec(&body).unwrap()).unwrap();
    assert_eq!(req.replaces, None, "a malformed claim is no claim");
}

// intercom#42 review 🔴2: the hub keeps only plausible offer candidates (it is ICE-lite and never
// checks them anyway; phase 3 uses them for TURN permissions).
#[test]
fn implausible_offer_candidates_are_dropped() {
    let own: Vec<SocketAddr> = vec!["10.77.9.202:6992".parse().unwrap()];
    let sdp = [
        "v=0",
        "m=audio 9 UDP/TLS/RTP/SAVPF 111",
        "a=candidate:1 1 udp 2122260223 4f2e1c9a-1234.local 54321 typ host generation 0",
        "a=candidate:2 1 udp 1686052607 84.16.1.2 54322 typ srflx raddr 0.0.0.0 rport 0",
        "a=candidate:3 1 tcp 1518280447 10.0.0.5 9 typ host tcptype active",
        "a=candidate:4 1 udp 2122260223 10.0.0.5 53 typ host",
        "a=candidate:5 1 udp 2122260223 10.77.9.202 6992 typ host",
        "a=candidate:6 1 udp 2122260223 224.0.0.1 40000 typ host",
        "a=candidate:7 1 udp 2122260223 0.0.0.0 40000 typ host",
        "a=candidate:8 1 udp 2122260223 255.255.255.255 40000 typ host",
        "a=candidate:9 1 udp 2122260223 not-an-ip 40000 typ host",
        "a=candidate:10 1 udp 41885439 172.65.1.1 3478 typ relay raddr 84.16.1.2 rport 54322",
        "a=ice-ufrag:abcd",
        "",
    ]
    .join("\r\n");
    let (out, dropped) = filter_offer_candidates(&sdp, &own);
    assert_eq!(dropped, 7, "{out}");
    for kept in ["candidate:1 ", "candidate:2 ", "candidate:10 "] {
        assert!(out.contains(kept), "{kept} kept: {out}");
    }
    for gone in [
        "candidate:3 ",
        "candidate:4 ",
        "candidate:5 ",
        "candidate:6 ",
        "candidate:7 ",
        "candidate:8 ",
        "candidate:9 ",
    ] {
        assert!(!out.contains(gone), "{gone} dropped: {out}");
    }
    assert!(out.starts_with("v=0\r\nm=audio") && out.ends_with("a=ice-ufrag:abcd\r\n"));
    // At most MAX_OFFER_CANDIDATES are kept.
    let many: String = (0..20)
        .map(|i| format!("a=candidate:{i} 1 udp 1 84.16.1.{i} 50000 typ srflx\r\n"))
        .collect();
    let (out, dropped) = filter_offer_candidates(&many, &own);
    assert_eq!(out.matches("a=candidate").count(), MAX_OFFER_CANDIDATES);
    assert_eq!(dropped, 20 - MAX_OFFER_CANDIDATES);
}

// intercom#146: a browser lists its host addresses first. On a machine with many of them the public
// and the relayed address came after the eighth line, the hub dropped them, asked the relay for no
// permission and the phone never connected from outside the hall.
#[test]
fn many_host_addresses_leave_the_public_ones_in_the_offer() {
    let own: Vec<SocketAddr> = vec!["10.77.8.202:6992".parse().unwrap()];
    let mut lines: Vec<String> = (0..8)
        .map(|i| format!("a=candidate:h{i} 1 udp 2122260223 10.9.{i}.5 50000 typ host"))
        .collect();
    lines.push("a=candidate:l1 1 udp 2122260223 169.254.7.7 50000 typ host".into());
    lines.push("a=candidate:l2 1 udp 2122260223 100.104.8.1 50000 typ host".into());
    lines.push("a=candidate:l3 1 udp 2122260223 fe80::1 50000 typ host".into());
    lines.push("a=candidate:l4 1 udp 2122260223 2a00:1450::5 50000 typ host".into());
    // One public address behind many ports: it needs one permission, so it takes one place.
    lines.extend((0..10).map(|i| {
        format!(
            "a=candidate:s{i} 1 udp 1686052607 84.16.1.2 {} typ srflx",
            51000 + i
        )
    }));
    lines.push("a=candidate:r1 1 udp 41885439 172.65.1.1 40000 typ relay".into());
    lines.push("a=candidate:r2 1 udp 41885439 172.65.1.9 40001 typ relay".into());
    let total = lines.len();
    let sdp = format!("v=0\r\n{}\r\na=ice-ufrag:abcd\r\n", lines.join("\r\n"));

    let (out, dropped) = filter_offer_candidates(&sdp, &own);
    let ips = offer_candidate_ips(&out);
    for public in ["84.16.1.2", "172.65.1.1", "172.65.1.9"] {
        assert!(
            ips.contains(&public.parse().unwrap()),
            "{public} kept: {out}"
        );
    }
    // The cap stays, and the places left over go to the first of the others, in the offer's order.
    assert_eq!(out.matches("a=candidate").count(), MAX_OFFER_CANDIDATES);
    assert_eq!(dropped, total - MAX_OFFER_CANDIDATES);
    let kept: Vec<&str> = out
        .lines()
        .filter_map(|l| l.strip_prefix("a=candidate:")?.split(' ').next())
        .collect();
    assert_eq!(kept, ["h0", "h1", "h2", "h3", "h4", "s0", "r1", "r2"]);
    assert!(out.starts_with("v=0\r\n") && out.ends_with("a=ice-ufrag:abcd\r\n"));
}
