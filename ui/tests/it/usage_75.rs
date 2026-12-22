//! intercom#75: the usage log's rules on the host: a control's name, the exclusion, the buffer,
//! and the wire the page sends (the same fixture the hub's `ui_usage_75.rs` parses).

use intercom_ui::usage_logic::{
    control_name, excluded, is_hooked, UsageBatch, UsageBuffer, UsageEvent, UsageKind,
    MAX_CONTROL_CHARS, MAX_EVENTS,
};

fn ev(ts_ms: i64, page: &str, control: &str, kind: UsageKind) -> UsageEvent {
    UsageEvent {
        ts_ms,
        page: page.into(),
        control: control.into(),
        kind,
    }
}

#[test]
fn a_control_is_named_by_its_hook_and_its_strip() {
    assert_eq!(
        control_name(Some("slider"), Some("cam3"), "INPUT"),
        "cam3:slider"
    );
    assert_eq!(
        control_name(Some("mic-off"), Some("cam3"), "BUTTON"),
        "cam3:mic-off"
    );
    assert_eq!(control_name(Some("pip"), None, "BUTTON"), "pip");
    assert_eq!(
        control_name(Some("mic-toggle"), Some(""), "BUTTON"),
        "mic-toggle"
    );
    // No hook: the tag, a visible gap.
    assert_eq!(control_name(None, Some("cam3"), "BUTTON"), "<button>");
    assert_eq!(control_name(Some(""), None, "A"), "<a>");
    // Whatever a hook holds, the name stays in the hub's alphabet and length.
    assert_eq!(
        control_name(Some("Mic Off!"), Some("Kamera 3"), "X"),
        "kamera_3:mic_off_"
    );
    let long = control_name(Some(&"r".repeat(100)), None, "X");
    assert_eq!(long.chars().count(), MAX_CONTROL_CHARS);
    assert!(is_hooked("cam3:slider"));
    assert!(!is_hooked("<button>"));
    assert!(!is_hooked(""));
}

#[test]
fn automation_and_the_opt_out_key_record_nothing() {
    assert!(!excluded(false, None));
    assert!(excluded(true, None));
    assert!(excluded(false, Some("")));
    assert!(excluded(false, Some("1")));
}

#[test]
fn the_buffer_hands_back_whole_batches() {
    let mut b = UsageBuffer::default();
    assert_eq!(b.take(), None);
    for i in 0..MAX_EVENTS - 1 {
        assert_eq!(
            b.push(ev(i as i64, "phone", "mic-toggle", UsageKind::Click)),
            None
        );
    }
    let full = b
        .push(ev(9, "phone", "mic-toggle", UsageKind::Click))
        .expect("the 200th event sends the batch");
    assert_eq!(full.events.len(), MAX_EVENTS);
    assert_eq!(b.take(), None);
    b.push(ev(1, "phone", "", UsageKind::Page));
    assert_eq!(b.take().unwrap().events.len(), 1);
    assert_eq!(b.take(), None);
}

#[test]
fn the_page_sends_the_hubs_wire() {
    let batch = UsageBatch {
        events: vec![
            ev(
                1_765_450_000_000,
                "levels",
                "cam3:slider",
                UsageKind::Change,
            ),
            ev(1_765_450_001_000, "levels", "", UsageKind::Page),
            ev(1_765_450_002_000, "levels", "pip", UsageKind::Click),
        ],
    };
    let fixture = include_str!("../../../tests/fixtures/ui_usage_batch.json");
    assert_eq!(serde_json::to_string(&batch).unwrap(), fixture.trim());
    for (kind, text) in [
        (UsageKind::Click, "click"),
        (UsageKind::Change, "change"),
        (UsageKind::Submit, "submit"),
        (UsageKind::Page, "page"),
    ] {
        assert_eq!(kind.as_str(), text);
    }
}
