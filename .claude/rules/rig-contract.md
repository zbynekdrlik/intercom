---
paths:
  - "rig/**"
  - "hub/src/rig_api.rs"
  - "hub/src/status.rs"
  - "hub/src/main.rs"
  - "hub/tests/rig_contract_86.rs"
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
- `machine.addresses`: read live every status (getifaddrs, IPv4), minus loopback, 169.254/16,
  100.64/10 (tailnet), unspecified, broadcast; order kept, deduplicated (`rig_addresses`).
- Both deployed hub TOMLs name their machine (`strih-snv` from the converter's `HUB["machine"]`,
  `strih-pp` hand-edited). The cambox gets its name from camera-box's config.
- The cambox also gained the v1 fields `app`, `health` (`health_of`: `card` / `mute_fault` /
  `stale_status` = `bad`, any other reason `warn`, none `ok`), `problems` (= `reasons`).
  `service`, `healthy`, `reasons` stay for camera-box. `cambox/status-sample.json` pins the keys.

## On/off = a state file + a restart

- State file: JSON `{"state":"off"}\n`, missing = on, written tmp + fsync + rename
  (`StateFile`). Hub: `[hub] state_file` (default `/var/lib/intercom-hub/service-state.json`,
  the unit's `StateDirectory`, no unit change). Cambox: `state_file` in its config, an absolute
  path camera-box chooses (the camera's root is read-only); absent = `switchable: false` and
  every PUT 400.
- `PUT /api/state` exactly `{"state":"on"|"off"}`: 202 + the status with the new `state`; the
  same state 202 and nothing else; 400 bad body; 403 not allowed / any proxy header; 409 while a
  change applies (`ChangeGate`); 500 when the file is not written (the gate is released, the
  service runs on). After a 202 the service waits `RESTART_DELAY` (300 ms) and exits
  `RESTART_EXIT_CODE` 75: both units have `Restart=on-failure` (the cambox's
  `RestartPreventExitStatus=78` leaves 75 restarting). The hub ends its server gracefully first
  (the dlink leg's `stop()`), the cambox stops its audio thread like a SIGTERM.
- An OFF service starts only its API: hub `run_off` (`/api/status` = `off_status`,
  `/api/version`, `PUT /api/state`, behind the Dante guard; no Dante device, VBAN socket, card,
  WebRTC, levels listener); cambox `run_off` (status + PUT on `status_bind`; no card, UDP 6980,
  button or thread). Off and fine is `health: ok`.
- Who may PUT: hub = the site file's controllers (the `PUT /api/config` allowlist, no proxy
  header). Cambox = loopback (mediabox's machine service relays, the status binds the box) +
  its config's `controllers` (IPv4-mapped peers count as IPv4).
- Every applied change logs one info line with peer, user agent, `X-Dcontroller-User`, from, to
  and the file; refusals warn.

## Tests

`hub/tests/rig_contract_86.rs` (TOML keys, on/off status, mediabox name, every PUT answer on a
real listener, the restart asked once and after the answer, the `main.rs` wiring + unit anchor),
`cambox/tests/rig_contract_86.rs` (config keys, `health_of`, off status, every PUT answer through
the router with a chosen peer), `cambox/tests/lifecycle.rs` `..._86` (a real process: off via PUT
exits 75, restarted it holds nothing and reads off, on brings the card back; no state file = 400),
`rig/src/lib.rs` unit tests.
