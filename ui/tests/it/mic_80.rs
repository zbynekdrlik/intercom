//! intercom#80: the cutter's remote mic OFF on the level page, the host logic (which strip is a
//! camera's, the route, the body and the Slovak texts).

use intercom_ui::logic::{
    camera_of, mic_is_live, mic_state_text, mute_path, parse_levels, CameraMic, Status,
    StatusState, MIC_OFF_LABEL, MUTE_BODY,
};

const BODY: &str = r#"{"version":"1","levels":[
 {"name":"foh","label":"FOH","sources":["prog:1","prog:2"],"db":0,"muted":false,"min_db":-60,"max_db":12},
 {"name":"cam3","label":"Kamera 3","sources":["cam3"],"db":0,"muted":false,"min_db":-60,"max_db":12},
 {"name":"kamery","label":"Kamery","sources":["cam1","cam2"],"db":0,"muted":false,"min_db":-60,"max_db":12},
 {"name":"lv1","label":"LV1","sources":["lv1"],"db":0,"muted":false,"min_db":-60,"max_db":12},
 {"name":"master","label":"Master","sources":[],"db":0,"muted":false,"min_db":-60,"max_db":12,"master":true}
],"outputs":[],"cameras":[
 {"name":"cam1","mic_live":false,"last_rx_age_ms":null},
 {"name":"cam2","mic_live":false,"last_rx_age_ms":9000},
 {"name":"cam3","mic_live":true,"last_rx_age_ms":2}
]}"#;

#[test]
fn only_a_strip_whose_one_source_is_a_camera_gets_the_switch() {
    let body = parse_levels(BODY).unwrap();
    let cams: Vec<Option<String>> = body
        .levels
        .iter()
        .map(|l| camera_of(l, &body.cameras))
        .collect();
    assert_eq!(
        cams,
        [None, Some("cam3".to_string()), None, None, None],
        "FOH (channels), a group, a program feed and the master have none"
    );
}

#[test]
fn the_mic_is_live_only_when_the_hub_says_so() {
    let body = parse_levels(BODY).unwrap();
    assert!(mic_is_live(&body.cameras, "cam3"));
    assert!(!mic_is_live(&body.cameras, "cam1"));
    assert!(!mic_is_live(&body.cameras, "cam2"));
    assert!(!mic_is_live(&body.cameras, "cam9"), "an unknown camera");
}

#[test]
fn an_older_hub_without_cameras_shows_no_switch() {
    let body = parse_levels(
        r#"{"levels":[{"name":"cam3","label":"Kamera 3","sources":["cam3"],"db":0,"muted":false,"min_db":-60,"max_db":12}]}"#,
    )
    .unwrap();
    assert!(body.cameras.is_empty());
    assert_eq!(camera_of(&body.levels[0], &body.cameras), None);
    // A hub before #38 sent no sources either.
    let old = parse_levels(
        r#"{"levels":[{"name":"kamery","db":0,"muted":false,"min_db":-60,"max_db":12}],"cameras":[{"name":"kamery","mic_live":true}]}"#,
    )
    .unwrap();
    assert_eq!(camera_of(&old.levels[0], &old.cameras), None);
}

#[test]
fn the_switch_posts_an_empty_object_to_the_cameras_route() {
    assert_eq!(mute_path("cam3"), "/api/cambox/cam3/mute");
    assert_eq!(mute_path("a b"), "/api/cambox/a%20b/mute");
    assert_eq!(MUTE_BODY, "{}");
    let cam = CameraMic {
        name: "cam3".into(),
        mic_live: true,
        headset: None,
    };
    assert!(mic_is_live(&[cam], "cam3"));
}

#[test]
fn the_switch_speaks_slovak() {
    assert_eq!(MIC_OFF_LABEL, "Vypnúť mikrofón");
    assert_eq!(mic_state_text(true), "Mikrofón zapnutý");
    assert_eq!(mic_state_text(false), "Mikrofón vypnutý");
    let s = Status::mic_off("Kamera 3");
    assert_eq!(s.state, StatusState::Good);
    assert_eq!(s.text, "Kamera 3: príkaz na vypnutie mikrofónu odoslaný");
}
