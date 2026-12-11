//! intercom#53: a camera strip's headset proof in a real browser (`wasm-bindgen-test`): the
//! colour and text follow the hub, the test button waits while a tone is under way. The click
//! against the real hub is `tests/e2e/levels.spec.js`.
#![cfg(target_arch = "wasm32")]

use intercom_ui::levels::{LevelsBoard, Mixer, StripHandle};
use intercom_ui::logic::{CameraMic, Headset, Level, ToneResult};
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_test::*;
use web_sys::{Element, HtmlButtonElement, HtmlElement};

wasm_bindgen_test_configure!(run_in_browser);

fn level(name: &str, label: &str, sources: &[&str]) -> Level {
    Level {
        name: name.into(),
        label: label.into(),
        db: 0.0,
        muted: false,
        min_db: -60.0,
        max_db: 12.0,
        sources: sources.iter().map(|s| s.to_string()).collect(),
        master: None,
    }
}

fn container() -> HtmlElement {
    let doc = web_sys::window().unwrap().document().unwrap();
    let div = doc.create_element("div").unwrap();
    doc.body().unwrap().append_child(&div).unwrap();
    div.unchecked_into()
}

async fn settle() {
    leptos::task::tick().await;
    leptos::task::tick().await;
}

fn cam(state: &str, color: &str, tone: Option<&str>) -> CameraMic {
    CameraMic {
        name: "cam3".into(),
        mic_live: false,
        headset: Some(Headset {
            state: state.into(),
            color: color.into(),
            played_db: None,
            tone: tone.map(|t| ToneResult { result: t.into() }),
        }),
    }
}

#[wasm_bindgen_test]
async fn the_headset_follows_the_hub_and_the_test_waits_53() {
    let root = container();
    let mixer = Mixer::new();
    mixer.cameras.set(vec![CameraMic {
        name: "cam3".into(),
        mic_live: false,
        headset: None,
    }]);
    let levels = [
        level("foh", "FOH", &["prog:1", "prog:2"]),
        level("cam3", "Kamera 3", &["cam3"]),
    ];
    mixer.strips.set(
        levels
            .iter()
            .map(|l| (l.clone(), StripHandle::new(l)))
            .collect(),
    );
    let _mounted = leptos::mount::mount_to(root.clone(), move || {
        view! { <LevelsBoard mixer=mixer version="1.2.3".to_string() /> }
    });
    settle().await;

    assert!(root
        .query_selector("[data-name=foh] [data-role=headset]")
        .unwrap()
        .is_none());
    let headset: Element = root
        .query_selector("[data-name=cam3] [data-role=headset]")
        .unwrap()
        .unwrap();
    let text = |sel: &str| {
        headset
            .query_selector(sel)
            .unwrap()
            .unwrap()
            .text_content()
            .unwrap()
    };
    assert_eq!(
        headset.get_attribute("data-camera").as_deref(),
        Some("cam3")
    );
    assert_eq!(headset.get_attribute("data-color").as_deref(), Some("grey"));
    assert_eq!(text("[data-role=headset-state]"), "Slúchadlá bez dôkazu");
    assert_eq!(text("[data-role=headset-tone]"), "");
    let button: HtmlButtonElement = headset
        .query_selector("[data-role=headset-test]")
        .unwrap()
        .unwrap()
        .unchecked_into();
    assert_eq!(button.text_content().unwrap(), "Test slúchadiel");
    assert!(button.disabled(), "no proof: the hub refuses a tone");

    mixer.show_cameras(vec![cam("ok", "green", None)]);
    settle().await;
    assert_eq!(
        headset.get_attribute("data-color").as_deref(),
        Some("green")
    );
    assert_eq!(text("[data-role=headset-state]"), "Slúchadlá hrajú");
    assert!(!button.disabled(), "it reports: the test can prove it");

    mixer.show_cameras(vec![cam("silent_while_fed", "red", Some("not_heard"))]);
    settle().await;
    assert_eq!(headset.get_attribute("data-color").as_deref(), Some("red"));
    assert_eq!(text("[data-role=headset-state]"), "Slúchadlá TICHO!");
    assert_eq!(text("[data-role=headset-tone]"), "Test: tón NEPREŠIEL");

    mixer.tone_busy.set(vec!["cam3".into()]);
    settle().await;
    assert!(button.disabled(), "a tone is under way");
    mixer.tone_busy.set(Vec::new());
    settle().await;
    assert!(!button.disabled());
    mixer.show_cameras(vec![cam("reports_stopped", "red", None)]);
    settle().await;
    assert!(button.disabled(), "its box stopped reporting");
}
