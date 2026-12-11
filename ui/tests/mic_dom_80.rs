//! intercom#80: a camera strip's mic switch in a real browser (`wasm-bindgen-test`). The board is
//! mounted over a `Mixer` the test fills; the click against the real hub is
//! `tests/e2e/levels.spec.js`.
#![cfg(target_arch = "wasm32")]

use intercom_ui::levels::{LevelsBoard, Mixer, StripHandle};
use intercom_ui::logic::{CameraMic, Level};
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

#[wasm_bindgen_test]
async fn only_camera_strips_have_the_switch_and_it_follows_the_mic() {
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

    let foh = root
        .query_selector("[data-name=foh] [data-role=mic]")
        .unwrap();
    assert!(foh.is_none(), "FOH is no camera");
    let mic: Element = root
        .query_selector("[data-name=cam3] [data-role=mic]")
        .unwrap()
        .unwrap();
    assert_eq!(mic.get_attribute("data-camera").as_deref(), Some("cam3"));
    assert_eq!(mic.get_attribute("data-live").as_deref(), Some("false"));
    let state = mic
        .query_selector("[data-role=mic-state]")
        .unwrap()
        .unwrap();
    assert_eq!(state.text_content().unwrap(), "Mikrofón vypnutý");
    let button: HtmlButtonElement = mic
        .query_selector("[data-role=mic-off]")
        .unwrap()
        .unwrap()
        .unchecked_into();
    assert_eq!(button.text_content().unwrap(), "Vypnúť mikrofón");
    assert!(button.disabled(), "nothing to switch off");

    mixer.cameras.set(vec![CameraMic {
        name: "cam3".into(),
        mic_live: true,
        headset: None,
    }]);
    settle().await;
    assert_eq!(mic.get_attribute("data-live").as_deref(), Some("true"));
    assert_eq!(state.text_content().unwrap(), "Mikrofón zapnutý");
    assert!(
        !button.disabled(),
        "the mic is open: the cutter may switch it off"
    );
    assert!(mixer.mic_can_switch_off("cam3"));
    // While a switch-off is under way the button waits.
    mixer.mic_busy.set(vec!["cam3".into()]);
    settle().await;
    assert!(button.disabled());
    assert!(!mixer.mic_can_switch_off("cam3"));
    // A poll that still shows the mic live keeps it waiting; one that shows it off ends the wait.
    mixer.show_cameras(vec![CameraMic {
        name: "cam3".into(),
        mic_live: true,
        headset: None,
    }]);
    settle().await;
    assert!(button.disabled(), "the hub still counts its last packets");
    mixer.show_cameras(vec![CameraMic {
        name: "cam3".into(),
        mic_live: false,
        headset: None,
    }]);
    settle().await;
    assert!(mixer.mic_busy.get_untracked().is_empty());
    assert_eq!(state.text_content().unwrap(), "Mikrofón vypnutý");
    assert!(button.disabled(), "off: nothing to switch off");
}
