//! intercom#75: every control of both pages has a name in the usage log (`wasm-bindgen-test`). The
//! level board (a source strip, a camera strip with its mic switch, the master, the pip switch) and
//! the phone view are mounted as the pages show them; every element the log counts as a control
//! (`CONTROL_SELECTOR`) must get a hooked name, never a `<tag>` gap. A new control without a
//! `data-role` fails here. The recording itself against the real hub is
//! `tests/e2e/ui-usage.spec.js`.

use intercom_ui::access::{AccessBody, Phone, PhoneList, PhonesPanel, Waiting};
use intercom_ui::levels::{LevelsBoard, Mixer, StripHandle};
use intercom_ui::logic::{CameraMic, Level, Pip};
use intercom_ui::phone::{Act, PhoneRefs, PhoneUi, PhoneView};
use intercom_ui::usage::{control_for, control_of};
use intercom_ui::usage_logic::{is_hooked, UsageKind, CONTROL_SELECTOR};
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_test::*;
use web_sys::{Element, HtmlElement};

fn level(name: &str, label: &str, sources: &[&str], master: bool) -> Level {
    Level {
        name: name.into(),
        label: label.into(),
        db: 0.0,
        muted: false,
        min_db: -60.0,
        max_db: 12.0,
        sources: sources.iter().map(|s| s.to_string()).collect(),
        master: Some(master),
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

/// Every control's name under `root`, failing on any `<tag>` gap.
fn names(root: &Element) -> Vec<String> {
    let all = root.query_selector_all(CONTROL_SELECTOR).unwrap();
    assert!(all.length() > 0, "no control found");
    let mut out = Vec::new();
    for i in 0..all.length() {
        let el: Element = all.item(i).unwrap().unchecked_into();
        // Its OWN hook: a control without one would otherwise borrow its container's name
        // (a strip's, a sheet's) and pass unseen.
        assert!(
            el.has_attribute("data-role"),
            "a control without its own data-role: {}",
            el.outer_html()
        );
        let name = control_of(&el).expect("a control is inside itself");
        assert!(
            is_hooked(&name),
            "a control without a data-role: {name} {}",
            el.outer_html()
        );
        out.push(name);
    }
    out
}

fn one(root: &Element, selector: &str) -> Element {
    root.query_selector(selector)
        .unwrap()
        .unwrap_or_else(|| panic!("no {selector}"))
}

#[wasm_bindgen_test]
async fn every_control_of_the_level_page_has_a_name() {
    let root = container();
    let mixer = Mixer::new();
    mixer.cameras.set(vec![CameraMic {
        name: "cam3".into(),
        mic_live: true,
        headset: None,
    }]);
    mixer.pip.set(Some(Pip {
        enabled: true,
        interval_s: 10,
        saved: None,
    }));
    let levels = [
        level("foh", "FOH", &["prog:1", "prog:2"], false),
        level("cam3", "Kamera 3", &["cam3"], false),
        level("master", "Master", &[], true),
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

    let got = names(&root);
    for want in [
        "foh:slider",
        "foh:mute",
        "cam3:slider",
        "cam3:mute",
        "cam3:mic-off",
        "cam3:headset-test",
        "master:slider",
        "master:mute",
        "pip",
    ] {
        assert!(got.iter().any(|n| n == want), "{want} missing in {got:?}");
    }
    // A use inside a control is that control's (the pip's state text is in its button).
    assert_eq!(
        control_of(&one(&root, "[data-role=pip-state]")).as_deref(),
        Some("pip")
    );
    // Bare page is no control.
    assert_eq!(control_of(&one(&root, "[data-role=status]")), None);
    assert_eq!(
        control_of(&one(&root, "[data-name=cam3] [data-role=label]")),
        None
    );
}

#[wasm_bindgen_test]
async fn every_control_of_the_cutter_s_phone_list_has_a_name() {
    let root = container();
    let list = PhoneList::new();
    let _mounted =
        leptos::mount::mount_to(root.clone(), move || view! { <PhonesPanel list=list /> });
    settle().await;
    assert_eq!(
        root.query_selector("button").unwrap(),
        None,
        "hidden without a list"
    );
    list.body.set(Some(AccessBody {
        waiting: vec![Waiting {
            id: "a1".into(),
            name: "Jozef".into(),
        }],
        more: 2,
        refused: vec![Waiting {
            id: "c3".into(),
            name: "Karol".into(),
        }],
        phones: vec![Phone {
            id: "b2".into(),
            name: "Peter".into(),
            last_login_s: 1_798_020_000,
        }],
    }));
    settle().await;
    assert_eq!(
        names(&root),
        [
            "phone-yes",
            "phone-no",
            "phone-yes-after-no",
            "phone-remove"
        ]
    );
    let more = one(&root, "[data-role=phones-more]").text_content();
    assert_eq!(more.as_deref(), Some("Ďalší čakajú: 2"));
    let approved = one(&root, "[data-role=phone-approved]")
        .text_content()
        .unwrap();
    assert!(
        approved.contains("Peter") && approved.contains("naposledy 23. 12. 2026"),
        "{approved}"
    );
    // One click only asks.
    let remove: HtmlElement = one(&root, "[data-role=phone-remove]").unchecked_into();
    remove.click();
    settle().await;
    assert_eq!(remove.text_content().unwrap(), "Naozaj odobrať?");
}

#[wasm_bindgen_test]
async fn every_control_of_the_phone_page_has_a_name() {
    let root = container();
    let ui = PhoneUi::new("1.2.3");
    let refs = PhoneRefs::new();
    let _mounted = leptos::mount::mount_to(root.clone(), move || {
        view! { <PhoneView ui=ui refs=refs act=Act::none() /> }
    });
    settle().await;

    let got = names(&root);
    for want in [
        "picture-wrap",
        "mic-toggle",
        "name-show",
        "settings-open",
        "mic-select",
        "name-change",
        "settings-close",
        "name",
        "name-save",
        "lost-retry",
        "tap-sound",
    ] {
        assert!(got.iter().any(|n| n == want), "{want} missing in {got:?}");
    }
    assert_eq!(control_of(&one(&root, "[data-role=conn]")), None);
    // A submit's target is the form: the form's own hook, not "no control".
    let form = one(&root, "[data-role=name-form]");
    assert_eq!(control_of(&form), None);
    assert_eq!(
        control_for(UsageKind::Submit, &form).as_deref(),
        Some("name-form")
    );
    assert_eq!(
        control_for(UsageKind::Click, &one(&root, "[data-role=name-save]")).as_deref(),
        Some("name-save")
    );
}

#[wasm_bindgen_test]
fn a_control_without_a_hook_shows_as_its_tag() {
    let root = container();
    root.set_inner_html(
        "<div data-role=\"x\"></div><section><button id=\"b\">?</button></section>",
    );
    let b = one(&root, "#b");
    assert_eq!(control_of(&b).as_deref(), Some("<button>"));
    assert!(!is_hooked(&control_of(&b).unwrap()));
}
