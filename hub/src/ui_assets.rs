//! The Leptos web UI (`ui/`, intercom#48), embedded at build time by `hub/build.rs` from
//! `ui/dist` (Trunk's output): the shell `index.html`, the script, the WASM module, the stylesheet.
//!
//! One app serves every page: the hub writes the page's name and its own version into the shell's
//! `<body>` (`data-page`, `data-version`) and the page's own head (`ui/head/<page>.html`: viewport,
//! title, stylesheet, icons, the phone's PWA manifest) into its `<head>`; the root component
//! mounts that page. The control listener (`levels_http`) serves page `levels` (phase A), the phone
//! listener (`http::router`) page `phone` (phase B, the old `web/app.js`).

use axum::{
    http::header,
    response::{Html, IntoResponse},
    routing::get,
    Router,
};

/// One embedded UI file.
#[derive(Debug)]
pub struct UiFile {
    /// The URL path (`/levels.css`).
    pub route: &'static str,
    pub content_type: &'static str,
    pub bytes: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/ui_files.rs"));

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The page names the shell takes (`ui/src/lib.rs` `Page::from_attr`).
pub const PAGE_LEVELS: &str = "levels";
pub const PAGE_PHONE: &str = "phone";

/// The shell's head placeholder (`ui/index.html`, `hub/build_ui.rs` `SHELL_PLACEHOLDERS`).
const HEAD_PLACEHOLDER: &str = "<!--{{HEAD}}-->";

/// Each page's own head, from `ui/head/` (not Trunk inputs: the hub fills them into the shell).
const HEAD_LEVELS: &str = include_str!("../../ui/head/levels.html");
const HEAD_PHONE: &str = include_str!("../../ui/head/phone.html");

/// The head of `page` (an unknown page gets none: the app then shows "Neznáma stránka").
pub fn page_head(page: &str) -> &'static str {
    match page {
        PAGE_LEVELS => HEAD_LEVELS.trim_end(),
        PAGE_PHONE => HEAD_PHONE.trim_end(),
        _ => "",
    }
}

/// Every embedded file but the shell, by its route.
pub fn ui_file(route: &str) -> Option<&'static UiFile> {
    UI_FILES
        .iter()
        .find(|f| f.route == route && f.route != "/index.html")
}

/// Every embedded file (the shell included).
pub fn ui_files() -> &'static [UiFile] {
    UI_FILES
}

/// The shell for `page`: its head, its name and the hub's version.
pub fn ui_shell(page: &str) -> String {
    let shell = UI_FILES
        .iter()
        .find(|f| f.route == "/index.html")
        .expect("build.rs refuses a dist without index.html");
    String::from_utf8_lossy(shell.bytes)
        .replace(HEAD_PLACEHOLDER, page_head(page))
        .replace("{{PAGE}}", page)
        .replace("{{VERSION}}", VERSION)
}

/// `page` at `/` plus every UI file at its own route, all `no-store` (fixed names, so a new hub
/// must never meet a cached script of the old one).
pub fn ui_routes<S: Clone + Send + Sync + 'static>(page: &'static str) -> Router<S> {
    let mut router = Router::new().route(
        "/",
        get(move || async move {
            tracing::debug!(page, "ui: shell served");
            ([(header::CACHE_CONTROL, "no-store")], Html(ui_shell(page)))
        }),
    );
    for f in UI_FILES.iter().filter(|f| f.route != "/index.html") {
        router = router.route(
            f.route,
            get(move || async move {
                (
                    [
                        (header::CONTENT_TYPE, f.content_type),
                        (header::CACHE_CONTROL, "no-store"),
                    ],
                    f.bytes,
                )
                    .into_response()
            }),
        );
    }
    router
}
