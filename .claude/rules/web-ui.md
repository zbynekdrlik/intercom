---
paths:
  - "ui/**"
  - "web/**"
  - "tests/e2e/stub_hub.py"
  - "hub/build.rs"
  - "hub/build_ui.rs"
  - "hub/src/ui_assets.rs"
  - "hub/tests/it/ui_embed_48.rs"
---

# The web UI on the house stack: Leptos CSR -> WASM, Trunk, served by the hub (intercom#48)

The house stack's Web UI row (owner 21.11.2026, `~/.claude/rules/house-stack.md`). Design: #48
comment "Design (21.11.2026)": one Leptos CSR crate for both pages, phase A the cutters' level
mixer (DONE, 1.9.34), phase B the phone PWA (DONE, 1.9.44: the port of `web/app.js` +
`web/index.html` + `web/style.css`, all three deleted). `web/` keeps only the PWA's own files the
phone router serves itself: `sw.js` (plain JS, a service worker cannot be WASM; its bytes are
untouched by the port), `manifest.webmanifest`, the icons + `gen-icons.py`, `favicon.svg`.

## Shape

- **`ui/` = crate `intercom-ui`, its own workspace** (root `exclude = ["tray", "ui"]`, its own
  `Cargo.lock`, version `0.0.0`). Why not a root member: the coverage gate (`cargo llvm-cov
  --workspace`) would count browser-only component code it never runs, and the Leptos tree would
  enter the hub's lockfile. The page shows the HUB's version, so a release bump never touches ui/.
- Versions: `leptos = 0.8.23` (`csr`), Trunk 0.22.2 (CI; dev1's `/opt/rust/cargo/bin/trunk` is
  0.22.1, fine), `wasm-bindgen = "=0.2.130"` pinned EXACTLY: Trunk's CLI and
  `wasm-bindgen-test-runner` must equal it (CI checks the CLI against `ui/Cargo.lock`).
- **One app, the page from the shell.** `ui/index.html`'s `<body data-page="{{PAGE}}"
  data-version="{{VERSION}}">`; the hub fills both (`ui_assets::ui_shell(page)`), `lib.rs`
  `start()` mounts `App`, which maps `data-page` (`Page::from_attr`: `levels`, `phone`; anything
  else shows "Neznáma stránka"). A document WITHOUT `data-page` mounts nothing: the
  `wasm-bindgen-test` page runs the `#[wasm_bindgen(start)]` too.
- **Each page's head is the hub's to fill (phase B).** The shell has a third placeholder,
  `<!--{{HEAD}}-->` (`build_ui::SHELL_PLACEHOLDERS`); `ui_assets::ui_shell(page)` puts
  `ui/head/<page>.html` there (`include_str!`, not a Trunk input): viewport, title, the page's
  stylesheet, icons; the phone's adds the PWA manifest, theme-color and apple-touch-icon. Both
  stylesheets are Trunk `copy-file`s, never `rel="css"` (that links them into the shell for every
  page): `levels.css` and `phone.css` share class names (`.meter`, `body`), and the loopback levels
  page must not link a manifest it has no route for (a 404 = a console line).
- Modules: `logic.rs` (plain Rust, no DOM: API bodies, JS-exact number formats, meter, status, a
  strip's send state machine), `levels.rs` (components `LevelsPage` / `LevelsBoard` / `StripView`
  / `Meter`, the `Mixer` page state, `reduce` = one strip event on its state + signals),
  `net.rs` (`fetch` via web-sys: status + text, `Err` when nothing answered; never a console line).
- **The phone page (phase B)**: `phone_logic.rs` (plain Rust: every constant, Slovak text, the
  backoff, the countdown, the meter math, `usable_ice_servers`, the offer body, the media
  watchdog's and the resume probe's decisions), `phone/` (`mod.rs`: `Phone` = the old script's
  globals in `RefCell`s + the `PhoneUi` signals, the session, the watchdogs, `boot`; `audio.rs`:
  meters, room audio + autoplay unlock, the alarm, the mic; `picture.rs`: the call's `<video>`, fullscreen,
  the iPhone's own player (`phone-picture.md`); `system.rs`: wake lock, Media Session, lost layer, hub poll,
  version, name, coming back, the load-time listeners / timers, the E2E hooks; `view.rs`:
  `PhonePage` / `PhoneView`, the old `index.html` body one for one), `js.rs` (`Reflect` helpers).
  The behaviour, the `data-role` hooks, ids, classes, texts and timings are `web/app.js`'s
  (deleted); the Playwright specs ran UNCHANGED against it.
- **The usage log (intercom#75):** `usage_logic.rs` (pure) + `usage.rs` (one capture listener per
  page, installed by `start()`): every control's use is recorded by its `data-role`, so EVERY new
  control needs a `data-role` (or sits inside one); `ui/tests/it/usage_dom_75.rs` fails otherwise.
  `.claude/rules/ui-usage.md`.
- Trunk: `filehash = false` (fixed names `/intercom-ui.js`, `/intercom-ui_bg.wasm`,
  `/levels.css`; the hub serves every UI file `no-store`, so a new hub never meets a cached old
  script), `data-wasm-opt="0"` (no binaryen download; `opt-level = "z"` + LTO + `strip`: ~0.56 MB wasm for both pages),
  `data-integrity="none"` on the rust link and `pattern_preload` = modulepreload of the JS only:
  Trunk's default WASM preload makes WebKit warn in the console (fohmixer's fix).
- **A WASM trap kills the module, so its recovery is plain script in `ui/head/levels.html`
  (intercom#111):** an uncaught `WebAssembly.RuntimeError` (a Rust panic too) reloads the level page,
  for at most 3 traps in 60 s (counted in `history.state`: WebKit can lose the session storage), after it told the hub (`POST /api/page-trap`, a WARN in its log).
  A reload that fails is tried again every 3 s. At the fourth trap the page stops and shows its own button (not in the usage log, whose listener died with the module): closing the tray's window only hides it. Not on the phone page: a reload there drops the audio until the next tap.

## Embedding (`hub/build.rs` + `hub/build_ui.rs`)

- `build.rs` embeds every file of `ui/dist` with `include_bytes!` (generated `UI_FILES` in
  `$OUT_DIR/ui_files.rs`, included by `hub/src/ui_assets.rs`). It PANICS (the build fails) when
  `dist` is missing, has no `index.html` with both placeholders, no `.wasm`, no `.js`, or a file of
  an unknown type; dotfiles (`.trunk-lock`) are skipped. `rerun-if-changed` on the dist dir and
  every file: a new `trunk build` re-embeds.
- **A stale dist fails too** (review of phase A): `build_ui::check_fresh` lists the page's sources
  (`ui/src/**`, `ui/index.html`, `ui/*.css`, `ui/Cargo.toml`, `ui/Trunk.toml`; not the tests, not
  `ui/Cargo.lock`), emits `rerun-if-changed` for each, and refuses the build when one is newer than
  `ui/dist/index.html` (Trunk writes it last), naming the file and the trunk command. Without it an
  edit to `ui/src` followed by a plain hub build embedded the OLD page silently. On CI the checkout
  stamps every source before the job's `trunk build`, so it never trips there.
- **A dist file on a hub route fails too**: `HUB_ROUTES` (`/`, `/favicon.svg`, the phone router's
  `/manifest.webmanifest`, `/sw.js`, the icons, `/ws`) and
  the `/api/` prefix are the two routers' own handlers; a UI file there would be a duplicate axum
  route, which panics at start. Keep `HUB_ROUTES` in step with `levels_http::control_router` AND
  `http::router` (which starts from `ui_routes(PAGE_PHONE)` since phase B).
- So EVERY hub build needs `cd ui && trunk build --release` first: locally, in CI's `rust` and
  `coverage` jobs (`.claude/rules/release-ci.md`). `release.yml` refuses a hub binary without the
  shell (`grep -aF 'data-page="{{PAGE}}"'`).
- `ui_assets::ui_routes(page)`: `/` = the shell for that page, every other file at its route.
  `levels_http::control_router` merges it under the loopback Host guard; `http::router` (the
  phone listener `:8790`) starts from it for page `phone` (`http::rendered_index()` = its shell).
- **The stub hub serves the same build** (`tests/e2e/stub_hub.py`, the `phone` project's ICE
  specs): `ui/dist` + `ui/head/phone.html` filled like `ui_shell("phone")`, the PWA files
  from `web/`. It refuses to start without `ui/dist`; CI's rust job uploads its `ui/dist` as the
  `intercom-ui-dist` artifact and `web-e2e` downloads it next to the hub binary.

## Tests (the three tiers)

- Host logic: `cd ui && cargo test` (`ui/tests/it/logic_48.rs`, `ui/tests/it/phone_logic_48.rs`).
- Components: `wasm-bindgen-test` in headless Chrome (`ui/tests/it/levels_dom_48.rs`, `cfg(wasm32)`):
  the board's hooks, the mute toggle, the throttled send, the range's value, the root's page pick;
  `ui/tests/it/phone_dom_48.rs`: every hook of the phone page in its start state, the view following
  its signals, the layers closing from the view, the bar driving the mic hint + Media Session.
  Local on dev1: the 0.2.130 `wasm-bindgen-test-runner` from the wasm-bindgen release tarball and a
  chromedriver matching `google-chrome --version` (Chrome for Testing zip) in the scratchpad, then
  `CHROMEDRIVER=<it> CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner cargo test
  --target wasm32-unknown-unknown` with the runner on `PATH`. CI uses the runner image's
  `$CHROMEWEBDRIVER`. Put the 0.2.130 runner FIRST on `PATH`: `/opt/rust/cargo/bin` has a 0.2.117
  one, which refuses the crate's wasm ("schema version: 0.2.130 ... 0.2.117", intercom#53).
- E2E: Playwright `levels` + `levels-webkit` on the real hub (`.claude/rules/strih-intercom-levels.md`);
  the phone page: `webrtc` (phone, webrtc, webrtc-turn, picture on the real hub), `phone` (ice.spec.js on the
  stub), `iphone-webkit` (picture.spec.js on the real hub).
- Embedding: `hub/tests/it/ui_embed_48.rs` (the refusals on scratch dirs, the generated source, the
  embedded files = `ui/dist` byte for byte, the shell), `levels_34.rs` (the served routes).

## Gotchas

- **A range's `min` / `max` before its value.** `prop:value` sets the value at once, clamped to the
  range the element has THEN (default 0..100: -3 would read 0). Keep `min`/`max` before
  `prop:value` in the `view!`; pinned by the wasm test (`slider.value() == "-3"`).
- **The page writes numbers the way JavaScript did**: `data-db` = `String(n)` (`-0` -> `0`,
  `-3` not `-3.0`), the dB line = `Math.round` (halves up) + `toFixed(1)` (`-0.0` -> `0.0`).
  `logic::js_num` / `js_round` / `fmt_db`; the E2E compares the attribute strings.
- Leptos 0.8 applies a signal change to the DOM asynchronously: a wasm test awaits
  `leptos::task::tick()` (twice) after a `set` or a dispatched event before reading the DOM.
- The range's position is its own `pos` signal (set at build and from the hub's values), never the
  shown `db`: a drag moves the range itself and must not be written back while it runs.

## Gotchas of the phone port (phase B)

- **The specs patch the browser at run time; look APIs up when used.** They replace
  `window.AudioContext`, `window.RTCPeerConnection` and `window.fetch` (quiet-phone.js), delete
  `Element.prototype.requestFullscreen`, add `webkitEnterFullscreen`, define `navigator.wakeLock`
  and `document.visibilityState`, wrap `getUserMedia` and `pc.getStats`, and shift `Date.now`.
  wasm-bindgen's glue resolves a global or a method at CALL time, so typed web-sys calls see the
  patches; optional / missing APIs go through `js::get` / `js::call` (`Reflect`), never a cached
  binding. Clocks are `js_sys::Date::now()` (the freeze spec shifts it), the meters'
  `performance.now()`.
- **`fetch(url, init)` with a plain `init` object** (`system::fetch_text`), never a `Request`:
  quiet-phone.js reads `init.method` / `init.body` to hold the offer. web-sys `RequestInit` has no
  `keepalive`, so the DELETE's `init` is built with `Reflect` too.
- **Every fire-and-forget promise gets `js::ignore` (`.catch(() => {})`)**: a rejected promise
  nobody awaits is an "Uncaught (in promise)" console line (the specs' clean-console gate).
- **The E2E hooks keep the old global names** (`system::install_hooks`): `currentPc()`,
  `scheduleReconnect()` and getters `nativePc`, `nativeCanvas` on `window`, the classic script's
  top-level bindings the specs read in `page.evaluate`. Renaming them changes the specs.
- **A `RefCell` borrow never spans a JS call that can call back**: the fake wake lock's
  `release()` fires its listener synchronously, a teardown runs inside a PeerConnection handler.
  Take the value out, drop the borrow, then call. A torn-down session's handlers are unset
  (`set_on*(None)`) and dropped at the NEXT session's start, never inside their own call.
- **Sheets show through a signal, so focus waits a frame**: `open_name_sheet` focuses the input in
  `request_animation_frame` (the `hidden` attribute goes on the next render).
- **The `view!` macro knows no `playsinline` on `<audio>`**: `view::remote_audio` builds it with
  `html::audio().attr("playsinline", "")`. A `<video>`'s `muted` ATTRIBUTE does not set the
  property on a created element: `prop:muted=true` too.
- **Size: `strip = true` in `ui/Cargo.toml`'s release profile.** Without it the WASM's `name`
  section (every function's name: Leptos' long generic types) was 2.97 of 3.5 MB once the phone
  page came in; the code itself is ~0.5 MB. Stripped: ~0.56 MB (gzip ~190 kB) for both pages,
  served `no-store`, downloaded on each page open, never on a reconnect (the page never reloads
  itself). The old phone page was ~60 kB of JS + CSS. Check a new page's weight with the section
  sizes of `ui/dist/intercom-ui_bg.wasm`, not only the file size.
