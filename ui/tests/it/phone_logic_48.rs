//! intercom#48 phase B: the phone page's plain logic on the host (`phone_logic`): the values,
//! texts and decisions of the old `web/app.js`, one for one.

use intercom_ui::phone_logic::*;
use serde_json::json;

#[test]
fn the_backoff_doubles_from_1_s_to_the_4_s_cap_with_up_to_30_percent_jitter() {
    // rnd = 1.0 is the top of the jitter: exactly the capped step.
    let top: Vec<f64> = (0..6).map(|a| reconnect_delay_ms(a, 1.0)).collect();
    assert_eq!(top, [1000.0, 2000.0, 4000.0, 4000.0, 4000.0, 4000.0]);
    // rnd = 0.0: 0.7 x the capped step (the jitter is applied AFTER the cap).
    let low: Vec<f64> = (0..4).map(|a| reconnect_delay_ms(a, 0.0)).collect();
    assert_eq!(low, [700.0, 1400.0, 2800.0, 2800.0]);
    // Math.round, halves up: 0.7 + 0.3 x 0.5 = 0.85 of 1000.
    assert_eq!(reconnect_delay_ms(0, 0.5), 850.0);
    // Never past the cap, even after a whole night of failures.
    assert_eq!(reconnect_delay_ms(u32::MAX, 0.999), 3999.0);
    assert!(reconnect_delay_ms(10_000, 1.0) <= RECONNECT_MAX_MS);
}

#[test]
fn the_countdown_says_the_next_try_in_whole_seconds_never_below_1() {
    assert_eq!(countdown_text(10_000.0, 7_100.0), "ďalší pokus o 3 s");
    assert_eq!(countdown_text(10_000.0, 9_999.0), "ďalší pokus o 1 s");
    assert_eq!(countdown_text(10_000.0, 12_000.0), "ďalší pokus o 1 s");
    assert_eq!(countdown_s(14_000.0, 10_000.0), 4.0);
}

#[test]
fn the_connection_bar_and_the_mic_texts_are_the_old_pages() {
    assert_eq!(Conn::Connecting.as_str(), "connecting");
    assert_eq!(Conn::Connecting.text(), "Pripájam…");
    assert_eq!(Conn::Connected.text(), "Pripojené");
    assert_eq!(Conn::Reconnecting.text(), "Odpojené – skúšam znova");
    assert_eq!(Mic::Off.label(), "Mikrofón vypnutý");
    assert_eq!(Mic::Pending.label(), "Povoľ mikrofón…");
    assert_eq!(Mic::On.label(), "MIKROFÓN ZAPNUTÝ");
    assert_eq!(Mic::Denied.label(), "Mikrofón nie je povolený");
    assert_eq!(Mic::On.as_str(), "on");
    // "Počujú ťa" only while the session is really up.
    assert_eq!(
        Mic::On.hint(Conn::Connected),
        "Počujú ťa — ťukni pre vypnutie"
    );
    assert_eq!(
        Mic::On.hint(Conn::Reconnecting),
        "Zapnutý — čakám na spojenie"
    );
    assert_eq!(Mic::On.hint(Conn::Connecting), MIC_ON_OFFLINE_HINT);
    assert_eq!(Mic::Off.hint(Conn::Reconnecting), "Ťukni pre zapnutie");
    assert_eq!(
        Mic::Pending.hint(Conn::Connected),
        "Prehliadač sa pýta na povolenie"
    );
    assert_eq!(
        Mic::Denied.hint(Conn::Connected),
        "Povoľ ho v nastaveniach prehliadača a ťukni znova"
    );
}

#[test]
fn only_a_turn_on_answer_with_usable_servers_replaces_the_default_ice_servers() {
    let on = json!({
        "turn": "on",
        "iceServers": [
            {"urls": ["stun:a", "turn:a?transport=udp"], "username": "u", "credential": "c"},
            {"urls": "turn:b"},
            {"username": "no urls"},
            {"urls": 5},
            null
        ]
    });
    let got = usable_ice_servers(&on.to_string()).unwrap();
    assert_eq!(
        got,
        vec![
            json!({"urls": ["stun:a", "turn:a?transport=udp"], "username": "u", "credential": "c"}),
            json!({"urls": "turn:b"}),
        ],
        "kept as the hub sent them, the unusable ones dropped"
    );
    for none in [
        json!({"turn": "off", "reason": "no key", "iceServers": []}),
        json!({"turn": "on", "iceServers": []}),
        json!({"turn": "on", "iceServers": [{"username": "x"}]}),
        json!({"turn": "on"}),
        json!({"turn": "error", "iceServers": [{"urls": "turn:x"}]}),
    ] {
        assert_eq!(usable_ice_servers(&none.to_string()), None, "{none}");
    }
    assert_eq!(usable_ice_servers("<html>not json"), None);
}

#[test]
fn the_offer_names_the_last_connected_session_only_when_there_is_one() {
    assert_eq!(
        offer_body("v=0", "Kamera 1", None),
        r#"{"sdp":"v=0","display":"Kamera 1"}"#
    );
    assert_eq!(
        offer_body("v=0", "Ján \"J\"", Some("abc")),
        r#"{"sdp":"v=0","display":"Ján \"J\"","replaces":"abc"}"#
    );
    assert_eq!(
        parse_offer_answer(r#"{"id":"0123","sdp":"v=0\r\n"}"#),
        Some(("0123".into(), "v=0\r\n".into()))
    );
    assert_eq!(parse_offer_answer(r#"{"id":"0123"}"#), None);
    assert_eq!(parse_offer_answer("nope"), None);
    assert_eq!(display_body("Kamera 9"), r#"{"display":"Kamera 9"}"#);
}

#[test]
fn the_name_is_the_stored_one_trimmed_else_kameraman() {
    assert_eq!(display_name("  Kamera 3 "), "Kamera 3");
    assert_eq!(display_name("   "), "Kameraman");
    assert_eq!(display_name(""), DEFAULT_NAME);
}

#[test]
fn the_settings_lines_and_the_version_come_from_the_hub() {
    assert_eq!(
        room_text(r#"{"participants":[{"name":"cam1"},{"name":"phones"}]}"#),
        Some("2 účastníkov".into())
    );
    assert_eq!(room_text(r#"{"version":"1"}"#), Some("? účastníkov".into()));
    assert_eq!(
        room_text("not json"),
        None,
        "unreachable, like a refused fetch"
    );
    assert_eq!(
        room_text("null"),
        None,
        "st.participants threw on null: unreachable"
    );
    assert_eq!(room_text("[]"), Some("? účastníkov".into()));
    assert_eq!(
        version_text(r#"{"version":"1.9.44"}"#),
        Some("v1.9.44".into())
    );
    assert_eq!(version_text(r#"{"version":""}"#), None);
    assert_eq!(version_text(r#"{}"#), None);
    assert_eq!(version_text("x"), None);
}

#[test]
fn the_meter_is_rms_dbfs_with_a_fast_attack_and_a_30_db_per_s_release() {
    assert_eq!(rms_db(&[0.0; 1024]), SILENCE_DB);
    assert_eq!(rms_db(&[]), SILENCE_DB);
    // A full-scale square wave: 0 dBFS; half scale: -6.02 dBFS.
    let full: Vec<f32> = (0..1024)
        .map(|i| if i % 2 == 0 { 1.0 } else { -1.0 })
        .collect();
    assert!(rms_db(&full).abs() < 1e-9);
    let half: Vec<f32> = full.iter().map(|s| s * 0.5).collect();
    assert!((rms_db(&half) + 6.0206).abs() < 1e-3);
    assert_eq!(rms_db(&[1e-9; 16]), -120.0, "floored at -120");
    // Attack: a louder frame shows at once.
    assert_eq!(meter_release(-20.0, -60.0, 0.016), -20.0);
    // Release: 30 dB/s, never below the new level.
    assert!((meter_release(-80.0, -20.0, 0.1) + 23.0).abs() < 1e-9);
    assert_eq!(meter_release(-21.0, -20.0, 0.25), -21.0);
    assert_eq!(frame_dt(1000.0, 0.0), 0.0, "the first frame");
    assert!((frame_dt(1016.0, 1000.0) - 0.016).abs() < 1e-12);
    assert_eq!(frame_dt(5000.0, 1000.0), 0.25, "a long gap is capped");
}

#[test]
fn the_meter_writes_its_bar_and_db_the_way_javascript_did() {
    assert_eq!(meter_level_css(-120.0), "--level: 0.0%");
    assert_eq!(meter_level_css(-60.0), "--level: 0.0%");
    assert_eq!(meter_level_css(-30.0), "--level: 50.0%");
    assert_eq!(meter_level_css(6.0), "--level: 100.0%");
    // toFixed(1) rounds a tie up, like JavaScript (Rust's {:.1} would print 12.2 for 12.25).
    assert_eq!(to_fixed1(12.25), "12.3");
    assert_eq!(to_fixed1(-0.01), "0.0");
    // data-db = String(Math.round(db)).
    assert_eq!(meter_db_attr(-120.0), "-120");
    assert_eq!(meter_db_attr(-44.5), "-44");
    assert_eq!(meter_db_attr(-0.2), "0");
    assert_eq!(meter_db_attr(-3.6), "-4");
}

#[test]
fn the_incoming_card_says_what_it_can_tell() {
    assert_eq!(meter_in_state(false, false, false), "čakám…");
    assert_eq!(meter_in_state(false, true, true), "ťukni pre zvuk");
    assert_eq!(meter_in_state(true, true, true), "hovorí");
    assert_eq!(meter_in_state(true, true, false), "ticho");
}

fn entry(t: &str, kind: Option<&str>, media: Option<&str>, packets: Option<f64>) -> StatEntry {
    StatEntry {
        kind_type: t.into(),
        kind: kind.map(Into::into),
        media_type: media.map(Into::into),
        packets,
        frames: None,
    }
}

#[test]
fn the_picture_is_shown_while_new_ones_are_decoded() {
    let video = |frames| StatEntry {
        frames,
        ..entry("inbound-rtp", Some("video"), None, Some(7.0))
    };
    let audio = entry("inbound-rtp", Some("audio"), None, Some(7.0));
    assert_eq!(decoded_pictures(std::slice::from_ref(&audio)), None);
    assert_eq!(decoded_pictures(&[audio, video(Some(3.0))]), Some(3.0));

    let mut seen = PictureSeen::default();
    assert!(!seen.moves(None, 1_000.0));
    assert!(!seen.moves(Some(0.0), 2_000.0), "a line, no picture yet");
    assert!(seen.moves(Some(5.0), 3_000.0));
    assert!(seen.moves(Some(5.0), 5_900.0), "a short gap");
    assert!(!seen.moves(Some(5.0), 6_000.0), "never a frozen picture");
    assert!(seen.moves(Some(6.0), 60_000.0));
    assert!(seen.moves(Some(1.0), 61_000.0));
    assert!(seen.moves(Some(2.0), 62_000.0), "a new session counts anew");
}

#[test]
fn the_inbound_audio_packets_sum_every_audio_entry_and_say_when_there_is_none() {
    assert_eq!(inbound_audio_packets(&[]), None);
    assert_eq!(
        inbound_audio_packets(&[
            entry("outbound-rtp", Some("audio"), None, Some(5.0)),
            entry("inbound-rtp", Some("video"), None, Some(7.0)),
        ]),
        None,
        "no inbound AUDIO entry: the browser does not report it"
    );
    assert_eq!(
        inbound_audio_packets(&[
            entry("inbound-rtp", Some("audio"), None, Some(100.0)),
            // older WebKit: mediaType instead of kind
            entry("inbound-rtp", None, Some("audio"), Some(20.0)),
            entry("inbound-rtp", Some(""), Some("audio"), None),
        ]),
        Some(120.0)
    );
}

#[test]
fn the_media_watchdog_rebuilds_only_after_4_s_without_a_new_packet() {
    let start = MediaSeen::new(1_000.0);
    assert_eq!(media_check(None, start, 9_000.0), MediaCheck::Blind);
    // The first count after a connect is a move (from -1); a zero count keeps the backoff.
    assert_eq!(
        media_check(Some(0.0), start, 2_000.0),
        MediaCheck::Moved {
            seen: MediaSeen {
                packets: 0.0,
                at: 2_000.0
            },
            reset_backoff: false
        }
    );
    let flowing = MediaSeen {
        packets: 50.0,
        at: 2_000.0,
    };
    assert_eq!(
        media_check(Some(100.0), flowing, 3_000.0),
        MediaCheck::Moved {
            seen: MediaSeen {
                packets: 100.0,
                at: 3_000.0
            },
            reset_backoff: true
        }
    );
    assert_eq!(
        media_check(Some(50.0), flowing, 6_000.0),
        MediaCheck::Waiting
    );
    assert_eq!(
        media_check(Some(50.0), flowing, 6_001.0),
        MediaCheck::Stalled
    );
}

#[test]
fn coming_back_probes_after_5_s_away_and_keeps_only_a_growing_count() {
    assert!(!returns_with_probe(4_999.0));
    assert!(returns_with_probe(RESUME_CHECK_MS));
    assert!(resume_keeps(Some(10.0), Some(11.0)));
    assert!(!resume_keeps(Some(10.0), Some(10.0)));
    assert!(!resume_keeps(Some(10.0), None));
    assert!(
        !resume_keeps(None, Some(3.0)),
        "this browser cannot tell: never trusted"
    );
}

#[test]
fn only_relay_1_exactly_forces_the_relay() {
    assert!(relay_forced("?relay=1"));
    assert!(relay_forced("?x=2&relay=1"));
    assert!(!relay_forced("?relay=11"));
    assert!(!relay_forced("?relay=true"));
    assert!(!relay_forced("?relay"));
    assert!(!relay_forced(""));
    assert!(!relay_forced("?norelay=1"));
    assert!(
        !relay_forced("?relay=0&relay=1"),
        "the first value counts (URLSearchParams.get)"
    );
}

#[test]
fn the_mic_list_and_its_fallback() {
    assert!(is_pickable_mic("audioinput", "abc"));
    assert!(!is_pickable_mic("audioinput", "default"));
    assert!(!is_pickable_mic("audioinput", ""));
    assert!(!is_pickable_mic("audiooutput", "abc"));
    assert_eq!(mic_option_label("", 2), "Mikrofón 2");
    assert_eq!(mic_option_label("USB", 2), "USB");
    // A remembered device that is gone falls back to the default once; a denial never does.
    assert!(mic_falls_back("dev", "OverconstrainedError"));
    assert!(mic_falls_back("dev", "NotFoundError"));
    assert!(!mic_falls_back("dev", "NotAllowedError"));
    assert!(!mic_falls_back("", "NotFoundError"));
}

#[test]
fn the_timing_constants_are_the_old_pages() {
    assert_eq!(
        (
            HUB_POLL_MS,
            CONNECT_TIMEOUT_MS,
            ICE_GRACE_MS,
            ANSWER_TIMEOUT_MS,
        ),
        (3000, 15000, 5000, 10000)
    );
    assert_eq!(
        (
            MEDIA_CHECK_MS,
            RESUME_PROBE_MS,
            ICE_FETCH_TIMEOUT_MS,
            ICE_GATHER_MAX_MS,
            LOST_LAYER_DELAY_MS,
        ),
        (1000, 1200, 6000, 3000, 8000)
    );
    assert_eq!((MEDIA_STALL_MS, RESUME_CHECK_MS), (4000.0, 5000.0));
    assert_eq!(
        (NAME_KEY, MIC_KEY),
        ("interkom.display", "interkom.micDevice")
    );
}

// intercom#115: the hub's answer to "may this phone join".
#[test]
fn the_access_answer_and_its_bar_texts() {
    use intercom_ui::phone_logic::{parse_access, Access, Conn};
    for (state, want) in [
        ("approved", Access::Approved),
        ("waiting", Access::Waiting),
        ("denied", Access::Denied),
        ("name", Access::Name),
        ("new", Access::New),
    ] {
        let body = format!("{{\"state\":\"{state}\"}}");
        assert_eq!(parse_access(&body), Some(want));
    }
    for bad in ["", "{}", "<html>", "{\"state\":\"x\"}", "{\"state\":1}"] {
        assert_eq!(parse_access(bad), None, "{bad}");
    }
    // Another venue's hub may know the phone.
    use intercom_ui::phone_logic::{
        access_body, bring_body, other_hubs, parse_brought, parse_voucher,
    };
    assert_eq!(
        access_body("Jozef", true),
        r#"{"display":"Jozef","vouchers":true}"#
    );
    assert_eq!(
        other_hubs(r#"{"state":"new","other_hubs":["https://a.b",1]}"#),
        ["https://a.b"]
    );
    for none in ["", r#"{"state":"new"}"#, r#"{"other_hubs":"x"}"#] {
        assert!(other_hubs(none).is_empty(), "{none}");
    }
    assert_eq!(parse_voucher(r#"{"voucher":"ab"}"#), Some("ab".to_owned()));
    for none in ["", "[]", r#"{"voucher":null}"#] {
        assert_eq!(parse_voucher(none), None, "{none}");
    }
    assert_eq!(
        bring_body("https://a.b", "ab"),
        r#"{"hub":"https://a.b","voucher":"ab"}"#
    );
    let brought = r#"{"state":"approved","name":"Jozef"}"#;
    assert_eq!(parse_brought(brought), Some("Jozef".to_owned()));
    let nameless = r#"{"state":"approved","name":"Kameraman"}"#;
    assert_eq!(parse_brought(nameless), Some(String::new()));
    assert_eq!(parse_brought(r#"{"state":"new"}"#), None);
    assert_eq!(Conn::Waiting.text(), "Čaká na schválenie strihačom");
    assert_eq!(
        (Conn::Waiting.as_str(), Conn::Refused.as_str()),
        ("waiting", "refused")
    );
}
