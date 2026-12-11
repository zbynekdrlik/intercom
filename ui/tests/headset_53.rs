//! intercom#53: the headset proof on the level page, the host logic (the hub's JSON, the colour,
//! the Slovak texts, the tone route).

use intercom_ui::logic::{
    headset_color, headset_of, headset_testable, headset_text, parse_levels, tone_path, tone_text,
    Status, StatusState, HEADSET_TEST_LABEL, TONE_BODY,
};

const BODY: &str = r#"{"version":"1","levels":[],"outputs":[],"cameras":[
 {"name":"cam1","mic_live":false,"last_rx_age_ms":null,
  "headset":{"state":"no_proof","color":"grey","reported":false,"played_db":null,"silent_while_fed_s":0,"reports":0,"rejected":0,"tone":null}},
 {"name":"cam3","mic_live":true,"last_rx_age_ms":2,
  "headset":{"state":"ok","color":"green","reported":true,"played_db":-18.5,"received_db":-30.0,"box_path":"ok","muted":false,"starved":false,"card_running":true,"silent_while_fed_s":0,"age_ms":300,"reports":40,"rejected":0,"tone":{"result":"heard","age_ms":6000,"best_db":-20.1}}},
 {"name":"cam5","mic_live":false,"last_rx_age_ms":null,
  "headset":{"state":"silent_while_fed","color":"red","reported":true,"played_db":-120.0,"silent_while_fed_s":17,"reports":90,"rejected":0,"tone":{"result":"not_heard","age_ms":6000,"best_db":-120.0}}},
 {"name":"cam7","mic_live":false,"last_rx_age_ms":null}
]}"#;

#[test]
fn the_hubs_headset_json_is_read_53() {
    let body = parse_levels(BODY).unwrap();
    let cam3 = headset_of(&body.cameras, "cam3").unwrap();
    assert_eq!(cam3.state, "ok");
    assert_eq!(cam3.played_db, Some(-18.5));
    assert_eq!(cam3.tone.as_ref().unwrap().result, "heard");
    // A hub before #53 sends no headset.
    assert!(headset_of(&body.cameras, "cam7").is_none());
    assert!(headset_of(&body.cameras, "cam9").is_none());
}

#[test]
fn colour_and_texts_follow_the_state_53() {
    let body = parse_levels(BODY).unwrap();
    let h = |n| headset_of(&body.cameras, n);
    assert_eq!(
        [h("cam1"), h("cam3"), h("cam5"), h("cam7")].map(headset_color),
        ["grey", "green", "red", "grey"]
    );
    assert_eq!(headset_text(h("cam1")), "Slúchadlá bez dôkazu");
    assert_eq!(headset_text(h("cam3")), "Slúchadlá hrajú");
    assert_eq!(headset_text(h("cam5")), "Slúchadlá TICHO!");
    assert_eq!(headset_text(h("cam7")), "Slúchadlá bez dôkazu");
    assert_eq!(tone_text(h("cam3")), "Test: tón prešiel");
    assert_eq!(tone_text(h("cam5")), "Test: tón NEPREŠIEL");
    assert_eq!(tone_text(h("cam1")), "");
    // The test proves something only on a camera that reports now.
    assert_eq!(
        [h("cam1"), h("cam3"), h("cam5"), h("cam7")].map(headset_testable),
        [false, true, true, false]
    );
    let stopped = parse_levels(
        r#"{"levels":[],"cameras":[{"name":"c","headset":{"state":"reports_stopped","color":"red","tone":{"result":"no_report"}}},
            {"name":"d","headset":{"state":"gone","color":"grey","tone":{"result":"playing"}}}]}"#,
    )
    .unwrap();
    assert_eq!(
        headset_text(headset_of(&stopped.cameras, "c")),
        "Slúchadlá nehlásia!"
    );
    assert_eq!(
        tone_text(headset_of(&stopped.cameras, "c")),
        "Test: bez hlásenia"
    );
    assert_eq!(
        headset_text(headset_of(&stopped.cameras, "d")),
        "Kamera nehlási"
    );
    assert_eq!(headset_color(headset_of(&stopped.cameras, "d")), "grey");
    assert!(!headset_testable(headset_of(&stopped.cameras, "c")));
    let unsure = parse_levels(
        r#"{"levels":[],"cameras":[{"name":"e","headset":{"state":"ok","color":"green","tone":{"result":"inconclusive"}}}]}"#,
    )
    .unwrap();
    assert_eq!(
        tone_text(headset_of(&unsure.cameras, "e")),
        "Test: nerozhodný, skús v tichu"
    );
    assert_eq!(
        tone_text(headset_of(&stopped.cameras, "d")),
        "Test: hrá tón…"
    );
}

#[test]
fn the_tone_route_body_and_status_53() {
    assert_eq!(tone_path("cam3"), "/api/cambox/cam3/tone");
    assert_eq!(TONE_BODY, "{}");
    assert_eq!(HEADSET_TEST_LABEL, "Test slúchadiel");
    let s = Status::tone_started("Kamera 3");
    assert_eq!(s.state, StatusState::Good);
    assert_eq!(s.text, "Kamera 3: testovací tón v slúchadlách (2 s)");
}
