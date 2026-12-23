//! The intercom hub's web UI (intercom#48): one Leptos CSR app for the hub's pages.
//!
//! The hub writes the page's name and its own version into the shell's `<body>` (`data-page`,
//! `data-version`, see `hub/src/ui_assets.rs`); [`start`] mounts the page that names: the cutters'
//! level mixer (`levels`, the loopback control listener `:8791`, phase A) or the cameramen's phone
//! PWA (`phone`, the phone listener `:8790`, phase B: the port of the old `web/app.js`).
//!
//! - [`logic`]: plain Rust (formats, the meter, the status line, a strip's send state machine),
//!   tested on the host with `cargo test`.
//! - [`levels`]: the mixer's components and their wiring to `fetch` (`net`), tested in a browser
//!   with `wasm-bindgen-test` and end to end by `tests/e2e/levels.spec.js`.
//! - [`phone_logic`]: the phone page's plain logic (texts, backoff, meters, the watchdog's
//!   decisions), tested on the host.
//! - [`phone_away`]: the phone page's away episode (why it was gone, sent with a reconnect's
//!   offer, intercom#36), tested on the host.
//! - [`usage_logic`] + [`usage`]: the per-control usage log (intercom#75): one generic capture
//!   listener per page, batches to the hub's `/api/ui-usage`; the rules tested on the host, the
//!   "every control has a name" check in a browser (`ui/tests/it/usage_dom_75.rs`).
//! - [`phone`]: the phone page (WebRTC session, WebAudio meters, picture, wake lock), tested with
//!   `wasm-bindgen-test` and end to end by `tests/e2e/phone.spec.js`, `webrtc*.spec.js`,
//!   `ice.spec.js` and `picture-sw*.spec.js`.

pub mod access;
mod js;
pub mod levels;
pub mod logic;
mod net;
pub mod phone;
pub mod phone_away;
pub mod phone_logic;
pub mod usage;
pub mod usage_logic;

use leptos::prelude::*;
use wasm_bindgen::prelude::wasm_bindgen;

/// The pages the hub serves from this app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// The cutters' level mixer (intercom#34/#38).
    Levels,
    /// The cameramen's phone PWA (issue 1345 M3b, intercom#48 phase B).
    Phone,
}

impl Page {
    /// The page a shell's `data-page` names; `None` for anything else.
    pub fn from_attr(value: &str) -> Option<Page> {
        match value {
            "levels" => Some(Page::Levels),
            "phone" => Some(Page::Phone),
            _ => None,
        }
    }
}

/// The shell's `<body>` attribute, when there is a document.
fn body_attr(name: &str) -> Option<String> {
    web_sys::window()?.document()?.body()?.get_attribute(name)
}

/// The WASM entry point. A document without `data-page` (the `wasm-bindgen-test` runner) mounts
/// nothing; the tests mount their own components.
#[wasm_bindgen(start)]
pub fn start() {
    let Some(page) = body_attr("data-page") else {
        return;
    };
    console_error_panic_hook::set_once();
    let version = body_attr("data-version").unwrap_or_default();
    let usage_page = match Page::from_attr(&page) {
        Some(Page::Levels) => Some("levels"),
        Some(Page::Phone) => Some("phone"),
        None => None,
    };
    leptos::mount::mount_to_body(move || view! { <App page=page version=version /> });
    // intercom#75: every control's use, recorded generically (never in the wasm tests, which mount
    // their components without a shell).
    if let Some(p) = usage_page {
        usage::install(p);
    }
}

/// The root: the page the shell names.
#[component]
pub fn App(page: String, version: String) -> impl IntoView {
    match Page::from_attr(&page) {
        Some(Page::Levels) => view! { <levels::LevelsPage version=version /> }.into_any(),
        Some(Page::Phone) => view! { <phone::PhonePage version=version /> }.into_any(),
        None => view! {
            <p class="status" data-role="status" data-state="bad">
                "Neznáma stránka"
            </p>
        }
        .into_any(),
    }
}
