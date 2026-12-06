//! intercom#36: the alive pip's switch on the level page, the host logic (the API bodies and the
//! Slovak texts).

use intercom_ui::logic::{
    parse_levels, parse_pip, pip_body, pip_label, pip_state_text, Pip, PIP_PATH,
};

#[test]
fn the_levels_body_carries_the_pip_and_an_older_hub_none() {
    let with = parse_levels(
        r#"{"version":"1","levels":[],"outputs":[],"pip":{"enabled":false,"interval_s":10,"legs":8}}"#,
    )
    .unwrap();
    assert_eq!(
        with.pip,
        Some(Pip {
            enabled: false,
            interval_s: 10,
            saved: None
        })
    );
    let without = parse_levels(r#"{"version":"1","levels":[],"outputs":[]}"#).unwrap();
    assert_eq!(without.pip, None, "a hub before #36 or without listeners");
}

#[test]
fn the_switch_posts_exactly_enabled_and_reads_the_answer() {
    assert_eq!(PIP_PATH, "/api/pip");
    assert_eq!(pip_body(false), r#"{"enabled":false}"#);
    assert_eq!(pip_body(true), r#"{"enabled":true}"#);
    let a = parse_pip(r#"{"enabled":true,"interval_s":10,"legs":8,"saved":true}"#).unwrap();
    assert!(a.enabled);
    assert_eq!(a.saved, Some(true));
    assert!(parse_pip("off").is_err());
}

#[test]
fn the_switch_speaks_slovak() {
    assert_eq!(pip_label(10), "Pípanie v slúchadlách (každých 10 s)");
    assert_eq!(pip_state_text(true), "Zapnuté");
    assert_eq!(pip_state_text(false), "Vypnuté");
}
