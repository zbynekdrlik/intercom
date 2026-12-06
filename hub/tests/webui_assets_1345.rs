//! The hub embeds + serves the Interkom phone PWA (issue 1345 M3b). The M1 `/` plain-text index is
//! replaced by the installable PWA index; the hub gains the static asset routes
//! (`/manifest.webmanifest`, `/sw.js`, the icons, the favicon; the vendored `/janus.js` went with
//! Janus in 1.9.43) while keeping `/api/version` / `/api/state` / `/ws` byte-identical. Since
//! intercom#48 phase B the page itself is the Leptos UI (`ui/`, page `phone`): `/` is its shell with
//! the phone's head, `/intercom-ui.js`, `/intercom-ui_bg.wasm` and `/phone.css` its files (the old
//! `/app.js` and `/style.css` are gone).
//!
//! These unit tests pin the embedded asset payloads + their Content-Types WITHOUT standing up an
//! HTTP server — the same pure-`*_asset()` model bkshading uses (`service/tests/service.rs`) — so a
//! regression in the served bytes fails at CI, not on a phone at the venue.

use intercom_hub::http;

#[test]
fn pwa_manifest_is_installable_standalone() {
    let m = http::manifest_asset();
    let v: serde_json::Value = serde_json::from_str(m).expect("manifest is valid JSON");
    assert_eq!(v["display"], "standalone");
    assert_eq!(v["start_url"], "/");
    assert_eq!(v["scope"], "/");
    let icons = v["icons"].as_array().expect("icons array");
    let srcs: Vec<&str> = icons.iter().filter_map(|i| i["src"].as_str()).collect();
    assert!(srcs.contains(&"/icon-192.png"), "192 icon listed");
    assert!(srcs.contains(&"/icon-512.png"), "512 icon listed");
    assert!(
        icons.iter().any(|i| i["purpose"]
            .as_str()
            .is_some_and(|p| p.contains("maskable"))),
        "a maskable icon entry is present"
    );
    assert_eq!(http::MANIFEST_CONTENT_TYPE, "application/manifest+json");
}

#[test]
fn pwa_service_worker_is_passthrough_no_cache() {
    let sw = http::sw_js_asset();
    assert!(
        !sw.contains("caches"),
        "sw.js must not use the Cache Storage API"
    );
    assert!(
        sw.contains("fetch(event.request)"),
        "sw.js is a pure passthrough"
    );
    assert_eq!(http::SW_JS_CONTENT_TYPE, "text/javascript; charset=utf-8");
}

#[test]
fn pwa_icons_are_png_and_favicon_is_svg() {
    assert!(
        http::icon_192_asset().starts_with(b"\x89PNG\r\n\x1a\n"),
        "icon-192 is a PNG"
    );
    assert!(
        http::icon_512_asset().starts_with(b"\x89PNG\r\n\x1a\n"),
        "icon-512 is a PNG"
    );
    assert!(
        http::favicon_svg_asset().contains("<svg"),
        "favicon is an SVG"
    );
    assert_eq!(http::PNG_CONTENT_TYPE, "image/png");
    assert_eq!(http::SVG_CONTENT_TYPE, "image/svg+xml");
}

#[test]
fn index_is_the_pwa_and_injects_the_version() {
    let html = http::rendered_index();
    // The placeholders must be substituted (version-on-dashboard reads it straight from the DOM).
    for p in ["{{VERSION}}", "{{PAGE}}", "{{HEAD}}"] {
        assert!(!html.contains(p), "{p} is substituted");
    }
    assert!(
        html.contains(&format!("data-version=\"{}\"", http::pkg_version())),
        "the shell carries the hub's version"
    );
    // intercom#48 phase B: the Leptos shell for the phone page, with the phone's own head.
    assert!(
        html.contains("data-page=\"phone\""),
        "the shell names the phone page"
    );
    assert!(
        html.contains("rel=\"manifest\"") && html.contains("/manifest.webmanifest"),
        "the PWA index links the manifest"
    );
    assert!(html.contains("/icon-192.png"), "the PWA icon is linked");
    assert!(
        html.contains("name=\"theme-color\""),
        "the theme colour is set"
    );
    assert!(
        html.contains("href=\"/phone.css\""),
        "the phone's stylesheet, never the levels page's"
    );
    assert!(
        !html.contains("/levels.css"),
        "the levels page's rules stay off the phone"
    );
    assert!(
        html.contains("/intercom-ui.js") && html.contains("/intercom-ui_bg.wasm"),
        "the page is the Leptos app"
    );
    assert!(
        html.contains("<title>Interkom — telefón kameramana</title>"),
        "the phone page's title"
    );
    assert!(
        html.contains("viewport-fit=cover")
            && !html.contains("user-scalable=no")
            && !html.contains("maximum-scale=1"),
        "pinch-zoom stays allowed"
    );
    assert!(
        !html.to_lowercase().contains("janus"),
        "nothing of the removed Janus path is loaded"
    );
}

#[test]
fn the_phone_page_files_are_the_leptos_ui_and_the_old_script_is_gone() {
    use intercom_hub::ui_assets::{page_head, ui_file, PAGE_LEVELS, PAGE_PHONE};
    let css = ui_file("/phone.css").expect("the phone stylesheet is embedded");
    assert_eq!(css.content_type, "text/css; charset=utf-8");
    assert!(
        String::from_utf8_lossy(css.bytes).contains(".picture-wrap.is-max"),
        "the old stylesheet's maximised picture overlay"
    );
    assert_eq!(
        ui_file("/intercom-ui.js").map(|f| f.content_type),
        Some("text/javascript; charset=utf-8")
    );
    assert!(ui_file("/app.js").is_none(), "web/app.js is gone");
    assert!(
        ui_file("/style.css").is_none(),
        "web/style.css moved to ui/"
    );
    // The levels page (loopback, no manifest route there) never links the phone's PWA files.
    let levels = page_head(PAGE_LEVELS);
    assert!(levels.contains("/levels.css") && !levels.contains("manifest"));
    assert!(page_head(PAGE_PHONE).contains("/manifest.webmanifest"));
    assert_eq!(page_head("nope"), "", "an unknown page gets no head");
}

#[test]
fn hub_version_const_is_populated() {
    // The version-on-dashboard surface (`/api/version` + the DOM) reads this const; the M1
    // observability API (`/api/version`, `/api/state`, `/ws`) is otherwise exercised by the M1
    // tests in `http.rs` and remains declared in `router()` alongside the new PWA routes.
    assert!(
        !http::pkg_version().is_empty(),
        "the hub version const is populated"
    );
}
