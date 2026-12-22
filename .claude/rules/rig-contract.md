---
paths:
  - "rig/**"
  - "hub/src/rig_api.rs"
  - "hub/src/status.rs"
  - "hub/src/main.rs"
  - "hub/tests/it/rig_contract_86.rs"
  - "hub/tests/it/rig_process_86.rs"
  - "systemd/*.service"
  - "cambox/src/state_api.rs"
  - "cambox/src/status.rs"
  - "cambox/src/service.rs"
  - "cambox/src/config.rs"
  - "cambox/tests/rig_contract_86.rs"
  - "cambox/tests/lifecycle.rs"
---

# Rig-service contract v2: machine + on/off (intercom#86)

dcontroller's `docs/rig-service-contract.md` §2/§3/§5 for `intercom-hub` and `intercom-cambox`.
Design: intercom#86 comment 7739851150 (apply by restart). Shared code: crate `rig/`
(`intercom-rig`, std + serde + libc only, linked by both services).

## What both services report (additive on `/api/status`)

- `contract: 2`, `state: "on" | "off"`, `switchable: bool`, `machine: {name, addresses}`.
- `machine.name`: `/etc/mediabox/machine.json` `name` when that file exists and parses
  (`MEDIABOX_MACHINE_FILE`; its `addresses` win too), else the config's name (hub `[hub] machine`,
  cambox `machine_name`), else NO `machine` key. Never the hostname. A broken mediabox file is a
  warn at start and falls back to the config.
- `machine.addresses`: read live every status (getifaddrs, IPv4) on real interfaces only (never a
  `VIRTUAL_IFACE_PREFIXES` one: docker, br-, virbr, tailscale, wg, zt... — the list the hub's WebRTC
  host candidates share, moved to `rig` in 1.9.60), minus loopback, 169.254/16,
  100.64/10 (tailnet), unspecified, broadcast; order kept, deduplicated (`rig_addresses`).
- Both deployed hub TOMLs name their machine (`strih-snv` from the converter's `HUB["machine"]`,
  `strih-pp` hand-edited). The cambox gets its name from camera-box's config.
- The cambox also gained the v1 fields `app`, `health` (`health_of`: `card` / `mute_fault` /
  `stale_status` = `bad`, any other reason `warn`, none `ok`), `problems` (= `reasons`).
  `service`, `healthy`, `reasons` stay for camera-box. `cambox/status-sample.json` pins the keys.

## On/off = a state file + a restart

- State file: JSON `{"state":"off"}\n`, missing = on, written tmp + fsync + rename
  (`StateFile`). One rule for both services, in `rig`: `check_state_path` refuses at load (a
  config error; the cambox exits 78, deliberately: provisioning must name a persistent place) a
  relative path, a `..` component, and anything under `TEMPORARY_PLACES` (`/tmp`, `/var/tmp`,
  `/dev/shm`, `/run`, `/var/run`, `/var/lock`, `/proc`: private, removed per run or a tmpfs, so an
  off would not survive a restart or a reboot; whole components, `/tmpfoo` is fine). Tests put
  state files in `CARGO_TARGET_TMPDIR`. `switchable` = `state_dir_writable` (`access(W_OK|X_OK)` on
  the directory) read ONCE at start; false = every PUT 400 (after the 403 and body checks).
- Hub: `[hub] state_file` (default `/var/lib/intercom-hub/service-state.json`, the unit's
  `StateDirectory`, no unit change). `ContractConfig::switchable` is the one value: `StateApi::new`
  takes it as a required argument, so the status and the PUT cannot disagree. An OFF hub that
  cannot write the directory warns (`health: warn`, the directory named).
- Cambox: `state_file` in its config, an absolute path camera-box chooses (the camera's root is
  read-only; the unit runs `DynamicUser` + `ProtectSystem=strict`, so camera-box ships a drop-in
  `ReadWritePaths=` on a persistent directory); absent or not writable = `switchable: false`.
- `StateFile::save`: `Err` = the new state is not in place (500); `Ok(Some(warning))` = the rename
  committed but the directory sync failed (a w+x dir without r): logged as a warn, still 202.
- `PUT /api/state` exactly `{"state":"on"|"off"}`: 202 + the status with the new `state`; the
  same state 202 and nothing else; 400 bad body; 403 not allowed / any proxy header; 409 while a
  change applies (`ChangeGate`); 500 when the file is not written (the gate is released, the
  service runs on). After a 202 the service waits `RESTART_DELAY` (300 ms) and exits
  `RESTART_EXIT_CODE` 75: both units have `Restart=on-failure` (the cambox's
  `RestartPreventExitStatus=78` leaves 75 restarting) and `RestartForceExitStatus=75`, so a
  drop-in changing `Restart=` cannot break switching. The hub ends its server gracefully first
  (the dlink leg's `stop()`), the cambox stops its audio thread like a SIGTERM.
- **The hub's drain has a deadline (review rounds 1-2):** a graceful axum end waits for every
  request in flight, and one stuck client (an unfinished upload, the endless `/interkom.mjpeg`)
  kept the hub in its old state forever with the file already flipped. `drain_bounded` cuts the
  drain `RESTART_DEADLINE` (3 s) after the restart was asked (woken by the static `RESTART_ASKED`
  `Notify`, no polling; the dropped server stops listening, open connections' tasks live on until
  the exit) (a Ctrl-C drain is never cut); THEN
  the dlink leg says goodbye with its own `dlink::STOP_WAIT` (5 s), then exit 75. A
  `restart-backstop` thread exits after `RESTART_BACKSTOP` (10 s >= both, pinned) should the
  whole end still hang. Pinned on the real binary (`hub/tests/it/rig_process_86.rs`, a request held
  open; a `/ws` upgrade does NOT hold the drain).
- An OFF service starts only its API: hub `run_off` (`/api/status` = `off_status`,
  `/api/version`, `PUT /api/state`, behind the Dante guard; no Dante device, VBAN socket, card,
  WebRTC, levels listener); cambox `run_off` (status + PUT on `status_bind`; no card, UDP 6980,
  button or thread). Off and fine is `health: ok`.
- Who may PUT: hub = the site file's controllers (the `PUT /api/config` allowlist, no proxy
  header). Cambox = loopback, its `status_bind` address (mediabox's machine service relays from
  the box) + its config's `controllers` (IPv4-mapped peers count as IPv4), no proxy header.
- An OFF cambox whose state file is no longer writable (another dynamic uid, a changed mount)
  logs an error and reads `warn`, `healthy: false`, the file named in its problem.
- An OFF hub whose site file names no controller can never be switched on remotely: it logs an
  error at start and its status reads `warn` with a problem naming the site file and the state
  file to remove.
- An OFF hub answers only `/api/status`, `/api/version`, `PUT /api/state`: `GET /api/state` and
  `/ws` are 404/405 (camera-box's `verify-strih` reads `/api/state`; camera-box was told).
- Every applied change logs one info line with peer, user agent, `X-Dcontroller-User`, from, to
  and the file; refusals warn.

## Tests

`hub/tests/it/rig_process_86.rs` (the real binary over this machine's LAN address as the
controller: off with a request held open exits 75 within the deadline, the restarted off hub
holds no VBAN socket, on brings it back; off with no controller warns),
`hub/tests/it/rig_contract_86.rs` (TOML keys, on/off status, mediabox name, every PUT answer on a
real listener, the restart asked once and after the answer, the `main.rs` wiring + unit anchor),
`cambox/tests/rig_contract_86.rs` (config keys, `health_of`, off status, every PUT answer through
the router with a chosen peer), `cambox/tests/lifecycle.rs` `..._86` (a real process: off via PUT
exits 75, restarted it holds nothing and reads off, on brings the card back; no state file = 400),
`rig/src/lib.rs` unit tests.
