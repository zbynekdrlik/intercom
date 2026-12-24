# intercom

The strih/stream intercom: the mix-minus hub (`hub/`, crate `intercom-hub`), the camera box service (`cambox/`,
crate `intercom-cambox`), their shared clock crossing (`audio/`, crate `intercom-audio`), their rig-service contract (`rig/`, crate `intercom-rig`), the phones' picture (`picture/`, crate `intercom-picture`), the shared
VBAN codec (`vban/`, crate `intercom-vban`), the phone PWA's own files (`web/`: worker, manifest, icons), the Leptos web UI
(`ui/`, crate `intercom-ui`, embedded in the hub binary: the cutters' level page and the phone PWA since intercom#48) and the routing TOMLs (`intercom.*.toml`). Split from camera-box on 2026-11-01; start with `docs/HANDOVER.md`.

## Release contract with camera-box

- One workspace version (`Cargo.toml` `[workspace.package]`); every dev->main merge tags `vX.Y.Z`.
  After every merge the FIRST dev commit bumps it (CI's version gate fails otherwise), in three
  files: root `Cargo.toml`, `tray/Cargo.toml` and `tray/Cargo.lock` (the tray is its own workspace).
  A fix raises the last number, a new function the middle one, a big rebuild the first (intercom#123).
- That tag pins camera-box's `intercom-vban` git dependency and the hub release
  `intercom-hub-linux-amd64.tar.gz` (+ `.sha256`): binary, `intercom-hub.service`, the four TOMLs,
  `intercom-tray`, `intercom-picture` + `intercom-picture.service`. Beside it
  `intercom-phone-linux-amd64.tar.gz`: the phones' load for the rig's release test.
- camera-box provisions the boxes (`setup-strih`, `verify-strih` and their `scripts/lib` glue).
  Never change the cambox VBAN wire format, hub UDP 6980 vs OBS 6981 or the `/api/state` fields
  without telling camera-box first.

## Playbook router

- CI / release / version / local test notes -> `.claude/rules/release-ci.md`
- hub mix / VBAN / phones' WebRTC leg / egress / the per-event phone report (`scripts/phone_report.py`) -> `.claude/rules/strih-intercom.md`, `strih-intercom-hub-mix.md`
- the phones' picture (`picture/`, H.264 on the card, the gate, `<video>`) -> `.claude/rules/phone-picture.md`
- the cutters' level sliders (loopback `:8791`, `[[level]]`, `levels_file`) -> `.claude/rules/strih-intercom-levels.md`
- the phones the cutter approves (`phone_access`, `/api/access`, the question window) -> `.claude/rules/phone-access.md`
- the Leptos web UI (`ui/`: the level page + the phone PWA, Trunk -> `ui/dist`, embedded by `hub/build.rs`) -> `.claude/rules/web-ui.md`
- the UI usage log (every control's use, `POST /api/ui-usage`, the summary on `:8791`, the tray menu) -> `.claude/rules/ui-usage.md`
- the rig-service contract v2 (`rig/`, `machine`, `state`, `PUT /api/state` on hub + cambox) -> `.claude/rules/rig-contract.md`
- the camera box service (`cambox/`: mic gate, button, card/6980 lifecycle, package) -> `.claude/rules/cambox-service.md`
- card (ALSA) leg -> `.claude/rules/strih-intercom-alsa-leg.md`
- the hub's Dante device (dstack dlink) -> `.claude/rules/strih-intercom-dlink.md`
- the cameramen's Discord thread (`scripts/discord_thread.py`, mention-only, owner's rule) -> `.claude/rules/discord-thread.md`
