---
paths:
  - "hub/src/levels.rs"
  - "hub/src/headset_proof.rs"
  - "hub/tests/it/headset_proof_53.rs"
  - "hub/src/config_api.rs"
  - "hub/src/levels_http.rs"
  - "hub/src/engine.rs"
  - "hub/src/http_serve.rs"
  - "hub/tests/it/levels_34.rs"
  - "hub/src/pip.rs"
  - "hub/tests/it/pip_36.rs"
  - "ui/**"
  - "hub/src/ui_assets.rs"
  - "tests/e2e/levels*"
  - "tests/e2e/start-levels-hub.js"
  - "intercom.strih-snv.toml"
  - "intercom.strih-pp.toml"
  - "scripts/vbmatrix_to_intercom_toml.py"
  - "tray/**"
---

# The cutters' level sliders (intercom#34, per source + master since intercom#38)

Owner 19.11.2026: FOH sends REPRO at 0 dB now, so the program came into the cutters' cans much
hotter than the cameras, and nothing let the cutter rebalance. Decision (comment 7008303820): a
cutter-adjustable per-source level control on the hub. Design: comment 7008323559.
Owner 20.11.2026 (intercom#38): "strihac potrebuje lepsi mix kde vie nastavit viacej hlasitosti nie
len tie zakladne": the four #34 groups became one slider per source plus a master. Design: #38
comment 7038129667.

## How it works

- **Config: `[[level]]` tables** in the routing TOML: `name` (a-z 0-9 _ -, it is the API path),
  `label` (Slovak, shown), `dst` (an output participant), `sources` (`"lv1"` = every channel of a
  participant, `"foh_dante:3"` = one input channel), optional `min_db` / `max_db` (default -60 / +12,
  must hold 0, within -120 .. +24). `levels::resolve` (called by `Matrix::from_toml`) sets
  `Point::level` on every point from a source into `dst`. Refused at load: a bad / repeated name, an
  empty label, an unknown participant or channel, a `dst` without outputs, a source with no point
  into `dst`, a point two sliders claim (also within one slider), a bad range, an unknown key.
- **The master (intercom#38):** `master = true` and no `sources`: it trims the WHOLE `dst` output on
  top of the per-source sliders (effective = point gain x source trim x master). It claims no point
  (`Point::level` stays the source slider's), `points` = every point into `dst`. Refused: a master
  with sources, a second master for one `dst`, a `dst` with no point.
- **`from = "<old name>"` (intercom#38, the state-file migration):** a slider the state file does
  not name starts at that old slider's stored value (clamped into its range). Refused: a `from` that
  is not a valid name or names a slider of the same config.
- **The trim is on top of the TOML's `gain_db`.** `Engine::mix_block` multiplies `gain_linear` by
  `Levels::linear(i)`: one relaxed `AtomicU32` load (f32 bits) per point per block, no lock. At 0 dB
  the factor is exactly 1.0, so the mix is bit-identical to a matrix without sliders (pinned); muted =
  0.0 and the point is skipped. Never add a lock or a log to that read.
- **The master is applied after the point sum** (`Engine::mix_block`): `Engine::new` builds
  `Levels::master_of` (per participant id, the master slot) once; per block one relaxed load per
  output participant with a master, the f32 planes multiplied before the round / clamp, skipped at
  exactly 1.0 (0 dB bit-identical, pinned). Rejected: a per-point master factor (one load per point
  per block, 44 on strih-snv, for the same result).
- **`Matrix::levels` is an `Arc`:** every clone of the matrix (the engine's, the block loop's, the
  snapshot's) reads the same live values. The writer lock (`Levels::writer`) orders a change with its
  file write; only the HTTP side takes it. The dB and the mute share ONE `AtomicU64` (f32 bits + bit
  32), so `/api/levels` never shows a new mute with an old dB; `linear` is its own `AtomicU32`.
- **`HubState.levels` is the `Levels` itself** (an `Arc` clone on the hub-mix thread, no
  allocation); its `Serialize` reads the values when `/api/state` or `/ws` serializes, off the
  real-time thread. Never put `levels.states()` back into `HubState::snapshot`.
- **The deployed sliders (intercom#38):** strih-snv `foh` FOH = `foh_dante:1`, `:2` (4 points,
  from `program`) · `click` Click = `foh_dante:3` (4) · `cam1`..`cam7`
  Kamera 1..7 (4 each, from `kamery`) · `telefony` Telefóny (4) · `master` Master (40; the `lv1`
  LV1 slider went with its dead VBAN leg, intercom#69: a stored `lv1` value is ignored with the
  start's one unknown-names warn); strih-pp
  `program` Program = `dsg_dante` (2) · `cam1`..`cam7` (2 each, from `kamery`) · `telefony` (2) ·
  `master` (18). Every cutters point on both boxes is trimmed by exactly one SOURCE slider, never
  the master (pinned in `levels_34.rs`; the per-source shape and the migration in `levels_38.rs`).
  strih-snv's come from the converter's `LEVELS` (its `_check_level` fails the generation on a
  source with no point into dst, a master with sources, a master with no point); strih-pp's are
  hand-edited at the end of its TOML. A new cutters point needs its slider in the same change.

## The control listener (loopback only)

- `[hub] control_bind` (default `127.0.0.1:8791`); a non-loopback address fails the load (the
  controls have no login). The box's nginx and the public phone front proxy only `:8790`, so no
  phone and no internet client reaches it. Started only when the matrix has a `[[level]]`
  (`levels_http::start_level_controls`, called from `main.rs`), through the same `http_serve::serve`
  + Dante guard + `check_bind`. A failed bind (e.g. a taken port) is an error line and the hub runs
  on without sliders, never stopping the audio; a `control_bind` the Dante guard refuses still stops
  it at start (review findings, pinned in `levels_34.rs`). The stream boxes have no sliders and no
  :8791.
- **DNS rebinding guard:** loopback stops other machines, not a web page in the notebook's own
  browser that re-binds its name to 127.0.0.1. A middleware (`loopback_host_only`) answers 403 unless
  the `Host` (or the HTTP/2 authority) is `127.0.0.1` / `localhost` / `[::1]` (`is_loopback_host`) and
  an `Origin`, when sent, is `http://` one of those. A PUT with JSON also needs a CORS preflight,
  which the routes never answer.
- **The cutter opens the page from the tray icon** (`intercom-tray`, below: "Otvoriť hlasitosti");
  it is `http://127.0.0.1:8791/` on the strih notebook (their cans hang on its card). The page is
  a mixer (intercom#38): one narrow (62 px) channel strip per slider side by side, a vertical fader
  (0.5 dB steps, arrows work) + mute + its dB, the Master strip last and set apart (accent border,
  `data-master="true"`), the hub version (`v<semver>`), and a 1 Hz meter of the trimmed output (the
  cutters' peak dBFS after the sliders). strih-snv's 11 strips (12 before intercom#69 dropped LV1) + the meter fit a 900-wide window
  (the tray's default, intercom#39) and a 1366-wide screen; a narrower window scrolls the strip row inside its own box, never the page. There is no
  per-source meter (the hub measures participants, not slider sources). It never writes to the
  console: failures are the status line.
- **The page is the Leptos UI since intercom#48** (`ui/`, crate `intercom-ui`, `.claude/rules/web-ui.md`):
  `ui/src/levels.rs` (the components + the `fetch` wiring), `ui/src/logic.rs` (plain Rust: the
  formats, the meter, the status line, a strip's send state machine), `ui/levels.css` (the old
  stylesheet unchanged). The behaviour, the `data-role` hooks and the Slovak texts are exactly
  `web/levels.*`'s (deleted): `levels.spec.js` ran unchanged against it.
- Routes: `GET /` (the UI shell, `data-page="levels"` + `data-version`), `/intercom-ui.js`,
  `/intercom-ui_bg.wasm`, `/levels.css` (all `no-store`), `/favicon.svg`, `/api/version`, `GET /api/levels`
  (`{version, levels: [{name, label, dst, sources, db, muted, min_db, max_db, points, master}], outputs:
  [{participant, out_level_dbfs}]}`), `PUT /api/levels/{name}` with exactly `{"db": f32, "muted":
  bool}` -> 200 with the slider + `saved`, 400 for a bad body or a value outside the range (nothing
  changes), 404 for an unknown name. Each change logs `level <name> <old> -> <new> dB (muted=..)
  from <peer>`; `http_serve` attaches the peer as `ConnectInfo` on every connection for that.
- **The cutter's remote mic OFF (intercom#80, owner 11.12.2026).** `POST /api/cambox/{name}/mute`
  with exactly `{}` (a JSON body, so a cross-site form POST needs a preflight the routes never
  answer; same Host / Origin guard). `name` = a `cambox` participant with a VBAN return leg
  (`cambox_mute::Cameras`, built from `Matrix::vban_outputs` in slot order). It sends the box the
  VBAN TEXT `mute` (`MUTE_REPEATS` 3, `MUTE_GAP` 20 ms, one `command_id` = wall-clock ms) from a
  fresh ephemeral socket to `ReturnAddrs::current(slot)` (the learned source of the camera's
  stream, else the TOML host; the same address its return audio goes to) with the leg's
  `out_stream`. 200 `{camera, stream, to, sent}`, 404 unknown camera, 503 address unknown, 400 any
  other body, 502 a failed send; each use logged at info `cambox mic switched OFF by the cutter
  from <peer>` (camera, to, stream, id, sent). `GET /api/levels` adds `cameras: [{name, mic_live,
  last_rx_age_ms}]` (omitted without a cambox leg; live = a packet within `MIC_LIVE_MS` 1 s: a
  muted box sends nothing). Off only: the cameraman unmutes with his button. Page: a strip whose
  ONLY source is a camera (`logic::camera_of`, read untracked when the strips are built, so the
  1 s poll never rebuilds them) gets `data-role="mic"` (`data-camera`, `data-live`), the state
  text "Mikrofón zapnutý/vypnutý" (`mic-state`) and the "Vypnúť mikrofón" button (`mic-off`),
  enabled only while live; after a success it waits until a poll shows the mic off (at most 5 s:
  1 s live window + 1 s snapshot + 1 s poll); the status line says `<label>: príkaz na vypnutie
  mikrofónu odoslaný` (the hub only knows it SENT it; the mic state shows the effect). The box's side: `.claude/rules/cambox-service.md`. Live check after the hub
  AND cambox installs: with a cameraman talking, the strip reads "Mikrofón zapnutý"; a click turns
  it off within ~1 s, the hub journal has the line above, the camera's journal `microphone MUTED
  remotely by the cutter`, its status `mute_reason` `cutter`; one press of his button unmutes. An
  older cambox ignores the packet (`hub.rejected_packets.not_audio` + 1 per copy).
- **The headset proof (intercom#53, design issue 53 comment 7627821497, camera-box's binding points
  7624945129; `hub/src/headset_proof.rs`).** Owner 29.11.2026: the system must SHOW per camera
  whether the headset really plays (cam5 played nothing while the hub sent at full rate).
  - **Intake.** Each `intercom-cambox` sends a VBAN TEXT report once a second on its mic stream
    name (`intercom_vban::HeadsetReport`, `.claude/rules/cambox-service.md`). The VBAN receive task
    gives EVERY datagram to `Proofs::take_text` first (`main.rs`, before `classify_packet`, which
    would count a TEXT packet as a decode reject). A TEXT packet whose stream (read straight from
    the header) is none of the proved cameras' goes on to the audio demux unchanged
    (`TextOutcome::NotText`: a program leg's `decode_rejects` still counts it). A camera's report is
    taken only from its current return address IP (`ReturnAddrs::current(slot)`: learned, else the
    TOML host; an IPv4-mapped source counts as its IPv4) and only when it decodes and parses; else
    `rejected` + a warn when the refusal changed (another source, or source vs body problem) since
    the last LOGGED one, at most one per camera per `REFUSAL_LOG_FLOOR` 10 s; a change the floor
    held back is pending and logged by the next refusal after it, so a lasting fault is always
    named once; an accepted report clears it (`headset report for camN from <ip> refused: ... (N
    refused so far)`).
    Locks: the return-address table's for the copy, then the proofs' own; nothing logged under
    either. The cameras come from `cambox_mute::cambox_legs` (the walk the mic-off uses too).
  - **State** (`ProofWatch`, pure; `headset_proof::spawn_evaluator` ticks it on every snapshot the
    block loop publishes, i.e. once a second, with that camera's `out_level_dbfs`): `no_proof` grey
    (never reported since the hub started: an in-program camera, cam1/2/4/6 today; NEVER red, never
    on `/api/status`, never an alarm: camera-box point 2), `ok` green, `silent_while_fed` red (more
    than `RED_SILENT_S` 15 NEW reports in a row saying written <= -90 dBFS or nothing written, each
    while our mix for it was > -50 dBFS within the last 12 s; a played second resets it; 15 > the
    pip's 10 s, so an idle box hearing only the pip never gets there), `reports_stopped` red (no
    report for 5 s after it had reported), `gone` grey (no report for 10 min: switched off after
    the event; the alarm fired when it stopped). Into red = ONE WARN `headset proof: camN RED
    (<state>): <problem>`; red to red (silent -> stopped) an info line; out of red one info. A
    service camera camera-box moves to in-program reads `reports_stopped` for 10 min, then `gone`.
    Known limits: the written peak includes the box's sidetone (only while unmuted), so a talking
    cameraman reads "plays" even if the hub's return is dead; the 29.11 analog faults (jack, plug)
    stay invisible to a digital report.
  - **Shown:** `GET /api/levels` `cameras[].headset` = `{state, color, reported, played_db,
    received_db, box_path, muted, starved, card_running, silent_while_fed_s, age_ms, reports,
    rejected, tone}` (`Cameras::mics` with the hub's shared `Proofs`, `Cameras::with_proofs`; a
    bare `Cameras::from_matrix` has an EMPTY one: no `headset` key, every tone a 404).
    `/api/status` (`StatusBoard::with_headset` -> `status::apply_headset`): ONLY `silent_while_fed`
    warns the link (+ its `headset silent while fed ...` problem, `ProofState::warns_link`);
    `reports_stopped` is also every camera switched off after an event, so it shows in the detail
    only (owner 2026-12-10: no amber when nothing is wrong); every camera that reported has
    ` · headset <state>` in its detail; a `no_proof` one is untouched. `/api/state` is unchanged.
    `scripts/event_watch.py` reads `/api/status` too and exits when a link gains a `headset`
    problem or its detail turns to `headset reports_stopped`.
  - **The test tone (camera-box point 3).** `POST /api/cambox/{name}/tone` with exactly `{}` (same
    guard as the mic-off): 200 `{camera, seconds}`, 404 unknown, 400 a body other than `{}`, 409
    while a tone plays OR when the camera does not report now (`no_proof` / `reports_stopped` /
    `gone`: a tone into an in-program camera goes through audio this hub cannot check and proves
    nothing); logged at info `headset test tone into camN's headset only, from <peer>`. `TestTone`
    (an `Arc<AtomicU64>` inside `Levels`, like the pip switch: `(id + 1) << 32 | blocks left`) is
    set by the route and read by `Engine::mix_tick` once per block (one relaxed load when idle, a
    CAS per tone block, no lock, no allocation, nothing logged on hub-mix; a catch-up tick is one
    more block); the 660 Hz -20 dBFS 2 s wave (20 ms fades, `ToneWave`, built in `Engine::new`) is
    added to THAT camera's output planes only, after the trims (pinned: every other output
    bit-identical). Never into a program, the cutters, a phone or another camera; nothing starts it
    but this POST (verify-strih only reads `tone`). `tone.result`: `playing` (until 2 s + 2.5 s),
    `heard` (a report arriving 0.3 .. 4.5 s after the start said written >= -40 dBFS; when the last
    report before the start was already >= -40, e.g. the cameraman talking, only a rise of
    `TONE_RISE_DB` 6 dB over it), `inconclusive` (already that loud, a covering report as loud but no rise: test again in a
    quiet moment), `not_heard` (nothing as loud as the tone during it, also after a loud
    baseline), `no_report`. The peak is not tone-specific: other loud audio DURING the tone can
    still read `heard`, and so can the -30 dBFS alive pip when it falls into the window (about
    half the tests; it went through the same leg, so the return path is still proven, the tone's
    own level is not). Accepted (review round 2): the box may play below unity
    (`headphone_gain`), so a threshold just above the pip would fail a quiet-but-working headset.
  - **Page:** a camera strip's mic block gains `data-role="headset"` (`data-camera`, `data-color`
    green / red / grey, a 3 px top border in that colour), the state text (`headset-state`:
    "Slúchadlá hrajú" / "Slúchadlá TICHO!" / "Slúchadlá nehlásia!" / "Kamera nehlási" / "Slúchadlá
    bez dôkazu"), the "Test slúchadiel" button (`headset-test`, #75 usage name `camN:headset-test`;
    enabled only while the camera reports, `logic::headset_testable`, and not for 5 s after a
    start) and the last result (`headset-tone`, hidden while empty). Status line after a start:
    `<label>: testovací tón v slúchadlách (2 s)`; a 409 shows the hub's text.
  - **Tests:** `hub/tests/it/headset_proof_53.rs` (the state machine: grey forever without reports,
    the pip-only idle box never red, red after 16 silent fed seconds and back, a silent mix not red,
    only new reports count, stopped -> red -> gone, red -> red no second warning; the intake's
    source / body / stream checks, the log floor, a foreign TEXT stream left to the demux; the tick
    from the snapshot + `/api/status` (silent warns, stopped only the detail); the tone slot, the
    tone only in its leg (bit-identical elsewhere), refused for a camera that does not report, the
    result incl. `inconclusive`; the routes; the `main.rs` wiring), `intercom-vban` `headset.rs`,
    `cambox` `report.rs` + `tests/hub_report_53.rs`, `ui/tests/it/headset_53.rs` (host) +
    `headset_dom_53.rs` (wasm; locally only with the 0.2.130 runner first on `PATH`,
    `.claude/rules/web-ui.md`), `tests/python/test_event_watch.py`, and `levels.spec.js` "a camera box's headset
    report ..." (the stand-in box at 127.0.0.85 reports: green, silent-while-fed red after ~16 s
    with the pip feeding it, `/api/status` warn, green again, the tone peak > 3000 in the packets
    it gets, `heard`, 200 then 409).
  - **Live check after the hub AND cambox installs (camera-box installs both; the hub first: an
    older hub counts the reports in `decode_rejects`):** `curl -s http://127.0.0.1:8791/api/levels |
    jq '.cameras[] | {name, h: .headset.state, db: .headset.played_db}'` on strih-snv: a service
    camera `ok` with a `played_db`, the in-program ones `no_proof`; the level page's strip green;
    "Test slúchadiel" on a service camera: the cameraman hears 2 s of a 660 Hz tone, the strip says
    "Test: tón prešiel"; `curl -s http://127.0.0.1:8790/api/status | jq '.links[] |
    select(.id|startswith("cam")) | {id, health, detail}'` shows ` · headset ok`; the hub journal
    has no `headset report ... refused` line.
- **The usage log (intercom#75):** the control listener also takes `POST /api/ui-usage` (the level
  page and the tray menu) and serves `GET /api/ui-usage/summary`, under the same guard
  (`levels_http::control_router_with_usage`; `control_router` = without it, for the older tests).
  `.claude/rules/ui-usage.md`.
- `/api/state` (main listener) gains, additively, a read-only `levels` array (omitted without
  sliders) and per participant with outputs `out_level_dbfs` (the max of `OutputBlock::peak_abs`
  over the status second, on the hub-mix thread, into a vector allocated once). No existing field
  changed.

## dcontroller's `/api/config` (intercom#69)

The same sliders and pip are also set from dcontroller's Map through `PUT /api/config` on the main
listener, allowed only from the site file's `[control] controllers` (`.claude/rules/strih-intercom.md`,
the `/api/config` section). It goes through `Levels::check` / `Levels::set` / `set_pip` and
`Levels::save_after_change` under the same writer lock and into the same `levels_file`: one set
path, never a second. A change from either side changes the config's ETag.

## The state file

- `[hub] levels_file` (default `/var/lib/intercom-hub/levels.toml`, the unit's
  `StateDirectory=intercom-hub`, beside dlink's state file; no unit change was needed). Shape:
  `[levels.<name>]` `db = ..` `muted = ..`.
- Read once at start (`Levels::load_file`): known names take their value clamped into the range
  (warned); a slider the file does not name takes its `from` slider's value (an info line each:
  the #34 `program` -> `foh` (+ `lv1` on a matrix that has it), `kamery` -> `cam1..7`; its own stored value always wins);
  names that are neither a slider nor any `from` are ignored with ONE warn line listing them; a
  parse error, an unreadable file are warned and ignored; a missing file keeps 0 dB. Never fatal.
  `--check-config` never touches it. The next change rewrites the file with the current names
  only, carrying the migrated values, so nothing saved is lost.
  A DOWNGRADE to a #34 hub after that rewrite finds no `program` / `kamery` in the file, so those
  two sliders start at 0 dB there (review round 1, accepted: no downgrade is planned).
- Written on every change by `write_atomic` (`.<name>.tmp` beside it, fsync, rename, fsync the
  directory) in
  `spawn_blocking` under the writer lock. A failed write is a warn naming the path; the value still
  holds until the next restart and the answer says `saved: false` (the page shows it). The dB is
  stored as the f32's shortest decimal (`-7.3`, not toml's f64 widening).

## Tests

- `hub/tests/it/levels_38.rs`: the master (resolution, refusals, 0 dB identity, trim on top of the
  source trims, boost clamp, mute = silence on that output only, the talkback legs untouched), one
  camera's fader moving only that camera, the `from` migration (group -> sources, own value wins,
  clamp, unknown, the rewritten file loses nothing, a real #34 file on both deployed TOMLs), the
  additive `master` API field, both deployed TOMLs' per-source shape.
- `hub/tests/it/levels_34.rs`: the resolution and every refusal, both deployed TOMLs' sliders (and the
  stream boxes' none), the engine (0 dB bit identity, an exact trim, a boost on top of the TOML gain,
  mute only its points), the state file (round trip, clamp, unknown, corrupt, missing, the atomic
  write), `/api/state` facets, and the control routes on a real `http_serve` listener (reqwest).
- `tests/python/test_vbmatrix_to_intercom_toml_1345.py`: the emitted sliders cover every cutters
  point once; a source with no point fails the generation; the per-source list, `from` and the
  master are emitted; a master with sources (or no point) fails the generation.
- **Playwright on the REAL hub** (`tests/e2e/levels.spec.js`, project `levels`): `start-levels-hub.js`
  renders `levels.toml` (a 12-strip fixture, strih-snv's pre-intercom#69 shape in small: prog = FOH L/R + click, lv1, cam1..7 mono,
  phones; loopback ports from `levels-env.js`, `INTERKOM_E2E_PORT` + 1..3, the state file in a
  fresh `$TMPDIR/intercom-levels-e2e-<port>`) and runs `target/release/intercom-hub`
  (`INTERCOM_HUB_BIN` overrides). The spec drags a fader, steps it with the keyboard, toggles a
  mute, reads `/api/levels` and the state file back, checks the version shown and a clean console;
  moves Kamera 3 and checks every other slider unchanged, steps and mutes the master; checks the
  1366x768 layout (one row, every fader and mute on screen, no page scroll) and a 700-wide window
  (the strip row scrolls, the page does not); feeds the hub's `cam3` leg a real VBAN tone
  (`vban-tone.js`, the header as `VbanHeader::encode` writes it, paced on the wall clock) and
  watches the meter stay up with every other source muted, go to `ticho` when Kamera 3 or the
  master is muted, and rise again; cam5 is a camera-box leg (return to `127.0.0.85:6980`, so the
  pip test counts 2 listener legs) whose mute test (intercom#80) binds that address as the box,
  sends cam5's stream FROM it (`startTone({from})`), clicks "Vypnúť mikrofón" and reads the three
  TEXT packets. One hub serves all tests, so a `beforeEach` resets every slider
  to 0 dB (without it a `--repeat-each` run fails on the previous test's mute).
  CI: `web-e2e` `needs: rust` and downloads its `intercom-hub-linux-amd64` artifact (chmod 0755: an
  artifact drops the mode).
- Local: `cargo build --release -p intercom-hub`, then `cd tests/e2e && INTERKOM_E2E_PORT=18793 npx
  playwright test --project=levels` (from a script file). Playwright starts EVERY `webServer` for
  any `--project`, so even a `--project=phone` run needs the release binary (or
  `INTERCOM_HUB_BIN`); a missing one fails the run loudly, never skips.
- **The fader is a horizontal range turned -90deg inside an upright 40x260 `.strip-fader` box**
  (max at the top). NEVER `writing-mode: vertical-lr` on the range: the tray's window is WebKitGTK
  (2.52.6 on the boxes), which ignores it and draws a tiny horizontal slider (live 20.11.2026);
  Playwright's WebKit and Chromium both honour it, so no browser test saw it. Not `appearance:
  slider-vertical` either (deprecated in Chromium: a console warning). Pinned statically in
  `tests/python/test_levels_fader_webkitgtk_39.py` (`ui/levels.css` + the `StripView` markup in
  `ui/src/levels.rs`); the click geometry (top = max, bottom = min,
  middle = mid) in `levels.spec.js` "every engine", run in Chromium and the `levels-webkit` project.
  Check a page change in REAL WebKitGTK: the tray `--open --url http://127.0.0.1:<port>/` under
  `xvfb-run` + `import -window root` (the smoke recipe in the tray section).
- Gotcha: a Playwright drag from the bottom edge of a fader first lands mid-range, so assert the end
  value, not the path.
- **The intercom#48 tray check (21.11.2026):** the release hub with `levels.toml` (via
  `start-levels-hub.js`, `INTERCOM_HUB_BIN`), four sliders PUT to distinct values (FOH +6, Kamera 3
  -30, Click -60, Master +3 muted), the tray `--open` under `xvfb-run` + openbox, `import -window
  root` after 8 s. The Leptos page and the old `web/levels.*` page (a 1.9.32 hub) gave the same
  picture: upright faders, knobs at their values, 604 of 1.5 M pixels different, all in the dB
  text's antialiasing.

## The alive pip (intercom#36, owner 6.12.2026: "vyskusajme 1 ale musis do vediet operativne vypnut")

- **Start value: `[hub] alive_pip` (default true).** A value stored in `levels_file` wins at start
  on a hub with sliders. A hub WITHOUT sliders has no live switch, so the E2E `webrtc.toml` sets
  `alive_pip = false`: its tone otherwise landed in the "A never hears its own mic" silence check
  (CI run 47679027875, `meterMax < -70` read the pip). Any new E2E hub that checks for silence on a
  listener leg needs the same line.

The cameramen could not tell whether the intercom still ran (iPhones suspending the page, cambox
headphone outputs going silent on cam5/cam6, intercom#59). The hub mixes a short soft tone into
every LISTENER's ear every 10 s, so silence of the pip = the path to that ear is dead.

- **What gets it** (`pip::is_listener`): each cambox VBAN return (role `cambox`, adapter `vban`,
  out_channels > 0) and the phones participant (adapter `webrtc`; `janus` until 1.9.43): 8 legs on strih-snv
  and strih-pp, none on the stream boxes. NEVER the cutters, the program, the Dante device or the
  speakers (pinned on both deployed TOMLs in `hub/tests/it/pip_36.rs`). The phones get
  it on both channels, so the mono phones bus carries it at full level.
- **Shape** (`pip.rs` constants): 1 kHz sine, 60 ms, 10 ms raised-cosine fades (no click),
  -30 dBFS peak (~1036 PCM16), every 10 s. `PipWave` is built once in `Engine::new`; block `tick`
  carries the samples from `(tick mod 1875) x 256` on (1875 = `interval_blocks(48000, 256)`,
  derived), so ticks 0..11 of every interval carry it; same phase for every leg.
- **Where it is mixed:** `Engine::mix_tick(input, frames, tick)` = `mix_block` + the pip, added to
  the f32 planes AFTER the slider and master trims (no slider touches it), before the round.
  `mix_block` stays the plain mix (tests, benches). The block loop (`main.rs` `run_block_loop`)
  calls ONLY `mix_tick`, with the tick from `pip::cycle_tick(pip_tick, lost)` (it skips the lost
  ticks, then +1), so the pip keeps the grid's 10 s across a late wake (pure fn + main.rs anchor
  pinned in `pip_36.rs`).
- **`out_level_dbfs` of the cambox and phones legs now includes the pip** (it is real output): a
  silent return reads about -30 dBFS in one status second of every ten. camera-box reads
  `/api/state`; tell it when a check there grades those legs' output level.
- A hub with listener legs but NO `[[level]]` has no control listener, so its pip cannot be switched
  off: the start line warns (`pip::log_start`). Both strih TOMLs have sliders; only test fixtures
  are like that.
- **The switch** (`pip::PipSwitch`, an `Arc<AtomicBool>` inside `Levels`, ON by default): one
  relaxed load, and only in the 12 blocks of each interval that carry the pip; no lock, no log, no
  allocation on hub-mix. Off = the output is bit-identical to the plain mix (pinned).
  - `GET /api/pip` -> `{enabled, interval_s, legs}`; `POST /api/pip` with exactly `{"enabled":
    bool}` -> 200 + `saved` (400 bad body, 404 on a hub with no listener leg), on the loopback
    `:8791` listener under the same Host guard. Logged once per change at info: `alive pip on ->
    off from <peer>` (an unchanged POST is a debug line).
  - Stored in `levels_file` as `[pip] enabled = ..` beside the sliders (written under the same
    writer lock, `write_atomic`); a file without `[pip]` (an older hub, or none) = ON. An older hub
    ignores the table.
  - `/api/levels` carries it additively as `pip` (the page reads it in its 1 s poll); `/api/state`
    has a top-level `pip: {enabled, interval_s, legs}`, omitted with no listener leg.
  - The page (`ui/src/levels.rs` `PipToggle`, in the header): one button "Pípanie v slúchadlách
    (každých 10 s)" + "Zapnuté"/"Vypnuté" (green / red), `data-role="pip"`, `data-enabled`,
    `aria-pressed`; a click POSTs the flip, the status line says `Pripojené — uložené`.
    GOTCHA (review round 1): a 1 s poll sent BEFORE the click could land after the POST's answer
    and flip the switch back for a second (the operator then clicks again). `Mixer::pip_seq` is
    bumped when a change starts and when its answer lands; a poll notes it before its request
    (`pip_mark`) and drops its `pip` when it moved. The E2E re-checks the switch 2.5 s after each
    click.
- **Live check after a hub deploy:** on the strih box `curl -s http://127.0.0.1:8791/api/pip` ->
  `{"enabled":true,"interval_s":10,"legs":8}`; `/api/state` `.pip` the same; a cambox headset hears
  a soft beep every 10 s; `curl -s -X POST -H 'content-type: application/json' -d
  '{"enabled":false}' http://127.0.0.1:8791/api/pip` stops it at once, the journal says `alive pip
  on -> off from 127.0.0.1:<port>`, and `/var/lib/intercom-hub/levels.toml` holds `[pip] enabled =
  false`. The hub's start line `alive pip: into every cambox return and the phones` names the legs
  and the stored state.
- **E2E:** `levels.toml` now has the phones on the in-hub WebRTC leg (loopback UDP `INTERKOM_E2E_PORT`
  + 12, no phone connects) as its one listener; `levels.spec.js` "the alive pip switch…" clicks it
  off and on, reads `/api/pip`, `/api/state` (main listener) and the state file back; `beforeEach`
  turns it on again.

## The tray icon `intercom-tray` (owner 19.11.2026: "ikonka na otvorenie dole v bare")

- **What:** `tray/` (its own Cargo workspace, see `.claude/rules/release-ci.md`), on wstack's
  shared icon (`wstack-tray` by its tag, intercom#131): the session lock, the icon, its menu, the 2 s
  poll thread, the clipboard and the browser are its; a fault there goes to wstack's issues. Ours are
  the mix window and the question; both are made before `Tray::run` and shown only from GTK's loop,
  which a second tray never gets to. `gtk` is the version wstack uses and `glib` the one of that `gtk`; `wry` / `webkit2gtk`
  (below) must be on the same `gtk`. The strih
  boxes run Xorg + openbox with tint2's systray, where dtray's icon already shows (camera-box
  19.11.2026). AppIndicator gives no click on the icon itself, so the page opens from the menu.
- **Menu:** the status line (`Hub v<x> beží` / `Hub nedostupný (<why>)`, read from the control
  listener's `/api/version` every 2 s on its own thread, with a loopback `Host` for the rebinding
  guard), **Otvoriť hlasitosti**, **Kopírovať URL**, **Ukončiť ikonu (hub beží ďalej)**. The icon is
  drawn in code: headphones, green while the hub answers, grey otherwise.
- **Open = the tray's own mix window (intercom#39, owner 20.11.2026: "ten firefox v okne so
  zalozkami je poriadny hnus").** `src/linux_mix.rs`: a plain `gtk::Window` titled `Interkom — mix`
  (the headphone icon, WM_CLASS `intercom-tray`, a normal window = its own taskbar entry) holding
  wry's WebKitGTK 4.1 WebView (`wry` 0.58 without default features + `os-webview`,
  `webkit2gtk` 3, both on gtk 0.19) built with `build_gtk` into the tray's own GTK loop: no
  tao, no second loop or thread (design comment 7038134606). No tabs, no address bar.
  - A second Open raises the same window (`present`, deiconify; a hidden one is moved back to its
    last place first). Closing it (`delete-event`) only hides it; the tray keeps running.
  - Size + position: `$XDG_STATE_HOME/intercom-tray/window.json` (else
    `~/.local/state/intercom-tray/`; a relative `XDG_STATE_HOME` is ignored), written 1 s after a
    move/resize, on close and on Exit (temp file + rename); restored through `mix_window::place`:
    the monitor its centre is on, else centred on the primary; size within 360x280 .. the
    monitor's work area; pulled fully onto it. A broken file = the default 900x700, centred.
  - GOTCHA: hiding a GTK window emits a configure-event whose `position()` is GTK's stale FIRST
    position; the handler ignores a configure while `!is_visible()`, or the close overwrote the
    saved place (caught by the xvfb smoke, 20.11.2026).
  - The page down (WebKit `load-failed`, except `NetworkError::Cancelled`, which every replaced
    load raises) -> `mix_window::error_page` (Slovak "Hub sa nedá otvoriť … Skúšam znova o 3 s…",
    the URL and WebKit's reason, escaped) and a reload of the URL every `RETRY` (3 s), gated by
    `mix_window::RetryGate` (review round 1: unbounded, it logged a warn every 3 s also while
    hidden, ~29 000 lines a day): ONE warn per outage (the retries at debug, an info when the page
    loads again), no reload while the window is hidden, the parked retry runs when Open raises it.
    Tests: `tray/tests/tray_39_retry.rs`.
  - Fallback: the WebView fails to build -> one error line and the old browser launch
    (`wstack_tray::open`: Firefox `--new-window`, the snap `/snap/bin/firefox` even off `PATH`, else
    `xdg-open`) from then on (`mix_window::open_action`). Limit: the
    binary LINKS `libwebkit2gtk-4.1.so.0` (+ soup 3, JSC 4.1) like GTK, so a box without
    `libwebkit2gtk-4.1-0` cannot start the tray at all; strih-snv has 2.52.6 (read 20.11.2026).
  - `--open` shows the window at start too (the smoke run uses it).
  - Build: CI's tray job installs `libwebkit2gtk-4.1-dev`; `release.yml` installs the runtime
    `libwebkit2gtk-4.1-0` before its `intercom-tray --version` check (the runner image lacks it).
  - Local smoke (dev1 has xvfb-run, openbox, xdotool, ImageMagick `import`): a script FILE run by
    `xvfb-run -a -s '-screen 0 1920x1080x24'` that starts `openbox`, the tray with `--open` and
    `XDG_RUNTIME_DIR` / `XDG_STATE_HOME` in a scratch dir, a `python3 -m http.server` page started
    late (the retry), `xdotool windowmove/windowsize`, close with `windowactivate` + `key alt+F4`
    (openbox sends WM_DELETE; `xdotool windowclose` DESTROYS the window instead), then a restart.
    WebKit's `libEGL warning: ... DRI3` lines under Xvfb are noise. There is no systray
    host under Xvfb, but under `dbus-run-session` the menu answers: `gdbus call --session -d <:1.x> -o
    /org/ayatana/NotificationItem/<id>/Menu -m com.canonical.dbusmenu.GetLayout -- 0 -1 '[]'`, then
    `….Event <item> clicked '<int32 0>' 0` clicks it.
- **Usage (intercom#75):** each menu item posts its click (`tray` / `open`, `copy-url`, `exit`) to
  the control listener's `/api/ui-usage` (`.claude/rules/ui-usage.md`).
- **URL:** `--url` (default `http://127.0.0.1:8791/`), refused unless `http://<loopback>:<port>`.
  One tray per session (`$XDG_RUNTIME_DIR/intercom-tray.lock`).
- **Ships** in the hub tarball; camera-box installs and starts it as a session app like
  `dtray.service` (its `strih-session-apps.sh`).
- **Tests:** `tray/tests/tray_34.rs` (the URL, the
  status read against a local listener, the icon, the version equal to the root's);
  `tray/tests/tray_39.rs` (the window title, the state path / text / file round trip and failures,
  the placement on monitors, raise vs create vs browser, the Slovak error page and its escaping).

