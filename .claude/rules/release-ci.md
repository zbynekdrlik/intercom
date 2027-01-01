---
paths:
  - ".github/workflows/**"
  - "Cargo.toml"
  - "Cargo.lock"
  - "hub/tests/it/hub_unit_provisioning_1345.rs"
  - "hub/tests/it/main.rs"
  - "ui/tests/it/main.rs"
  - "tests/e2e/**"
  - "ui/Cargo.toml"
  - "hub/build.rs"
---

# CI and the release camera-box pins (intercom#1)

## The contract

- `[workspace.package] version` is the one version. The first dev commit after every merge bumps
  it; CI's `version-check` fails on dev unless it is plain `X.Y.Z` strictly above main's.
- A main run: all gates -> `release-tag` pushes `vX.Y.Z` (refuses a tag already on another commit)
  -> `release.yml` (workflow_call only) publishes `intercom-hub-linux-amd64.tar.gz` + `.sha256`
  with the binary that run built. Flat members, exactly: `intercom-hub` (0755),
  `intercom-hub.service`, the four `intercom.*.toml`, `intercom-tray` (0755, intercom#34),
  `intercom-picture` (0755) and `intercom-picture.service` (intercom#103). A new
  TOML must be added to the shipped list in `release.yml` (the release fails when the repo's TOMLs
  differ from it).
- The third, `intercom-phone-linux-amd64.tar.gz` + `.sha256` (intercom#121): one program, for stream-snv.
- The second package, `intercom-cambox-linux-amd64.tar.gz` + `.sha256` (intercom#55): the `rust` job
  builds and packages it on EVERY push (`scripts/package_cambox.sh`) as the workflow artifact
  `intercom-cambox-linux-amd64` (30 days), so camera-box can test a dev build. `release.yml`
  publishes the package its own main run built, after it checked its sha256, members and
  `--version` (version AND commit). See `cambox-service.md`.
- Neither binary is built in a container: the `ubuntu-24.04` runner (glibc 2.39) builds both.
- Published assets never change: all six present = left alone, some = fail, none = publish
  (`overwrite_files: false` as a backstop). Only gh's literal `release not found` means "no
  release"; any other gh error fails the step.
- CI pins rustc (`toolchain:` on `dtolnay/rust-toolchain`, SHA-pinned) and the coverage gate
  (`--fail-under-lines 67`, measured 69.48 % on 2026-11-01; ratchet up only).
- **`tray/` is its own Cargo workspace** (root `exclude = ["tray"]`, its own `Cargo.lock`): its GTK
  tree (proc-macro-crate, system-deps) pins `toml_datetime =0.6.3`, which in one lockfile pulled
  the hub's `toml` from 0.8.23 down to 0.8.2. Every bump changes three files: the root
  `Cargo.toml`, `tray/Cargo.toml` and the `intercom-tray` entry in `tray/Cargo.lock` (the tray job
  builds `--locked`); its test `the_tray_version_equals_the_workspace_version` and the release both
  check the two versions match. The
  CI `tray` job (GTK + AppIndicator + WebKitGTK 4.1 -dev packages, fmt / clippy / test / 80 %
  library coverage, release build) is a `release-tag` need. The tray links `libwebkit2gtk-4.1.so.0`
  since intercom#39, so `release.yml` installs the runtime `libwebkit2gtk-4.1-0` before it runs
  `intercom-tray --version`.

- **`ui/` (the Leptos web UI, intercom#48) is its own workspace too** (root `exclude`, its own
  `Cargo.lock`, version `0.0.0`: the page shows the HUB's version, so a bump never touches it).
  `hub/build.rs` embeds `ui/dist` and FAILS without it, so every job that builds the hub (`rust`,
  `coverage`) installs the wasm32 target + `trunk@0.22.2,wasm-bindgen@0.2.130` (taiki-e) and runs
  `trunk build --release --locked` in `ui/` first. The `ui` job (a `release-tag` need): fmt, clippy
  wasm32 + host, `cargo test` (host logic), `wasm-bindgen-test` in headless Chrome (the runner's
  `$CHROMEWEBDRIVER/chromedriver`), `trunk build`, and a check that the wasm-bindgen CLI equals
  `ui/Cargo.lock`'s (the crate pins `wasm-bindgen = "=0.2.130"`: bump the pin and both ci.yml
  lines together). `web-e2e` gets the UI inside the rust job's hub artifact; `release.yml` builds
  nothing and refuses a binary without the embedded shell (`data-page="{{PAGE}}"`).

## Gotchas

- A called workflow sees the CALLER's `github` context (`event_name` push, `ref` main). Tell the
  paths apart with `github.ref_type`, never `github.event_name == 'workflow_call'`.
- No `rust-toolchain.toml`: dev1's shared toolchain in `/opt/rust` is read-only, rustup cannot
  install a named channel there, and every local cargo call fails.
- `gh run view --log` / `--job --log` fail on dev1 (`/tmp/gh-cli-cache` permission denied, another
  account owns it). Read a job log with `gh api repos/zbynekdrlik/intercom/actions/jobs/<id>/logs`.
- `grep -q` at the end of a pipe under `pipefail` can SIGPIPE the writer (rc 141): grep a file or a
  here-string instead.
- Check a release by downloading it: `sha256sum -c`, `tar -tvzf`, `--version`, `--check-config` on
  every shipped TOML, and a probe crate with the camera-box pin line
  (`intercom-vban = { git = "...", tag = "vX.Y.Z" }`).

## Local test notes (dev1)

- **CI's E2E job runs in `mcr.microsoft.com/playwright:v<version>-noble`** (18.11.2026): the image
  tag must equal `@playwright/test` in `tests/e2e/package-lock.json`, so bump both together. The old
  `playwright install --with-deps` pulled ~120 MB from the Ubuntu mirror every run and timed the job
  out twice when the mirror served ~110 kB/s.
  A container job's `run:` steps default to `sh -e` (dash: `set -o pipefail` fails, exit 2), so
  the job sets `defaults.run.shell: bash` (`bash -eo pipefail`).
- Every local hub build needs `ui/dist` first: `cd ui && trunk build --release` (intercom#48).
- **The design-before-commit hook reads `#N` out of the WHOLE Bash command** (intercom#75): a
  heredoc or `-m` text in the same call that names another number (a PR, a songplayer issue)
  makes it demand a design comment on THAT number. Write commit messages, log lines and comment
  bodies with the Write tool and pass them with `git commit -F` / `gh ... -F`. A blocked call ran
  NOTHING (the heredoc's file was never written either).
- E2E from a lane worktree (no `node_modules` there, intercom#36): skip `npm ci` and borrow the
  main checkout's: a script FILE that `cd`s into the worktree's `tests/e2e` and runs
  `NODE_PATH=<main>/tests/e2e/node_modules PLAYWRIGHT_BROWSERS_PATH=/opt/ms-playwright
  INTERCOM_HUB_BIN=<worktree>/target/release/intercom-hub INTERKOM_E2E_PORT=18850 node
  <main>/tests/e2e/node_modules/@playwright/test/cli.js test --project=levels` (1.58.0's
  browsers are in `/opt/ms-playwright`).
- E2E: `cd tests/e2e && npm ci && INTERKOM_E2E_PORT=18792 npx playwright test`. Port 8792 is held
  by another account. Since 1.58.0 (intercom#111) every project runs on dev1 with CI's own browsers
  (`chromium-1208`, `webkit-2248` in `/opt/ms-playwright`); only `webrtc-turn` needs CI's `turnserver`.
  The WebKit of 1.49.1 (2104) crashed at random on CI (a WASM trap, a crashed page).
  Every WebKit project needs `launchOptions: keepErrno.launchOptions` (intercom#151): without it a
  page with WebRTC dies at random (`optional:479 ... RTCIceCandidateFields`), a newer Playwright too.
- A failed E2E test on CI leaves its trace and screenshot in the run's `e2e-failure` artifact: read it
  with `npx playwright show-trace` before any rerun.
- Since intercom#34 the E2E run also starts the REAL hub (`start-levels-hub.js`, the `levels`
  project): build `cargo build --release -p intercom-hub` first, or set `INTERCOM_HUB_BIN`, also for
  a `--project=phone` run (Playwright starts every webServer). On CI the `web-e2e` job `needs: rust`
  and downloads its `intercom-hub-linux-amd64` artifact (chmod 0755). It uses the base port + 1..3.
- Since intercom#42 the `webrtc` project starts the REAL hub too, from the spec itself
  (`webrtc-hub.js`, `adapter = "webrtc"`), on the base port + 4..6 (HTTP, VBAN, WebRTC UDP); the
  same binary, nothing extra to wire on CI. Since 1.9.43 (Janus removed) `phone.spec.js` runs
  there too (the phone UX on the real hub); the `phone` project keeps only the stub-hub specs
  (`ice`), whose audio `quiet-phone.js` holds. A spec on that hub closes each page
  with `runBeforeUnload: true` and waits for `webrtc.phones` to empty: Playwright's plain close
  fires no pagehide, so no DELETE, and the leftover sessions fill `webrtc.toml`'s 4 slots for
  ~25 s (the next offers get 503s, a console line).
- Since intercom#42 phase 3 the relay tests need coturn's `turnserver` (`$INTERCOM_TURNSERVER` or
  PATH; missing = FAIL): `cargo test -p intercom-hub` (`webrtc_turn_relay_42`) and the `webrtc`
  project's `webrtc-turn.spec.js` (a second hub on the base port + 7..9, coturn on 127.0.0.2 at
  + 10, the fake TURN key API at + 11). CI apt-installs `coturn` in the rust, coverage and web-e2e
  jobs; on dev1 run a `dpkg -x` copy through a wrapper (`.claude/rules/strih-intercom.md`, "The
  hub's own TURN relay").
- **The tests of `hub` and `ui` are one program per crate** (`tests/it/main.rs`, intercom#104; one
  file = one ~70 MB program before). A new file goes to `tests/it/` with its `mod` line; run one with
  `--test it <file>::`. They share the process: capture the log through `support/hub_log.rs` and
  pick lines by something only that test writes. A test that changes the whole process (the global
  allocator in `hub/tests/dlink_late_pass_56.rs`) stays its own file in `tests/`.
- A whole `cargo test -p intercom-hub` on a loaded dev1 (load ~38, 15.12.2026) timed out the
  `webrtc_leg_42` crew tests (16 / 10 phones behind one key, a DTLS handshake timeout); the file
  alone passed 18/18 in 7 s. Check `uptime` and rerun the file alone before suspecting a change;
  CI's runner is the judge.
- A test state file for the rig contract never goes under `/tmp` (the hub and the cambox refuse
  it at load, intercom#86): use `tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))`.

## The runner's packages.microsoft.com source (intercom#77, 15./16.12.2026)

The GitHub ubuntu-24.04 image ships an apt source on `packages.microsoft.com` that started answering
403 (`InRelease ... is no longer signed`), which fails the whole `apt-get update` (the tray job on
15.12, the release tarball on 16.12). No job installs from it, so every `sudo apt-get update` in
`ci.yml` and `release.yml` first removes any source file naming it. A new apt step takes the same line.
