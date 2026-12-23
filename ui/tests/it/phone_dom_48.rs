//! intercom#48 phase B: the phone page's components in a real browser (`wasm-bindgen-test`,
//! headless Chrome through `wasm-bindgen-test-runner`). No hub here: the view is mounted over
//! signals the test drives (a view without a controller: its handlers do nothing), and the
//! controller's connection side effects run without a session. The full page against the real hub
//! is `tests/e2e/phone.spec.js`, `webrtc*.spec.js`, `ice.spec.js` and `picture.spec.js`.

use intercom_ui::phone::{Act, MeterState, Phone, PhoneRefs, PhoneUi, PhoneView};
use intercom_ui::phone_logic::{Conn, Mic};
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_test::*;
use web_sys::{Element, HtmlElement, HtmlMediaElement, HtmlSelectElement};

fn container() -> HtmlElement {
    let doc = web_sys::window().unwrap().document().unwrap();
    let div = doc.create_element("div").unwrap();
    doc.body().unwrap().append_child(&div).unwrap();
    div.unchecked_into()
}

fn role(root: &Element, r: &str) -> Element {
    root.query_selector(&format!(r#"[data-role="{r}"]"#))
        .unwrap()
        .unwrap_or_else(|| panic!("no data-role={r}"))
}

fn attr(el: &Element, name: &str) -> Option<String> {
    el.get_attribute(name)
}

fn text(el: &Element) -> String {
    el.text_content().unwrap_or_default()
}

fn hidden(el: &Element) -> bool {
    el.has_attribute("hidden")
}

async fn settle() {
    leptos::task::tick().await;
    leptos::task::tick().await;
}

/// A mounted view over fresh signals (version 1.2.3), no controller.
fn mount() -> (HtmlElement, PhoneUi) {
    let root = container();
    let ui = PhoneUi::new("1.2.3");
    let refs = PhoneRefs::new();
    let handle = leptos::mount::mount_to(root.clone(), move || {
        view! { <PhoneView ui=ui refs=refs act=Act::none() /> }
    });
    handle.forget();
    (root, ui)
}

#[wasm_bindgen_test]
async fn the_view_has_every_hook_of_the_old_page_in_its_start_state() {
    let (root, _ui) = mount();
    settle().await;
    for r in [
        "conn",
        "conn-text",
        "conn-detail",
        "picture-wrap",
        "picture",
        "picture-placeholder",
        "picture-hint",
        "picture-close",
        "meter-in-state",
        "meter-in",
        "mic-toggle",
        "mic-label",
        "mic-hint",
        "meter-mic",
        "name-show",
        "name-value",
        "version",
        "settings-open",
        "settings",
        "mic-select",
        "name-change",
        "info-hub",
        "info-room",
        "settings-close",
        "name-sheet",
        "name-form",
        "name",
        "name-save",
        "conn-lost",
        "tap-for-sound",
        "remote-audio",
    ] {
        role(&root, r);
    }
    assert!(
        root.query_selector(r#"[data-role="connect"]"#)
            .unwrap()
            .is_none(),
        "no connect button: the page joins on load"
    );
    let conn = role(&root, "conn");
    assert_eq!(attr(&conn, "data-state").as_deref(), Some("connecting"));
    assert_eq!(text(&role(&root, "conn-text")), "Pripájam…");
    let mic = role(&root, "mic-toggle");
    assert_eq!(attr(&mic, "id").as_deref(), Some("mic-toggle"));
    assert_eq!(attr(&mic, "data-muted").as_deref(), Some("true"));
    assert_eq!(attr(&mic, "data-state").as_deref(), Some("off"));
    assert_eq!(attr(&mic, "aria-pressed").as_deref(), Some("false"));
    assert_eq!(text(&role(&root, "mic-label")), "Mikrofón vypnutý");
    assert_eq!(text(&role(&root, "mic-hint")), "Ťukni pre zapnutie");
    assert!(hidden(&role(&root, "meter-mic")));
    for r in ["tap-for-sound", "conn-lost", "name-sheet", "settings"] {
        assert!(hidden(&role(&root, r)), "{r} starts hidden");
    }
    // Always rendered (the iPhone's player needs it), seen only while the picture moves.
    let picture = role(&root, "picture");
    assert!(!hidden(&picture));
    assert_eq!(attr(&picture, "data-live").as_deref(), Some("false"));
    assert!(!hidden(&role(&root, "picture-placeholder")));
    assert_eq!(
        text(&role(&root, "picture-placeholder")),
        "Obraz zatiaľ nie je k dispozícii"
    );
    assert_eq!(
        attr(&role(&root, "picture"), "id").as_deref(),
        Some("interkom")
    );
    let meter = role(&root, "meter-in");
    assert_eq!(attr(&meter, "data-db").as_deref(), Some("-120"));
    assert_eq!(attr(&meter, "data-active").as_deref(), Some("false"));
    assert_eq!(attr(&meter, "style").as_deref(), Some("--level: 0.0%"));
    assert_eq!(text(&role(&root, "meter-in-state")), "ticho");
    let version = role(&root, "version");
    assert_eq!(text(&version), "v1.2.3");
    assert_eq!(attr(&version, "data-testid").as_deref(), Some("version"));
    assert_eq!(text(&role(&root, "name-value")), "Kameraman");
    assert_eq!(text(&role(&root, "info-hub")), "zisťujem…");
    assert_eq!(text(&role(&root, "info-room")), "—");
    let wrap = role(&root, "picture-wrap");
    assert_eq!(attr(&wrap, "data-fullscreen").as_deref(), Some("false"));
    assert_eq!(attr(&wrap, "tabindex").as_deref(), Some("0"));
    // The media sinks: autoplay + playsinline; the picture muted (it must autoplay).
    let audio = role(&root, "remote-audio");
    assert!(audio.has_attribute("autoplay") && audio.has_attribute("playsinline"));
    assert_eq!(attr(&audio, "id").as_deref(), Some("remote-audio"));
    let video: HtmlMediaElement = role(&root, "picture").unchecked_into();
    assert!(video.muted(), "a muted video needs no touch to play");
    assert!(video.has_attribute("playsinline") && video.has_attribute("autoplay"));
    let select: HtmlSelectElement = role(&root, "mic-select").unchecked_into();
    assert_eq!(
        select.length(),
        1,
        "only the default mic until the list is read"
    );
    assert_eq!(select.value(), "");
    let name = role(&root, "name");
    assert_eq!(attr(&name, "maxlength").as_deref(), Some("24"));
    assert_eq!(
        attr(&role(&root, "name-save"), "type").as_deref(),
        Some("submit")
    );
}

#[wasm_bindgen_test]
async fn the_view_follows_its_signals() {
    let (root, ui) = mount();
    ui.conn.set(Conn::Reconnecting);
    ui.conn_detail.set("ďalší pokus o 3 s".into());
    ui.mic.set(Mic::On);
    ui.mic_hint.set(Mic::On.hint(Conn::Reconnecting));
    ui.picture.set(true);
    ui.is_max.set(true);
    ui.fullscreen.set(true);
    ui.meter_in.set(MeterState {
        style: "--level: 50.0%".into(),
        db: "-30".into(),
        active: true,
    });
    ui.in_state.set("hovorí");
    ui.in_voice.set(true);
    ui.tap_layer.set(true);
    ui.lost_layer.set(true);
    ui.name.set("Kamera 9".into());
    ui.version.set("v2.0.0".into());
    settle().await;
    let conn = role(&root, "conn");
    assert_eq!(attr(&conn, "data-state").as_deref(), Some("reconnecting"));
    assert_eq!(text(&role(&root, "conn-text")), "Odpojené – skúšam znova");
    assert_eq!(text(&role(&root, "conn-detail")), "ďalší pokus o 3 s");
    let mic = role(&root, "mic-toggle");
    assert_eq!(attr(&mic, "data-muted").as_deref(), Some("false"));
    assert_eq!(attr(&mic, "data-state").as_deref(), Some("on"));
    assert_eq!(attr(&mic, "aria-pressed").as_deref(), Some("true"));
    assert_eq!(text(&role(&root, "mic-label")), "MIKROFÓN ZAPNUTÝ");
    assert_eq!(
        text(&role(&root, "mic-hint")),
        "Zapnutý — čakám na spojenie"
    );
    assert!(!hidden(&role(&root, "meter-mic")));
    assert_eq!(
        attr(&role(&root, "picture"), "data-live").as_deref(),
        Some("true")
    );
    assert!(hidden(&role(&root, "picture-placeholder")));
    let wrap = role(&root, "picture-wrap");
    assert!(wrap.class_list().contains("is-max"));
    assert_eq!(attr(&wrap, "data-fullscreen").as_deref(), Some("true"));
    let meter = role(&root, "meter-in");
    assert_eq!(attr(&meter, "data-db").as_deref(), Some("-30"));
    assert_eq!(attr(&meter, "data-active").as_deref(), Some("true"));
    assert_eq!(attr(&meter, "style").as_deref(), Some("--level: 50.0%"));
    let card = meter.closest(".incoming").unwrap().unwrap();
    assert_eq!(attr(&card, "data-voice").as_deref(), Some("true"));
    assert_eq!(text(&role(&root, "meter-in-state")), "hovorí");
    assert!(!hidden(&role(&root, "tap-for-sound")));
    assert!(!hidden(&role(&root, "conn-lost")));
    assert_eq!(text(&role(&root, "name-value")), "Kamera 9");
    assert_eq!(text(&role(&root, "version")), "v2.0.0");
    ui.mic.set(Mic::Denied);
    ui.is_max.set(false);
    settle().await;
    assert_eq!(attr(&mic, "data-muted").as_deref(), Some("true"));
    assert_eq!(text(&role(&root, "mic-label")), "Mikrofón nie je povolený");
    assert!(hidden(&role(&root, "meter-mic")));
    assert!(!wrap.class_list().contains("is-max"));
}

#[wasm_bindgen_test]
async fn the_layers_close_from_the_view_itself() {
    let (root, ui) = mount();
    ui.tap_layer.set(true);
    ui.settings_open.set(true);
    settle().await;
    // A tap on the "Ťukni pre zvuk" layer hides it; "Hotovo" closes the settings sheet.
    role(&root, "tap-for-sound")
        .unchecked_into::<HtmlElement>()
        .click();
    role(&root, "settings-close")
        .unchecked_into::<HtmlElement>()
        .click();
    settle().await;
    assert!(hidden(&role(&root, "tap-for-sound")));
    assert!(hidden(&role(&root, "settings")));
    assert!(!ui.tap_layer.get_untracked() && !ui.settings_open.get_untracked());
    // A tap on the sheet's backdrop closes it; a tap inside its card does not.
    ui.settings_open.set(true);
    settle().await;
    root.query_selector(r#"[data-role="settings"] .sheet-card"#)
        .unwrap()
        .unwrap()
        .unchecked_into::<HtmlElement>()
        .click();
    settle().await;
    assert!(
        !hidden(&role(&root, "settings")),
        "a tap inside the card keeps it"
    );
    role(&root, "settings")
        .unchecked_into::<HtmlElement>()
        .click();
    settle().await;
    assert!(hidden(&role(&root, "settings")), "the backdrop closes it");
}

fn body_attr(name: &str) -> Option<String> {
    web_sys::window()
        .unwrap()
        .document()
        .unwrap()
        .body()
        .unwrap()
        .get_attribute(name)
}

#[wasm_bindgen_test]
async fn the_connection_bar_drives_the_mic_hint_and_the_media_session() {
    let (root, ui) = mount();
    let phone = Phone::new(ui, PhoneRefs::new());
    phone.set_conn(Conn::Connected, "");
    settle().await;
    assert_eq!(phone.conn(), Conn::Connected);
    assert_eq!(
        attr(&role(&root, "conn"), "data-state").as_deref(),
        Some("connected")
    );
    assert_eq!(text(&role(&root, "conn-text")), "Pripojené");
    // The OS is told the intercom plays (Chrome has a Media Session).
    assert_eq!(body_attr("data-media-session").as_deref(), Some("playing"));
    phone.set_conn(Conn::Reconnecting, "zvuk sa zastavil…");
    settle().await;
    assert_eq!(text(&role(&root, "conn-detail")), "zvuk sa zastavil…");
    assert_eq!(body_attr("data-media-session").as_deref(), Some("paused"));
    assert_eq!(
        body_attr("data-wake-lock").as_deref(),
        Some("off"),
        "a lost session never keeps the phone awake"
    );
    assert!(
        hidden(&role(&root, "conn-lost")),
        "the red layer only after 8 s"
    );
    // The incoming meter of a page without a session: silence, waiting for the room audio.
    assert_eq!(text(&role(&root, "meter-in-state")), "ticho");
}
