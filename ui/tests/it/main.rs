//! Every integration test of the web UI, linked into ONE program per target (intercom#104): Cargo
//! builds one program per file directly in `tests/`. A new test file goes here with its `mod` line;
//! without it the file is never compiled (`every_test_file_is_in_the_program` below).
//!
//! The `*_dom_*` files run in a real browser (wasm32, `wasm-bindgen-test`) and share ONE page: each
//! test mounts into its own container and never asserts on the whole document.

mod headset_53;
mod logic_48;
mod mic_80;
mod phone_away_36;
mod phone_logic_48;
mod pip_36;
mod usage_75;

#[cfg(target_arch = "wasm32")]
mod headset_dom_53;
#[cfg(target_arch = "wasm32")]
mod levels_dom_48;
#[cfg(target_arch = "wasm32")]
mod mic_dom_80;
#[cfg(target_arch = "wasm32")]
mod phone_dom_48;
#[cfg(target_arch = "wasm32")]
mod usage_dom_75;

// Allowed once per program, so here and not in the browser files.
#[cfg(target_arch = "wasm32")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

/// A file without its `mod` line would drop out of the run with every check still green.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn every_test_file_is_in_the_program() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it");
    let main = include_str!("main.rs");
    let missing: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter_map(|f| f.strip_suffix(".rs").map(str::to_string))
        .filter(|m| m != "main" && !main.lines().any(|l| l == format!("mod {m};")))
        .collect();
    assert!(missing.is_empty(), "no `mod` line in main.rs: {missing:?}");
}
