# Full text of `.claude/rules/strih-intercom.md` (kept by `airuleset.py rules-split`)

# strih-snv intercom hub (issue 1345)

> **Split note (intercom#1):** `scripts/setup-strih.sh`, `scripts/verify-strih.sh` and every
> `scripts/lib/strih-*.sh` / `scripts/nginx/*` / `scripts/janus_turn_rest_cfg.py` named below, with
> their tests, live in **camera-box**, which provisions the boxes. This repository ships the hub,
> its unit, the TOMLs and the PWA; change the provisioning side through camera-box.

The strih intercom is migrating off the Windows **VB-Audio Matrix** (a GUI-only static N-1 grid) +
**VDO.Ninja** onto a Rust mix-minus hub on the strih-snv Linux notebook (`hub`), with the hub's own
WebRTC leg for the phones (intercom#42; Janus until 1.9.43) and our own phone PWA. This rule covers
the M1 core (the VBAN leg + engine + converter). Design: issue 1345 comment "Design (main, 19.9.2026)"; the VB-Matrix read-out: issue
1344 comment "VB-Matrix setup READ".

## The workspace crates

- **`vban` (`intercom-vban`)** — the shared VBAN codec, MOVED out of `src/vban.rs` (which
  is now `pub use intercom_vban::*;`). It is the ONE source of truth for the wire format: the
  appliance (`src/intercom.rs`) and the hub both use it, so the 7 camboxes need NO change. Pure
  (only `anyhow`) — it is a path dependency of the appliance, so the root build compiles it, but its
  tests run only in the `intercom-hub` CI job (`cargo test -p intercom-vban`), never the root
  `cargo test`.
- **`hub` (`intercom-hub`, bin `intercom-hub`)** — the tokio + axum daemon (the bkshading
  service skeleton): `matrix` (declarative `Matrix::from_toml`), `engine` (the N-1 mixer), `vban_io`
  (recv/jitter/demux/send), `state` + `http` (`/api/state` + `/ws` + `/api/version`), `status`
  (`/api/status`, below). Its own heavier
  deps (tokio/axum/toml) live only in its manifest, NOT the appliance tree.

## `/api/status` — the hub on the av-rig contract (intercom#69)

dcontroller's Map reads every rig service's `GET /api/status` (airuleset `rules/av-rig-services.md`):
`{app: "intercom-hub", version, run_id, health, problems, links}`, built by
`status::hub_status` from the `/api/state` snapshot (`hub/src/status.rs`; tests
`hub/tests/it/api_status_69.rs`). `/api/state` is unchanged (the snapshot's `in_channels` /
`out_channels` are `#[serde(skip)]`, only for the link direction).

- **Hub health = the hub's own problems only:** lost ticks rising, the mix thread not
  `SCHED_FIFO`, `memory_locked: false`, Dante-leg refusals rising, a picture `last_error` (`warn`; a
  receiver merely between connects is fine), the
  hub's Dante device not running (`bad`). A link's problem stays on its link: a silent cambox is
  normal between events, so it reads `ok` (idle, below) and never colours the hub.
- **Links:** one per participant that holds a connection (not `adapter = "none"`, not a 0/0
  unrouted one like `mbc`), `kind` = the adapter (`dlink` -> `dante`),
  `direction` from the channels (in only = `up`, out only = `down`, both = `both`); the `phones`
  participant becomes one `webrtc` link per phone (`phone-<8 hex>`, `to` = its display name). A link
  is `bad` only when the hub's own end is broken (card absent / a side down, the Dante device
  down). **Idle is ok (2026-12-10, owner: no amber when
  nothing is wrong):** a VBAN leg that never sent since the start, or a cambox silent >
  `LINK_SILENT_MS` (the legacy box sends nothing while muted), reads `ok` with `, idle` /
  `, idle (mic off N s)` in `detail`; only a PROGRAM feed silent > `LINK_SILENT_MS` (5 s) after it
  was flowing warns. **A cambox leg without an address** (its name does not resolve and it was never
  heard since the start = the camera is at the other venue) is `ok` too, `detail` `cam1.lan has
  no address here, never heard` (2026-12-17, dcontroller's Map showed the healthy SNV hub as
  "4 parts down"); a camera that IS heard and any other VBAN output without an address still warn. A rising counter
  (underruns, resyncs, tx_dropped, rate/decode rejects, xruns, pipe refills, pw-cat exits, a phone's
  lost frames) or a connecting phone is `warn`.
- **"Rising" = rose within `RISE_WINDOW` (60 s)** by the process's own `StatusWatch` (last value,
  last rise, rate per key; keys of a phone that left are pruned). A counter's FIRST sight is its
  baseline, so one curl of a long-running hub never warns about an old count; so is a read more
  than 60 s after the previous one (a rise across that gap may be long over). `detail` carries the
  peer address and rx/tx rates (`?` until two reads 1 s apart).
- **`to` and `detail` per the agreement with dcontroller (issue comment 7493270161):**
  - `to` = the participant's optional TOML `map_node` (a name on dcontroller's Map: non-empty, no
    surrounding spaces, else the load fails), default its name. No shipped TOML sets one (the
    converter's `MAP_NODES` is empty; owner 7.12.2026: fohabl's VBAN leg is dead, the FOH program
    comes over `foh_dante`, whose links already name the far-end devices). A new value comes from dcontroller, never guessed.
    `map_node` is `#[serde(skip)]` on `/api/state`.
  - **The Dante leg = one link per FAR-END Dante device**, `id` `foh_dante/<device>`, `to` = the
    device's Dante name exactly (from the live RX subscriptions, `DlinkRxFacet.tx_device`, which
    Dante Controller may have changed; while the hub's device is down, from the declared
    `[[dlink.subscribe]]`, `DlinkState.declared_tx_devices`; with neither, the one participant link
    on its `map_node` / name). dlink exposes no TX subscribers and the leg is input only, so every
    one is `up`. The link ids follow the subscriptions, so they change when Dante Controller moves
    a subscription to another device (and between the declared and the live set when the device
    starts). An RX channel subscribed to nothing holds no connection: no link. A channel of that
    device not `connected` warns its link (`rx 4 (GUIDE) from
    Guide: Tx fail`); the device down stays `bad` on every one and on the hub.
  - `detail` = the leg's line, then ` · <level> dBFS · loss <x>%`, only what the hub measures:
    the level = `level_dbfs` (the input peak; an output-only leg its `out_level_dbfs`), left out
    on a Dante link when several devices share the one participant level; loss = a phone's
    `rx_lost_frames` over its session. Example: `cam7.lan rx 375/s tx 187/s · -18 dBFS`.
  - **`latency_ms` (intercom#73, the contract's number, never text in `detail`)** = a resampler
    leg's fixed `target_frames` in ms, or the Dante latency (`latency_ns`), rounded to 0.01 ms;
    absent from the JSON when unknown (a phone, a leg with no jitter facet yet). dcontroller
    labels the Map's edges with it. Tests: `hub/tests/it/api_status_73.rs`.
- `run_id` = 32 random hex from `/dev/urandom` per process (a change = the hub restarted). A change
  of the hub's or a link's health is logged once (`status: hub health changed` / `status: link
  health changed`); the first read logs `status: hub health`.

## `/api/config` + `/api/schema` + `/api/sources` — dcontroller sets the sliders and the pip (intercom#69)

`hub/src/config_api.rs`, merged into the main listener (`:8790`) in `main.rs`; tests
`hub/tests/it/config_api_69.rs`. The settings half of the av-rig contract.

- `GET /api/config` = `{levels: {<slider>: {db, muted}}, pip: {enabled}}` (`pip` only on a hub
  with listener legs AND sliders: without sliders the pip has no live switch and no stored value at
  start, so a PUT would revert at restart; a stream box reads `{levels: {}}`), `ETag` = a quoted FNV-1a 64 of that JSON (the
  same values, the same tag, also across restarts), `no-store`.
- `PUT /api/config`, in this order: the TCP peer (`ConnectInfo`, never `X-Forwarded-For` /
  `CF-Connecting-IP`) must be a site controller AND the request must carry no proxy header
  (`PROXY_HEADERS`: `Forwarded`, `X-Forwarded-For`, `X-Real-IP`, `Via`, `CF-Connecting-IP`;
  dcontroller connects directly, so a proxy on a controller's host never relays a PUT), else 403
  (logged once a minute per address, IPv6 per /64, `RefusalLog`); the body is read only then,
  at most `MAX_PUT_BYTES` (64 KiB, 413); `If-Match` required (428), a list is fine, `*` and weak tags never match;
  the WHOLE object checked field by field (400 `{"error": "levels.cam3.db -61 is outside -60 ..
  12 dB"}`, `levels.<x> is not a slider`, `... is missing`, `pip ...`; nothing changes); then
  under `Levels::writer` the ETag compared (412 + the current `ETag` when stale), every slider set
  with `Levels::set`, the pip with `set_pip`, the file written with `Levels::save_after_change`:
  exactly the loopback controls' calls and file, so a PUT persists like a slider move and a
  loopback move makes a dcontroller tag stale (pinned by holding the writer lock in the test). Answers
  the applied config + its new `ETag` + `X-Intercom-Saved: true|false` (false = the state file
  write failed; the change holds until the hub restarts). Accepted: a GET reads the atomics
  without the lock, so one during a PUT may mix both (its ETag matches neither: the next PUT gets
  a 412 and reads again); a PUT sets the sliders one by one (one mix block may carry half).
  Logged at info: `config: PUT applied` with `peer`, `user_agent`, `dcontroller_user`
  (`X-Dcontroller-User`), `before`, `after` (both JSON).
- `GET /api/schema` = JSON Schema 2020-12: per slider an object titled with its label, `db` a
  number (`unit: "dB"`, `minimum` / `maximum` = its range), `muted` a boolean; `pip.enabled` a
  boolean. `GET /api/sources` = `{"errors": []}`.
- **The allowlist is a SITE file, never a shipped TOML (the repo is public).** `[hub] site_file`
  (default `/etc/intercom-hub/site.toml`), written per site by camera-box:

  ```toml
  [control]
  controllers = ["10.77.x.y"]   # dcontroller's server(s) at this site, one IP each
  ```

  Read once at start, one line: `config: site file read, ... N controller(s)` / `no site file` /
  `site file refused` (error). Missing, unreadable or invalid = NO controller (every PUT 403).
  Refused: a name, a range, an unknown `[control]` key, and loopback / unspecified addresses (the
  box's nginx and cloudflared reach the hub FROM loopback, so listing it opens the PUT to the
  internet). Other tables are ignored (camera-box's). A change needs a hub restart. Under the unit's
  `ProtectSystem=strict` `/etc` stays readable; the file must be readable by the hub's user (0644).
- The loopback `:8791` controls are unchanged; `/api/state` is unchanged.

## The cambox wire contract (keep byte-identical — never break it)

`src/intercom.rs` is the reference: a cambox **SENDS** its mic as VBAN stream `camN` (stereo PCM16,
48 kHz, our header, port 6980) to its hub at `target:6980`, and **RECEIVES** only packets whose
stream name == its own `camN` on `0.0.0.0:6980` (any other name ignored), playing them stereo. The
hub must speak exactly this: it demuxes incoming `camN` into that participant's jitter buffer
(unknown names dropped), and sends each cambox's mixed **stereo PCM16** output back as stream `camN`
to port 6980 of the address `camN`'s own stream arrives from (issue 1431, below; the TOML `host`,
`camN.lan` on SNV, is only the start-up address). Because the codec is the SAME crate, the bytes are
identical by construction. **The one non-audio packet (intercom#80):** the cutter's remote mic OFF,
a VBAN TEXT `mute` on the camera's return stream to the same address and port 6980
(`hub/src/cambox_mute.rs`, `.claude/rules/strih-intercom-levels.md`); camera-box was told first. An
audio decoder (the in-program intercom, `VbanHeader::decode`) refuses it as not audio.
**The one non-audio packet the OTHER way (intercom#53):** an `intercom-cambox` sends its hub a
VBAN TEXT headset report once a second on its own mic stream name to the hub's VBAN port
(`hub/src/headset_proof.rs`, `.claude/rules/strih-intercom-levels.md` "The headset proof"); the
receive task takes a TEXT packet of a proved camera's stream before `classify_packet`, so a report
is never a `decode_rejects` count on a 1.9.57+ hub (a TEXT packet of any other stream still goes
to the demux as before). camera-box agreed (issue 53 comment 7624945129): it grades only who owns
the card and UDP 6980, never packet contents.

## Each return leg follows its own stream's source (issue 1431, a joint event)

A camera sends to `strih.lan:6980`, so `strih.lan` is the ONE switch of a joint event (the PP
cameras on the SNV strih). The hub therefore sends each `camN` return leg to the SOURCE IP of
`camN`'s own incoming stream, port 6980 (the cambox sends from an ephemeral port and listens on
6980, `src/intercom.rs`), learned per packet. Design: issue 1431 comment 6486486003.

- **`hub/src/return_addr.rs` (pure).** `ReturnAddrs` = one entry per declared VBAN leg
  (`Matrix::vban_outputs`, slot order = the senders'). Current address = the learned one, else the
  resolved TOML host (the START-UP address, used before the first packet). `learn` (a decoded
  packet of the participant's own `in_stream`), `set_configured` (the 60 s DNS refresh: it never
  overrides a learned address), `currents` (the block loop), `states` (`/api/state`). A participant
  exists only when its leg is configured: an undeclared stream stays foreign traffic.
- **The locks.** The receive task keeps a `LearnFilter` (the accepted source IP + a candidate per
  participant) and takes the table's lock only when a NEW source has held for `LEARN_CONFIRM_PACKETS`
  (8 = 21 ms) packets in a row, never per packet: two senders of one stream name alternating never
  move the leg (review round 1). The change is logged after the lock, once per change:
  `leg camN return address <old> -> <new>` (`unresolved` for none). The block loop copies
  `currents()` out of the same lock once per block (it was the `out_addrs` vector before); the
  status tick copies `states()` (plain `SocketAddr`s, serde formats them after the lock). A poisoned
  lock is recovered (`into_inner`), never an empty address list that silences every leg.
- **IPv4 only.** The senders are IPv4 sockets: an IPv4-mapped source (`::ffff:a.b.c.d`, a dual-stack
  `vban_bind`) is learned as its IPv4 address, a real IPv6 source is ignored.
- **`/api/state`:** each leg's `return_addr: {addr, source}`, `source` = `learned` / `configured` /
  `unresolved`; absent on a participant without a leg.
- **Both venue hubs list cam1-7.** `intercom.strih-snv.toml` always did (`camN.lan`, generated, the
  byte-parity pin is unchanged). `intercom.strih-pp.toml` lists the literal `10.77.9.6N` (a camera
  has the same address at both venues; the PP router has no `camN.lan`), the PP shape for every
  camera: the full camera mesh, the cutters and the phones on both ears.
- **N-1 and the sockets are unchanged:** a learned address only re-targets the leg's own
  non-blocking socket; what is mixed into it is still the matrix's.
- **The "never send VBAN to a real cambox while another hub is live" rule holds only while the two
  venue hubs are on separate camera LANs.** An address never expires: a hub keeps sending a leg's
  learned (or start-up) address after the camera moved to the other hub. On separate LANs that is
  an absent neighbour and costs nothing; two hubs that reach the same cameras give double talkback
  (the cambox has no source filter). A silence timeout is no fix: a muted cambox sends nothing and
  still needs its mix. So never run two hubs on one camera LAN.
- **The rig LAN is trusted:** a host sending a steady `camN` stream redirects that leg, as it could
  already inject audio into it.
- **Known limit: a muted cambox sends nothing** (`src/intercom.rs`: it starts MUTED after every boot
  and sends only while unmuted), so a leg learns its address only after the cameraman's first
  unmute. Until then the start-up address is used, which is right as long as the camera keeps its
  fixed `10.77.9.6N` at both venues.
- Tests: `hub/tests/it/return_addr_1431.rs` (the table, the filter, `/api/state`, both TOMLs'
  legs, the PP mesh, the `main.rs` wiring anchor); the PP counts in `deployed_matrix_pp_1412.rs`
  (12 participants / 164 points since intercom#32; camera-box keeps its own
  `test_strih_pp_box_1412.py`).

## The N-1 (mix-minus) invariant — enforced structurally, not by config

For every output channel, the engine sums the routed input channels with gain, EXCLUDING a
participant's own source. This is enforced at TWO layers: the converter never emits a `src == dst`
point (the VB-Matrix data has none — 0 self-routes in 216 points), AND `Matrix::from_toml` REFUSES
any `src == dst` point at load. So a cambox can never hear itself no matter what the TOML says. When
adding/regenerating the matrix, never hand-add a self-route — it will fail to load.

## The converter + the fixture-parity rule

`scripts/vbmatrix_to_intercom_toml.py` parses the VB-Matrix XML into `intercom.strih-snv.toml`
(the checked-in live matrix). Slot roles are DERIVED from the XML's own attributes, not hard-coded:
an active `VBANStreamOut` (`status=1`) makes a slot a `cambox` (cam1..7), else a `program_ref`
(fohabl/lv1/mbc = the stream name minus `-strih`; all three are DROPPED with their points since
intercom#69: fohabl by `DANTE_REPLACES`, lv1 + mbc by `DEAD_VBAN_LEGS`, 0 packets over the 13.12.2026
SNV service); `AMDevice` type 256/4/1 → cutters/speakers/line34;
online VAIO1 → phones; VASIO8 → NOTHING since issue 1439 phase 2 (it was **program_out**, issue 1344,
and `program_monitor` in M1: the strih OBS now takes the console's VBAN program itself, so the converter
drops VASIO8 and its points, `.claude/rules/obs-vban-receive.md` "The strih role").
Per-participant `in_channels`/`out_channels` = the max channel routed (this preserves cam2's 8-ch
input + the cam3 ch-2 asymmetry). Adapters: VBAN legs are live; `phones` is `webrtc` since intercom#42 phase 4 (`janus` from M3a; no
`[janus]` table since 1.9.43, the hub refuses one); `cutters`
(MiniFuse) is the `alsa` card leg since issue 1438 (card ID `M4`, aplay + arecord on the hw PCM, no
PipeWire; `.claude/rules/strih-intercom-alsa-leg.md`; issue 1344 had it on `pipewire`);
`speakers`/`line34` stay `adapter = "none"`.

**PARITY IS PINNED:** `tests/python/test_vbmatrix_to_intercom_toml_1345.py` regenerates from the
fixture (`tests/fixtures/vbmatrix-coconut-today.xml`) and asserts it reproduces the
checked-in TOML BYTE-FOR-BYTE. So whenever the VB-Matrix XML changes (re-read from the Windows
strih), regenerate + re-commit BOTH the fixture and the TOML together:

```
python3 scripts/vbmatrix_to_intercom_toml.py tests/fixtures/vbmatrix-coconut-today.xml \
  > intercom.strih-snv.toml
python3 -m pytest -q tests/python/test_vbmatrix_to_intercom_toml_1345.py
```

Never hand-edit `intercom.strih-snv.toml` — the parity test will go red; edit the converter (or the
fixture) instead.

## NEVER send VBAN to a real cambox while the Windows strih is its live hub

Launching `intercom-hub` against the live rig SENDS VBAN back to the real camboxes (`camN.lan:6980`)
— which would collide with the Windows strih that is still their production hub until the M4
cut-over. So:

- The systemd unit (`systemd/intercom-hub.service`) is installed by `setup-strih.sh` (step 13) —
  enabled, and since issue 1418 STARTED on the strih role when it is not running, right after step 14
  writes the room secret its `LoadCredential` needs (the interkom runs on it since the cut-over); a
  running hub is never restarted by provisioning. `verify-strih.sh`
  item 16 FAILs an inactive hub on the strih role and only reports it on the stream role. (The
  enable-only rule below was the parallel-run contract.)
- **Which routing TOML step 13 installs is a per-box FACT (issue 1361):** `STRIH_INTERCOM_CONFIG` in
  `scripts/strih-boxes/<box>.env` (strih-snv: `intercom.strih-snv.toml`). A second strih
  (Poprad) gets its own `intercom.<box>.toml` + fact line — never an edit of the strih-snv
  file. The fact is shape-checked at load; the file's existence is checked by step 13 itself.
- Never run `intercom-hub` from a dev lane. M1b (the supervisor) does the first live test by
  repointing ONLY dev cambox cam1 at strih-snv via a `/run` env override (`CAMERA_BOX_INTERCOM_TARGET`,
  per the design) — cam2-7 stay on the Windows strih until M4.

## M1b — repointing ONE cambox at the Linux hub (`CAMERA_BOX_INTERCOM_TARGET`)

The cambox root filesystem is READ-ONLY, so `/etc/camera-box/config.toml` cannot be edited to change
the intercom target host. camera-box therefore honours an env override:

- **`CAMERA_BOX_INTERCOM_TARGET=<host>`** rewrites the `target_host` of the resolved intercom config.
  Precedence is **env > `--intercom-target` CLI flag > `config.toml`** — the env is applied AFTER the
  CLI-vs-config resolution in `main.rs`, and logs an `info!` note naming the env var + the new and old
  hosts when it overrides. The pure resolver is `src/intercom_target.rs::resolve_intercom_target`
  (a `None`/empty/whitespace value is a no-op); an empty override is treated as unset (falls through
  to the CLI/config target).

- **The `/run` drop-in** carries that env into the systemd unit without touching the ro root:
  `scripts/lib/intercom-target-dropin.sh` builds the remote bash.
  `INTERCOM_TARGET_DROPIN` defaults to `/run/systemd/system/camera-box.service.d/zz-intercom-target.conf`
  — under `/run` (tmpfs), so a **reboot auto-reverts** to the deployed Windows-strih target.
  - **Set** (repoint cam1 at strih-snv): `intercom_target_dropin_set_cmds strih-snv.lan` prints remote
    text that writes `[Service]\nEnvironment=CAMERA_BOX_INTERCOM_TARGET=strih-snv.lan`, `daemon-reload`s,
    `restart`s camera-box, then reads `systemctl show -p Environment --value camera-box` back and greps
    the var (fails loud if the override did not take). The host is validated (non-empty, no
    whitespace/quote) before any text is emitted.
  - **Clear** (revert to the deployed target): `intercom_target_dropin_clear_cmds` removes the drop-in,
    `daemon-reload`s and `restart`s camera-box.
  - Every emitted statement is `;`-terminated (the `$(...)` trailing-newline-strip gotcha).

This lib is a **supervisor tool** — it is deliberately NOT wired into `recording-e2e.sh` / `rig-mode.sh`.
The supervisor uses it by hand at the M1b live step (repoint cam1, run a cam1 ↔ strih-snv loopback with a
real headset, then clear).

**NEVER repoint cam2-7** at strih-snv before the M4 cut-over — those camboxes are on the LIVE Windows
strih, and a second hub sending VBAN back to them is double talkback.

### The M1b live-loopback recipe (ran 19.9.2026 — what actually worked)

- **Never start the enabled `intercom-hub.service` with the full checked-in matrix while the Windows
  strih is the live hub** — the hub SENDS `camN` to every `vban` participant with `out_channels > 0`,
  i.e. cam1–7. Run the test hub as a TRANSIENT unit on a cam1-only matrix instead: filter
  `intercom.strih-snv.toml` down to participants `{cam1, cutters}` + the points between them
  (a 20-line `tomllib` script), install it as `/etc/intercom-hub/intercom.m1b-cam1.toml`, then
  `systemd-run --unit intercom-hub-m1b --property=DynamicUser=yes --property=Restart=no
  /usr/local/bin/intercom-hub --config /etc/intercom-hub/intercom.m1b-cam1.toml`; `systemctl stop
  intercom-hub-m1b` ends it. The production unit stays `enabled` + `inactive` until M4.
- **Even the cam1-only hub is a SECOND sender of stream `cam1` into cam1:6980** (the Windows VB-Matrix
  keeps sending its own `cam1` mix) — cam1's receiver has no source filter, so its headset audio is
  interleaved/garbled for the duration. Keep the window short: start the hub right before the
  drop-in `set`, stop it right after the `clear`.
- **cam1's intercom mic starts MUTED** (`src/intercom.rs`: `muted = AtomicBool::new(true)`, toggled by
  the physical power button via evdev). For a hands-off test, FIRST verify `loginctl show-logind |
  grep HandlePowerKey=ignore` on the box (provisioning sets it; without it a KEY_POWER would power the
  box off), then inject one synthetic press on the ACPI node: a 24-byte `input_event` `(EV_KEY=1,
  KEY_POWER=116, 1)` + `EV_SYN`, then `(…, 0)` + `EV_SYN`, written to `/dev/input/event1` with a
  python3 `struct.pack("llHHi", …)` one-off (python3 exists on the boxes; no evemu). The journal
  confirms `🎤 Microphone UNMUTED (via /dev/input/event1)`. The `clear` step's camera-box restart
  re-mutes by construction — no second injection needed.
- **What "live" looks like:** hub `/api/state` (`:8790`) for cam1 → `rx_packets` climbing at cam1's
  `send` rate (375 pkt/s = 128 mono frames/pkt at 48 k), `last_rx_age_ms` ≈ 1, `level_dbfs` ≈ −50
  (room/headset floor, −120 = silence), `tx_packets` at 187.5/s (256-frame blocks); cam1's
  `Intercom: recv N pkt/s` rises by the hub's tx rate over the Windows-only ~466 pkt/s. A hub `tx`
  far below 187.5/s at 0 % CPU + an `overruns` storm = the block loop is BLOCKING on something
  (19.9.: a per-block DNS lookup — destinations are now resolved once, off the hot path).
- The cambox headset ADC runs ~+540 ppm against the hub's timer (cam1 `capture 48026 samp/s`) —
  without a per-stream rate handling that was one 128-frame overrun every ~5 s. Since issue 1461 the
  VBAN leg's resampler follows it (its clamp is +-1000 ppm) (see "VBAN legs" below); past the clamp
  the rest is counted as resyncs.
- **Put cam1 BACK on main's release build the moment the test ends** (`CAMERA_SET=cam1
  scripts/deploy-fleet.sh` with no `--run` = main's latest artifact). The M1b test needs the DEV
  build on cam1 (the env override is not in the release yet), but a single box left on a dev build
  makes the release PR's Full-path E2E REFUSE at the camera-box version-parity gate (`!! GATE FAILED:
  1 active box(es) are NOT on the pinned main camera-box`, 19.9.2026 PR 1348) — the auto-align only
  heals a UNIFORMLY-stale fleet, never a MIXED one. Restoring cam1 is part of the test's cleanup,
  same as the drop-in `clear` and the hub `stop`.

## M2 — the local PipeWire audio bridge (issue 1344, DONE)

> **Issue 1438:** the cutters left PipeWire: both TOMLs put them on the `alsa` card leg
> (`.claude/rules/strih-intercom-alsa-leg.md`). The pw-cat paths below stay as the hub's `pipewire`
> adapter (a `program_out` sink, none deployed since 24.10.2026, and the cutters' rollback).
>
> **Issue 1440 (history from here on, for strih-snv):** a strih box whose facts declare the program
> VBAN and whose TOML has no `pipewire` participant has NO PipeWire: setup step 12 pins it out and
> purges it, step 13's hub drop-in drops the `pipewire` group + runtime env (the DynamicUser decision
> below then reads: the operator user and the card's `audio` group only; the HDMI leg that read
> `~/.Xauthority` went in intercom#85). strih-pp left this section's graph on 24.10.2026: lv1 sends
> it `strih-obs` straight into OBS (issue 1439), its TOML has no `program_out`, and the same
> condition purges it (`.claude/rules/strih-pipewire-purge.md`).

The last VB-Matrix function the strih-snv notebook lacked: local audio I/O. Two directions behind one
`pw-cat` supervised-child shape (the bkshading gphoto2 rationale — no libpipewire FFI, so the whole
hub stays CI-buildable; a native `pipewire-rs` impl is a later 2nd impl of the SAME
`LocalAudioSink`/`LocalAudioSource` trait). Design: issue 1344 comment 5750031080, Prístup 1.

### Root cause (corrected 20.9. — the OBS program is a NETWORK stream, not the MiniFuse)

On Windows the OBS program source `ASIO zvuk` = VB-Matrix slot **VASIO8**, fed by `VBAN8`
(`fohabl-strih`) + `VBAN64` (= `VBANStreamIn index=9` = **`lv1-strih`**), both unity ch1/2 — the
mastered program mix from FOH. The **MiniFuse is NOT the program source**: its ASIO inputs feed only
the operator TALKBACK mic. So on Linux the hub (which already receives `fohabl-strih` on :6980 and
silently dropped it in M1) writes the summed program mix to a `strih-program` null sink OBS captures
via `strih-program.monitor`; the MiniFuse capture feeds the operator talkback into the N-1 mix.
(Prístup 3 "OBS captures the MiniFuse directly" was REJECTED — it would put the mic on the program
bus.)

**Follow-up (20.9.2026 live diagnosis, issuecomment-5751113173): `strih-program.monitor` itself is
NOT pulse-visible on Ubuntu 26.04 pipewire.** Live-verified: `support.null-audio-sink` created via
`context.objects` never gets a `pulse.monitor` mapping on this box (`pw-dump` shows `pulse.monitor =
None`), so OBS's `pulse_input_capture` enumeration never lists `strih-program.monitor` and binding it
reads digital silence — even though `pw-cat --target strih-program.monitor` captures the real audio
fine (only OBS/libpulse can't see it). The fix: a SECOND pipewire.conf.d drop-in
(`strih_pipewire_program_loopback_conf`, installed alongside `strih_pipewire_program_sink_conf` in
setup-strih step 12) loads a `libpipewire-module-loopback` that captures the `strih-program` sink's
OUTPUT (`node.target = "strih-program"`, `stream.capture.sink = true`, `node.passive = true`) and
republishes it as its own node, `strih-program-source`. That node's `media.class` MUST be plain
`"Audio/Source"` — NOT `"Audio/Source/Virtual"` (proven live: with `Virtual` OBS enumerates the
source in its device list but its capture stream never links, silence; plain `Audio/Source` links
correctly). `scripts/strih_scenes.py`'s `AUDIO_MONITOR_DEVICE` binds `strih-program-source`, not
`strih-program.monitor`, and OBS must be RESTARTED after `strih-program-source` first exists —
OBS enumerates PipeWire audio devices only at its own startup. The `ASIO zvuk` input must also be a
scene item in EVERY declared operator scene (`ensure_program_audio_in_every_scene`, wired into
`bootstrap()`), not just the one it was created in — OBS only plays a scene item's audio while its
owning scene is active, so a single-scene seed silences program audio on every camera cut (the
original migrated collection had it in all 7 program scenes).

### The two directions (`hub/src/local_audio.rs`)

- **EGRESS — `program_out` (a `pipewire` participant, role `program_out`):** declares
  `pipewire_target = "strih-program"` + `source_streams` (the VBAN streams routed into it —
  `fohabl-strih` + `lv1-strih`). The engine SUMS those streams into the participant's output via the
  matrix points (no new mixing code — the existing `program_ref` → `program_out` points do it); the
  block loop feeds `output.interleaved(program_out)` to a supervised `pw-cat --playback --target
  strih-program` child (`PwCatSink`), through the pipe fill controller of issue 1401 (the stdin
  pipe is measured before every write and every ~1 ms between them, primed to 2 graph quanta,
  held at the start until pw-cat reads, then held at 1792 frames by the resampler (issue 1461); see "VBAN legs", the
  egress bullets).
- **INGRESS — the talkback (`cutters` becomes a `pipewire` participant with `pipewire_source`):** a
  supervised `pw-cat --record --target <MiniFuse pro-input node>` child (`PwCatSource`) frames its
  stdout into blocks pushed into the `cutters` `JitterBuffer` the engine already pops — so the
  operator talkback reaches the camboxes with NO engine change (mirrors how the phones-room thread
  pushes the phones' mics into theirs).
- Both children are SUPERVISED (spawn/exit logged, respawn with an exponential `restart_backoff`
  1→30 s, forever) on their OWN OS thread (blocking stdin/stdout), never blocking the tokio runtime;
  rx/tx block counters ride each participant's `/api/state` `local_audio` facet.
- `Matrix::from_toml` validates: AT MOST ONE `program_out` (must be `pipewire` + a `pipewire_target`
  + non-empty `source_streams`, each a received VBAN `in_stream`, none colliding with a cambox
  stream); any OTHER `pipewire` participant needs a `pipewire_source`.

### The converter + the OBS input

`scripts/vbmatrix_to_intercom_toml.py` maps VASIO8 → `program_out` (pipewire, target strih-program,
`source_streams` DERIVED from the points feeding it) + the MiniFuse (AMDevice 256) → `cutters`
(pipewire, `pipewire_source`). The byte-parity fixture test is regenerated in the SAME commit.
`scripts/strih_scenes.py` gets the ONE allowed create in update-only mode: if the OBS `ASIO zvuk`
input is missing or is the un-creatable `asio_input_capture`, it is created/replaced as
`pulse_input_capture` on `strih-program-source` (the loopback republish node, see the follow-up
above — NOT `strih-program.monitor` directly) KEEPING the name (`audio_input_action` +
`seed_program_audio_input`; `--audio-input-kind` reads it back for verify). The MiniFuse capture
node name in the converter (`_MINIFUSE_CAPTURE_NODE`) is case-sensitive: the real ALSA node is
UPPERCASE `ARTURIA` (confirmed live against `wpctl status`) — a lowercase/title-case mismatch reads
as a missing device to the hub.

### Provisioning + the DynamicUser decision (setup-strih step 12)

Step 12 installs the operator-session `strih-program` null sink
(`~/.config/pipewire/pipewire.conf.d/strih-program.conf`) + the loopback republish source
(`~/.config/pipewire/pipewire.conf.d/strih-program-loopback.conf`, `strih_pipewire_program_loopback_conf`
— see the follow-up above) + a WirePlumber rule pinning the MiniFuse to its pro-audio profile @48 kHz
(the **intercom-hub audio drop-in** is written by step 13 with the hub since issue 1439). The old fail-loud
`STRIH_LX_AUDIO_WIRED` flag is REMOVED — `verify-strih.sh` derives the audio verdict
(`strih_lx_program_audio_verdict`: sink present + OBS input pulse_input_capture + hub program-rx,
FOH-live level is a supervisor NOTE).

**DynamicUser decision:** the M1 hub ran `DynamicUser=yes` (no local resources). A `pw-cat` child
must reach the OPERATOR's PipeWire session, but a dynamic uid cannot traverse the operator's `0700`
`/run/user/<uid>` to reach `pipewire-0`. So step 12's drop-in
(`/etc/systemd/system/intercom-hub.service.d/10-local-audio.conf`) OVERRIDES `DynamicUser=no` +
`User=<operator>` + `XDG_RUNTIME_DIR=/run/user/<uid>` + `SupplementaryGroups=audio pipewire render`
+ `After=user@<uid>.service` (in the drop-in's `[Unit]` section: systemd ignores it in `[Service]`, issue 1412) + `ProtectHome=read-only`, so the hub (and its pw-cat children) run in
the operator's audio session. Rejected alternatives: a `systemd --user` unit (changes the enable-only
install + the #1345 provisioning contract) and a sidecar (a 2nd process + IPC socket). The base
`systemd/intercom-hub.service` is unchanged except a comment; the VBAN-only M1 hub still runs under
DynamicUser without the drop-in. **Supervisor live steps:** confirm the MiniFuse capture node name
against `wpctl status`, restart the operator PipeWire/WirePlumber for the sink to appear, and do the
FOH-live level acceptance.

## 24.9.2026 production audio fix (issue 1345, design comment 5813703805)

What was wrong live, and how the code now handles it. Read this before touching `vban_io`,
`local_audio` or the converter.

- **The operator heard nothing.** On Linux the `cutters` were capture-only. Now any pipewire
  participant that is not the `program_out`, has `out_channels > 0` and a `pipewire_target` gets its
  own `pw-cat --playback` sink fed from its OWN N-1 output bus.
  - Wiring: `Matrix::local_outputs()` → `local_audio::spawn_local_sink`, the same supervision as
    the program sink. The cutters share one `local_audio` stats facet: rx comes from the capture,
    tx from the sink.
  - The converter emits `pipewire_target = alsa_output.usb-ARTURIA_MiniFuse_4-00.pro-output-0`
    plus `pipewire_channel_map = "AUX0,AUX1,AUX2,AUX3"`.
  - The MiniFuse is a pro-audio node with 6 ports `playback_AUX0..5`. A 4-channel pw-cat stream
    without `--channel-map` defaults to `FL,FR,RL,RR` and never lands on the AUX ports.
  - Capture is unaffected: WirePlumber links `capture_AUX0/1` → `pw-cat:input_FL/FR` by order
    (live `pw-link -l`).
- **The capture ring.** The MiniFuse drives the graph at quantum 1024 (`clock.quantum 1024`, ALSA
  `period-size 1024`), so `pw-cat --record` delivers 1024-frame bursts. The generic 2048-frame,
  no-prefill `JitterBuffer` spliced ~8×/s.
  - The 24.9. fix was `JitterBuffer::local_capture(32 blocks, 2048)` (prefill, whole silent
    blocks, overrun back to the target). Issue 1461 replaced it with the resampler leg (the card
    capture in lane 1, the phones in lane 2) and deleted the ring.
- **`pw-cat --latency` takes SAMPLES or a time unit, never `N/rate`.** `--latency 256/48000` is
  rejected (`bad latency value … (bad unit)`) and ignored. `--latency 256` with `--rate 48000`
  gives `node.latency = "256/48000"`.
  - This was proven with an UNLINKED probe stream (`--target 0`, `timeout 2`), which is harmless on
    the live graph.
  - **The capture child asks the graph quantum, 1024, never less** (`PW_CAT_RECORD_LATENCY_FRAMES =
    PW_GRAPH_BURST_FRAMES`, owner accepted 25.9.2026). A request below the MiniFuse period pulls the
    WHOLE graph down to it. At `--latency 256` the graph ran quantum 256 while the MiniFuse playback
    ran period 1024, and the cameraman sounded robotic in the operator headphones. The
    `51-strih-quantum-1024.conf` min-quantum floor (setup-strih step 12) is the second guard. See
    `.claude/rules/strih-linux-provisioning.md` "The MiniFuse period + graph quantum 1024".
  - Argument checks that happen before the connect (such as `--channel-map` vs `--channels`) can be
    probed with `PIPEWIRE_REMOTE=<bogus> XDG_RUNTIME_DIR=/tmp/x pw-cat …`: a bad map fails with
    `channels and channel-map incompatible` before `pw_context_connect`.
- **Talkback gain.** `TALKBACK_MAKEUP_DB` (converter, +12 dB) is added to every cutters →
  phones/camN point. Tune it ONLY there, and regenerate the TOML.
  - Changing the TOML also changes the strih-snv golden sha (`tests/fixtures/strih_box_1361/strih-snv.golden`,
    `section intercom-toml`). Update that sha in the same commit.
  - Check it with `bash tests/fixtures/strih_box_1361/render.sh <root> strih-snv | cmp - <golden>`.
- **Stale streams.** Once a stream has had no packet for > `STALE_STREAM_MS` (500 ms), it stops
  counting underruns, and its `level_dbfs` reads -120. A muted cambox used to add 187 underruns/s
  forever and show its last level.
- **Mono camboxes.** The camboxes send MONO VBAN (`channels = 1`). A buffer built with
  `.with_min_channels(in_channels ≥ 2)` copies ch1 into ch2 (ONLY ch2, never padding up to 8
  channels, which would count as short). Without that, a cam came out left-only and 6 dB down in
  the phones' stereo→mono average.

## VBAN legs — fixed target fill + the resampler (issues 1401 + 1461)

Owner: short dropouts in the strih program audio. The old VBAN buffer (`JitterBuffer::new`) had no
target: it popped whatever was queued and zero-padded a short block, so a packet a little late
against the 5.33 ms hub block wrote a zero-padded block into the mix (single underruns every
2-15 min on `fohabl`, a clean network). Read this before touching `vban_jitter`, `vban_io`'s
`JitterBuffer`, `inputs`, `asrc`, `block_clock`, `mix_thread`, the block loop's late-tick
handling, or the status line. The decisions are on issue 1401 (comments 5977982465 and, for the
catch-up and the real-time thread, design 5980775411; for the starvation-only pipe refill and the
derived caps, design 5981457044) and issue 1461 (design 6376769274: the resampler at every
crossing, fixed targets; the map of every audio path is `.claude/rules/audio-clock-map.md`).

- **Who gets which buffer (`inputs::input_buffers`, tested on the deployed TOML).**
  - `ADAPTER_VBAN` -> `JitterBuffer::vban_leg_at` (a resampler leg, `BufferKind::VbanLeg`). Its
    FIXED target is the participant's TOML `target_ms` (rounded up to whole hub blocks by
    `vban_jitter::target_frames_from_ms`, read at start only), else the default: a cambox
    `VBAN_TARGET_BLOCKS` = 3 = 16 ms, a program feed (fohabl / lv1 / mbc)
    `VBAN_PROGRAM_TARGET_BLOCKS` = 7 = 37.3 ms (the FOH sender's 27.6 ms gap + a block + half a
    burst). The issue-1401 adaptive target (6..12 blocks, following the gaps) is gone: it moved
    the program latency while running.
  - The cutters' local capture (the card's `arecord`, or a `pw-cat --record`) ->
    `JitterBuffer::card_capture` (`BufferKind::CardCapture`): the SAME resampler leg, since the
    card crystal is a foreign clock too. Target `target_ms` or `CARD_CAPTURE_TARGET_FRAMES` 2048,
    cap the 32 blocks the capture ring had. The 2048 are two `pw-cat` bursts; the deployed
    `arecord` delivers 256-frame periods, so a smaller `target_ms` (3-4 blocks) is likely enough
    once its live jitter is read.
  - the phones -> `JitterBuffer::phone_capture` (`BufferKind::PhoneCapture`, issue 1461 lane 2;
    `janus_capture` until 1.9.43): the same resampler leg, target `target_ms` or 2048 (42.7 ms),
    cap 32 blocks; fed by the phones-room thread's sum of the mics.
  - Everything else (no ingress) -> the plain `new`.
  - Every cap is DERIVED, never typed (design 5981457044): `vban_cap_blocks(target)` = target +
    `CATCHUP_MAX_BLOCKS` (4) + 1 (the current tick) + `VBAN_CAP_HEADROOM_BLOCKS` (1): a cambox 9,
    a program feed 13. What arrives while the block loop runs up to four ticks late never trims a
    leg.
  - `JitterBuffer::kind()` says which; `network_stats()` is `Some` for both resampler kinds.
- **The policy lives in the std-only `vban_jitter::NetworkFill`** over the std-only `asrc`
  module (frame counts only; the buffer moves the samples):
  - prefill to the target plus the resampler's 15-frame history (`ASRC_HISTORY`). EVERY prime,
    the re-prime after an underrun included, starts exactly there and drops the overshoot, the
    oldest audio (the `PacedRing` precedent);
  - each pop renders ONE 256-frame block from a fractional read point (`asrc::ReadPoint`:
    position + ratio) with `asrc::render`: a Kaiser-windowed sinc (the `fir.rs` taps, beta 10),
    32 taps x 128 phases, linear interpolation between phases, every phase row DC gain 1, phase 0
    the identity. It consumes `block x ratio` input frames; the fraction carries over. The 16-frame
    look-ahead comes out of the underrun margin, not on top of the latency;
  - the ratio (`asrc::RateControl`): every packet is reported with its arrival time on the hub's
    clock (`NetworkFill::note_arrival`; `Instant` is `CLOCK_MONOTONIC`, the grid's clock) and the
    frames arrived so far. 1 s bins of those points feed a least-squares slope over 64 s = the
    sender's rate. Timing each packet itself (never sampling the arrival count at the pops) keeps
    the packet granularity out: a cambox's 128-frame packet every half pop aliased into a ~50 s
    sawtooth and a +-12 ppm wobble when the count was sampled at the pops (lane 1's first cut).
    The ratio follows the fit at 5 ppm/s (250 ppm/s until it first arrives, the acquisition after
    a start: at 5 ppm/s a 500 ppm sender walked ~1400 frames past the target). The first fit
    comes 4 s after the first packet. A phase term acts only when the 1 s mean depth leaves +-1/4
    of the target, then brings it back to +-1/8 (a Schmitt trigger: a depth a clock step pushed
    out otherwise parked on the band's edge where the jitter poked it out again). Clamped to
    +-1000 ppm (`ASRC_MAX_PPM`; the design said +-500, review round 1 raised it: cam1's headset ADC
    measured +540 ppm and would have been cut every ~13 min);
  - the arrival time is taken BEFORE the jitter lock (`push_at(&audio, arrived)` in the receive
    task, the card leg and the pw-cat capture), so the time a push waits for the hub-mix thread
    never enters the fit. The polyphase table is built when a leg is constructed
    (`asrc::warm`), never on the real-time thread. A fanned mono packet renders ch1 once and copies
    it; the coefficients are computed once per frame for all channels (`asrc::render_planar`);
  - after the prime the depth is never trimmed or padded: an underrun = ONE whole silent block and
    a re-prime to the SAME target; above the cap ONE counted resync to the target
    (`NetworkFillStats::resyncs`, the buffer's `overruns` counts it too). Both also restart the
    arrival series (whatever ran the leg dry, or overran it, is a step in it that would bend the
    64 s fit for a minute); the ratio is kept. A stall (> 500 ms) restarts it the same way;
  - a LOST HUB TICK (the part of a late wake beyond the four ticks the block loop runs late):
    `skip_missed` reads past it exactly as its pop would have (the read point advances by
    `missed x block x ratio`), so the latency stays; only a fill that would then sit more than half
    a block under the target gives up just what lies above that floor;
  - a lost packet shifts the arrival series by its frames; the fit's bias while that step crosses
    the 64 s window integrates to those frames, so it gives them back (reasoned, not benched; a
    loss long enough to run the leg dry restarts the series anyway, which the bench does cover).
- **Underruns, mutes, stalls (`vban_io::JitterBuffer`).**
  - A VBAN leg's ran-dry pop is PENDING. It is counted as an underrun at the next packet only if
    that packet continues the stream (within `STALE_STREAM_MS`).
  - A cambox sends only while unmuted (`src/intercom.rs`), so a mute is not an underrun.
  - A packet after a stale gap counts one STALL, drops the old tail (never replayed ahead of the
    fresh audio) and re-primes.
  - A packet with a different channel count also restarts the leg.
- **Observability.**
  - `/api/state`, every resampler leg (VBAN and the card capture): `jitter: {target_frames (fixed),
    depth_frames (1 s mean pre-pop depth ahead of the read point), depth_min_frames, rate_ppm (the
    ratio, 0.1 ppm), rate_fit_ppm (the last fit; null before the first after a (re)start; past
    the clamp it says how far), asrc_phase_frames (the last second's mean depth minus the target),
    resyncs, stalls, primed}`. No servo or adaptive field is left. A ran-dry or restarted leg
    clears its depth numbers, so no stale second shows.
  - The 1 s mean depth rides the packet / pop phase by up to one packet (or one block for bursts
    longer than a block), so `asrc_phase_frames` wanders by that much inside the band; the true
    latency does not move.
  - The hub-level `caught_up_ticks`, `lost_ticks`, `mix_thread_sched`.
  - The status line is `underruns=<sum>(<worst leg>) overruns=<sum>(<worst leg>)
    [stalls=<sum>(<worst program leg>)] [lost=<n>] [tx_dropped=<sum>(<worst leg>)]
    [resyncs=<sum>(<worst leg>)] ... [asrc=<leg>:rate_ppm=+0.5:asrc_phase_frames=-3.0:underruns=0:resyncs=0]...`,
    one `asrc=` group per resampler leg that is playing now (primed; a muted cambox is left
    out). The total still leads, so a
    `underruns=(\d+)` parser keeps working. Built off the real-time thread like the rest.
- **The program audio delay is fixed** (computed, see `.claude/rules/audio-clock-map.md`): the
  program-feed target 37.3 ms, plus on a hub-fed strih the pw-cat pipe held at 1792 frames (37.3 ms)
  by the egress resampler (+ its 16-frame look-ahead; none deployed since strih-pp went obs-vban). Re-check any sync offset on that OBS input once after a hub deploy.
- **Supervisor live check after a hub deploy (lane 1):**
  - `curl -s http://strih-snv:8790/api/state` -> the `fohabl` participant: `jitter.primed: true`,
    `target_frames` 1792 (a cambox 768, the cutters 2048), `rate_ppm` settled within a minute at
    the sender's rate (the FOH desk measured +0.5 ppm) and then moving by tenths only,
    `asrc_phase_frames` inside +-448 (a quarter of the target), `resyncs` 0, `depth_min_frames`
    well above 256 + 16.
  - The status line: `underruns=` flat, no `resyncs=`, no `stalls=` unless a sender really
    stopped, no `lost=`, one `asrc=` group per live leg.
  - A sender past 1000 ppm reads `rate_ppm=+1000.0`, a larger `rate_fit_ppm`, and counted
    `resyncs` (the clamp).
- **The egress: a fill target on every pw-cat pipe, one non-blocking socket per VBAN destination
  (design comment 5979128757, live findings 5979008527 + 5979112926, 4.10.2026).** The "extreme"
  chopping after a production was the egress, not the ingress.
  - **pw-cat pipes ran EMPTY.** pw-cat raw playback `fread`s a whole graph quantum (1024 frames)
    from stdin inside its process callback. The hub wrote exactly one block per tick, at exactly
    the consumer's rate, so a pipe only ever held its start-up backlog. Every block the hub did not
    write (16929 missed ticks, a full egress queue) drained it for good; below one quantum every
    cycle blocked and xrunned (ERR ~50/s on the program sink AND the cutters' MiniFuse cans, the
    pipe 0 bytes in 9 of 10 reads) until a hub restart.
  - **The guards (`pipe_fill::pipe_fill_plan`, last resort).** Before each block
    `local_audio::PipeFillWriter` (the one `PwCatSink` for both sinks) reads the pipe fill with
    `FIONREAD` on the write end (`pipe_fill_bytes`, the hub's direct `libc` dependency; bytes per
    frame = channels x 2). A STARVED pipe under one hub block -> top up with silence to
    `PIPE_TARGET_FRAMES` (2 quanta = 2048 frames, 42.7 ms), then write the block. Above
    `PIPE_HIGH_FRAMES` (target + 2 quanta = 4096) -> drop the block (a trim). A drained pipe costs
    ONE short silent gap, not continuous chopping. Since step 2 neither fires in a healthy run (see
    the resampler below).
  - **Starved = under one block for a whole hub period (hub step 4, design 5981457044).** The
    `starved` flag of `pipe_fill_plan` is set by `PipeFillControl`: for the prime, or when the fill
    read under one block on EVERY reading (the 1 ms samples and the pre-write readings) for at
    least one hub period (5.33 ms, from the pipe's sample rate: `PipeFillControl::new(rate)`,
    `PipeFillWriter::new(pipe, channels, rate)`). A reading of one block or more ends the run, so
    does a top-up; a plain write does not, since a pw-cat blocked in its read swallows each block
    at once and a really starved pipe reads ~0 on every reading. One low reading is a momentary
    low: two pw-cat reads in a catch-up gap with the burst about to arrive. Step 3's one-reading
    guard filled exactly that with ~40 ms of silence, 15 times in 57 stalls at 24 ms on the cans;
    now 0 up to 24 ms.
  - The first write after a spawn reads 0 and gets the same top-up, but it is the PRIME: logged at
    info, not counted as a refill. A refill (a pipe that drained under a running pw-cat) logs one
    warn line `pipe ran low — topped up with silence`; a trim is debug only. Both restart the
    rate fit's series, like an underrun / resync on a VBAN leg, and a refill re-primes (issue
    1461): the start hold again until the reader's next read, so the catch-up blocks behind a stall
    never leave the pipe a prime deeper.
  - **Egress step 2 (ROZHODNUTÉ 5979509439 + 5979627274, design question 5979620130) + issue 1461
    lane 2 (design 6376769274): a fixed start depth and the resampler.**
    `pipe_fill::PipeFillControl` (pure, clocked in ns by the caller) plans every write: the guards,
    the start hold, and what the resampler renders; `pipe_fill::EgressQueue` holds the samples.
    - **Start hold.** pw-cat reads nothing until its stream runs, and the hub kept writing on top
      of the prime (62-85 ms, different after every restart). Until the fill first DROPS after the
      spawn, a block that would take the fill above `PIPE_TARGET_FRAMES` is dropped (`StartHold`,
      counted in `pipe_start_holds`, a debug line). pw-cat's first read therefore always finds
      exactly the prime: the target + the prime's own block, 2304 (the top-up's silence also
      covers the 16 frames the first rendered block falls short of a block).
    - **The crossing is the resampler (issue 1461).** The cans' sink is clocked by the card's
      crystal, a hub `program_out` sink by its PipeWire
      driver. Issue 1401 held the pipe with single-frame drops / repeats (`pipe_drift_servo`,
      `stretch_interleaved`, deleted). Now the hub blocks queue in hub frames and each write renders
      as many reader-clock frames as the queue holds from a fractional read point
      (`asrc::render_interleaved`, lane 1's 32-tap x 128-phase Kaiser sinc), so a write is 255,
      256 or 257 frames because the ratio says so, never a frame cut or repeated. The ratio is an
      egress `asrc::RateControl::egress`: every detected read (a fill drop between two readings,
      timed at their middle) is a point of the reader's consumed frames (written minus the fill)
      on the hub's clock; the 64 s least-squares slope is the reader's rate, the ratio its inverse,
      followed at 5 ppm/s (250 ppm/s until first reached), +-1000 ppm. The reads that only fill
      aplay's own buffer (the spawn's burst, an xrun's refill) are not points. A phase term acts
      only while the 1 s time-weighted fill sits outside a quarter of the leg's fixed latency (the
      setpoint plus aplay's own buffer: 448 for pw-cat, 480 for aplay, whose period reads ride
      +-128 plus a spawn's +-128 phase) and then brings it back to an eighth.
    - **The depth is the TIME-WEIGHTED fill, never the pre-write readings.** pw-cat takes four
      hub blocks at once. Between two read/write phase crossings the pre-write readings repeat the
      same four values, so a drift reached them only as a whole-block (256-frame) step at each
      crossing (design question 5979620130). So the sink thread waits with
      `recv_timeout(PIPE_SAMPLE_INTERVAL)` (1 ms) and reads the pipe (`sample_fill`) when no block
      came, about 1000 `FIONREAD`s a second per sink (accepted). Each block's depth is the
      trapezoid mean of the readings since the last block; the same readings time the reads.
    - **Setpoint = the depth the hold leaves.** `pipe_setpoint(block)` = target + block - quantum
      / 2 = 1792 frames (37.3 ms), derived in code: the prime minus half a quantum, the
      time-average over a read cycle. One spawn starts at 1664..1920 (+-2.7 ms) depending on where
      pw-cat's first read falls inside a hub block, inside the dead band, and KEEPS that depth for
      its run (the issue-1401 servo walked it in; the design's phase term acts only outside the
      band). aplay (`pipe_setpoint_for(256, 256)` = 640): its prime adds the ALSA buffer + the
      period it holds LESS the one read it keeps taking in step with the hub
      (`prime_reader_frames`), so the pipe rides 512..768 around 640 from the start (with the
      whole buffer added it started a read deeper, 896, and the servo walked it down). The
      resampler's queue adds its 16-frame look-ahead (0.33 ms) to every egress.
    - **A dead pw-cat during the hold is noticed (review round 1).** The hold writes nothing, so no
      write gets the `EPIPE` that respawns a dead child, and `FIONREAD` keeps answering after the
      reader closed. Every reading therefore first asks `pipe_reader_gone` (a timeout-0 `poll` on
      the write end; Linux reports `POLLERR` once the pipe has no reader) and returns
      `BrokenPipe` naming the reader (`PipeFillWriter::with_reader`: `aplay` for the card leg,
      `pw-cat` otherwise), so the sink thread respawns.
    - Measured on the two-clock benches (`tests/it/egress_servo_1401.rs`, frame counts, pw-cat at
      quantum 1024 vs 256-frame hub writes on tokio's ms-rounded wakes, the true depth from exact
      event times; `tests/it/aplay_pipe_bench_1424.rs`, aplay; dev1 24.10.2026):
      - pw-cat: 0 trims, 0 refills, 0 starved reads in every 1 h run at 0 / +-50 / +-200 ppm; the
        ratio within 0.5 ppm of the sink; the true depth within 133 of 1792 (the spawn's phase plus
        the walk before the first fit), the measured within 140; 16 connect delays: first read =
        the prime every time, each spawn's depth the same at 10 s and at the end (within 20);
      - aplay (the card; the HDMI leg until intercom#85): the ratio within 4.6 ppm (the 1 ms
        readings place the period reads with a bias that turns with the read/write phase), the depth
        within 183 of 640, no refill, trim or xrun at 0 / +-50 / +-200 ppm, connect 0..200 ms,
        15..26 ms stalls;
      - a 997 Hz tone through the real `PipeFillControl` + `EgressQueue` (`egress_asrc_1461.rs`):
        every 50 ms window under -80 dB THD+N at 0 / +-50 / +-200 ppm and a 100 ppm step, both
        readers (the issue-1401 servo: 7..256 windows at -29 dB).
      - CPU (dev1, `-C opt-level=3`, load ~7): the card leg's 6 hw channels 107 us per 5.33 ms
        block (2.0 % of one core, on the `alsa-play` thread, not the mix thread), a 2-channel aplay
        or pw-cat pipe 37 us (0.7 %), the phones' ring 12 us per 20 ms pop.
  - The `local_audio` facet adds `pipe_refills`, `pipe_refill_frames`, `pipe_trims`, the last
    `pipe_fill_frames` (measured before the last write; it rides pw-cat's quantum reads, from the
    held depth - 640 to the depth + 384, so never judge the depth from it), `pipe_start_holds`,
    `pipe_rate_ppm` (the resampler's ratio, hub frames per written frame: a fast sink reads
    negative), `pipe_rate_fit_ppm` (null before the first fit after a spawn or a guard),
    `pipe_asrc_phase_frames` (the last second's depth minus the setpoint), `pipe_depth_frames` (the
    1 s time-weighted mean) and `pipe_setpoint_frames` (1792 / 640). `tx_blocks` counts written
    blocks only. The issue-1401 `pipe_servo_drops` / `pipe_servo_repeats` are gone.
  - **VBAN send: one `VbanSender` per output slot, each socket non-blocking.** Packets to a cambox
    that is off wait in its unresolved ARP neighbour queue, charged to the socket that sent them.
    With ONE shared socket the queues of several off camboxes together filled its send buffer and
    the blocking `send_to` stalled the whole block loop. The kernel caps each neighbour's queue at
    `unres_qlen_bytes` (212992, oldest discarded, `unresolved_discards` in
    `/proc/net/stat/arp_cache`), no more than one socket's default send buffer (also 212992), so
    a per-slot socket never fills on an off cambox (while `unres_qlen_bytes` stays at or below the
    socket's buffer; the sockets are non-blocking either way, so the loop cannot stall). Reproduced on dev1 (review round 1, comment 5979378075): one dead
    neighbour per non-blocking socket 0 EAGAIN in 6 s, two dead neighbours on one socket ~1030
    EAGAIN each.
  - `send_block` returns `SendOutcome::Sent | Dropped` (`classify_send`: `WouldBlock` = Dropped,
    any other error stays an error). A Dropped packet means a socket really backed up (a NIC or
    queue stall); it is counted in `tx_dropped` per participant on `/api/state` and as
    `tx_dropped=N(<worst leg>)` on the status line only when > 0, and the block loop never waits.
    An off cambox is NOT a `tx_dropped`: its `tx_packets` keeps rising at ~187/s while the kernel
    discards the packets. One shared non-blocking socket was rejected: a buffer full of dead
    neighbours' packets would drop the LIVE camboxes' packets too.
  - The live `sysctl -w net.ipv4.neigh.<rig nic>.unres_qlen_bytes=16384` mitigation is no longer
    needed and was never persisted (it lapses at the next reboot, harmlessly).
  - **Supervisor live check after the deploy (no FIONREAD needed):**
    - `pw-top -b` on strih-snv: the program-sink and cutters `pw-cat` rows keep ERR at 0; note each
      row's driver (the MiniFuse for the cans);
    - `/api/state` -> `program_out` and `cutters` `local_audio` (egress step 2):
      `pipe_setpoint_frames` 1792 (an aplay leg 640); `pipe_depth_frames` within the dead band
      (+-448 / +-480; measured within ~140 / ~185 on the benches, fixed for a spawn's run);
      `pipe_rate_ppm` settled at the sink's clock within a minute (a MiniFuse 50 ppm fast: about
      -50) and then moving by tenths, `pipe_asrc_phase_frames` inside the band; `pipe_fill_frames` (one instantaneous pre-write
      reading) anywhere in depth - 640 .. depth + 384, ~1000..2350 (it rides pw-cat's 1024-frame
      reads); `pipe_refills` 0 and `pipe_trims` flat;
      `pipe_start_holds` grows only at a pw-cat (re)spawn, together with `spawns`: pw-cat's
      connect time / 5.33 ms blocks, plus after a respawn up to the 63 stale blocks the 64-block
      egress queue filled during the 1 s restart backoff (the first queued block is the prime);
      `pipe_depth_frames` reads 0 for the first second after each spawn's first read;
    - over >= 1 h: `pipe_rate_ppm` stays within a few ppm of where it settled, `pipe_refills` /
      `pipe_trims` flat, `pipe_depth_frames` where the spawn put it (a drift of the depth means the
      ratio is not following: a finding). Note each `pw-cat` row's driver in `pw-top`;
    - a `pipe_start_holds` that keeps climbing between spawns means pw-cat is not reading; the
      journal then shows `local-audio: ... pw-cat exited — respawning` once it dies (the hold
      notices a dead child, see above);
    - the status line shows no `lost=` while camboxes are off, and `tx_dropped` stays 0 on every
      leg; an off cambox shows as `unresolved_discards` rising (or `ip -s neigh show <ip>`
      INCOMPLETE/FAILED), not in the hub.
  - Tests: `tests/it/egress_fill_1401.rs` (the plan table with the starvation flag, FIONREAD on a
    real `std::io::pipe`, the sink writer priming an empty pipe and then the block and refilling it
    once it read empty for 6 ms, the 4-channel byte math, the facet
    counters, `classify_send`, `tx_dropped` on the facet + status line, the `main.rs` anchor of one
    sender per output, the sink-thread anchor feeding `record_write`) and `vban_io`'s in-file
    `a_sender_socket_never_blocks` (a `recv_from` with a 2 s timeout must return `WouldBlock` at
    once). Step 2 + issue 1461 lane 2: `tests/it/egress_servo_1401.rs`:
    - the setpoint and its derivation, each write = exactly its report's frames through
      `EgressQueue` (a held or trimmed block still leaves the queue);
    - the start hold, pure and on a real pipe, and a reader closed during the hold (`BrokenPipe`);
    - the starvation-only refill (hub step 4): one low reading, a period short by 1 ns, a whole
      period, a good reading in between, a pw-cat blocked in its read, the prime / trim / top-up;
    - a guard restarting the rate fit and keeping the ratio, the depth measured from pw-cat's
      first read (both ways the hold ends);
    - the facet fields (the servo keys gone), the sink-thread `recv_timeout` / `sample_fill` /
      `record_asrc_stats` anchor;
    - the two-clock bench (the 16 spawns, 0 / +-50 / +-200 ppm for 1 h; < 1 s in a debug build).
      It bounds the TRUE depth (from exact event times), separately the depth the controller
      itself measures, and the ratio against the sink's clock.
    - `tests/it/egress_asrc_1461.rs`: the tone through both readers and the phones' ring (above).
  - The block loop lives in `main.rs` `run_block_loop(BlockLoop)` (moved out of `main()` in the
    same change, which had grown past the ~300-line budget); `main()` only builds the
    `BlockLoop` and spawns it.
  - **Probing socket/neighbour behaviour locally (no rig):** a non-blocking python UDP socket
    sending 1052-byte packets at 187.5/s to unused addresses on an empty, no-carrier docker bridge
    on dev1 (`ip -br addr` shows a `br-*` DOWN with 172.18.0.1/16) never leaves the box. One
    destination per socket vs two on one socket reproduces the per-slot vs shared-socket
    behaviour (review round 1 script: `dead_neigh.py`, comment 5979378075).
- **The real-time block loop (design 5980775411)** lives in its own rule,
  `.claude/rules/strih-intercom-hub-mix.md` (auto-loads on `block_clock`, `mix_thread`, `asrc`,
  `main.rs`, `vban_io`, `inputs`, their tests and the unit): the `hub-mix` SCHED_FIFO 10 thread,
  the catch-up of up to four late ticks, the measured stall-length table and its residuals, the
  fixed program target and the live check.
- **Tests + the bench.**
  - `tests/it/asrc_1461.rs`: the resampler (unity ratio at phase 0 = a delayed identity, DC gain 1 at
    every phase and ratio, a 100 Hz / 1 kHz / 5 kHz sine read at -1000..+1000 ppm from four start
    phases lands under -85 dB of the continuous sine, rendering block by block = one pass, the
    interleaved render = the planar one, `frames_needed`, the least-squares fit, `target_ms`
    rounding) and a two-clock bench on frame counts: a jittered cambox at +-50, +-500 and +540 ppm (cam1) for
    2 h, a 0 -> +100 ppm step, the FOH burst pattern at its fixed target, a lost tick every 30 s,
    an 1100 ppm sender (counted resyncs, the target never moves).
  - `tests/it/asrc_leg_1461.rs` (black box through the real `JitterBuffer`): a 1 kHz sine from a
    cambox at +-50 / +-500 ppm and across a 100 ppm step, every 50 ms window fitted with a
    free-frequency sine: THD+N under -80 dB in every window (the issue-1401 servo failed 24 / 75
    of 600 windows at -29 dB, the RED), and the grader's own control (one cut frame fails it).
  - `tests/it/vban_jitter_1401.rs` (the policy re-pinned on the resampler leg),
    `tests/it/vban_jitter_bench_1401.rs` (the issue-1401 scenarios: 8 h at +-20 ppm FOH and cambox,
    the +540 ppm cam1 ADC, bursts, lost ticks every 30 s and every 0.5 s, mutes every 20 s, 60 ms
    stalls, the old-policy control; graded on no silent block / skip / resync, the depth inside
    the band, the ratio within 3 ppm of the sender), `tests/it/vban_jitter_state_1401.rs` (facet,
    status line, `input_buffers` on the deployed TOML), `tests/it/vban_program_target_1401.rs`
    (both strih TOMLs' `target_ms`).
- **Issue 1461 lane 2 (the egress + the phones)** is in "The egress" above and in "25.9.2026
  phone audio" below: no hub crossing is left that inserts or drops a frame.

## VBAN rate — the hub honours the header sample rate (issue 1345, 24.9.2026)

- **The live cause.** `fohabl-strih` from the FOH desk (10.77.7.30) arrives at VBAN rate index 4 =
  **96 kHz**, 103 frames × 2 ch per packet, ~934 pkt/s. The hub used to ignore the header rate and
  push the samples raw into its 48 kHz ring: ~60 % of packets overran (`fohabl` `overruns`
  6.76 M of 11.3 M rx) and the program audio (OBS `ASIO zvuk`) plus the cans played corrupted.
- **The seam.** `vban_io::decode_packet` / `route_packet` carry the header rate. Each VBAN input
  stream owns a `vban_rate::VbanRateConverter` (in the receive task, no lock); `vban_io::to_hub_rate`
  runs a packet through it before the ring push:
  - 1× the hub rate (48 k): passthrough, byte-identical, no copy;
  - 2× / 4× (96 k / 192 k): a Kaiser windowed-sinc FIR decimator, 127 / 255 taps, -6 dB at 22 kHz,
    flat to 20 kHz, ≥ 70 dB down from 24.5 kHz; history + phase carry across packets, so odd
    103-frame packets decimate bit-identically to one pass;
  - anything else (44.1 / 88.2 k, …): DROPPED, counted in `rate_rejects`, one warn per transition;
  - a RESERVED rate index (20..=31) decodes to rate 0 via `VbanHeader::sample_rate_checked` and is
    dropped the same way — never trust the codec's lenient `sample_rate()`, which falls back to
    48 kHz (kept only for the appliance);
  - a rate change or a channel-count change restarts the filter from silence.
- **Observability.** `/api/state`, VBAN participants only: `sample_rate` (omitted before the first
  packet) + `rate_rejects`. The receive task publishes into lock-free `VbanRateStats` slots that the
  block loop reads. The periodic status line appends `rate_rejects=N` when any packet was dropped (a
  rejected stream reads as silent -120 dBFS, so the line is what explains it). After a deploy,
  fohabl must read `sample_rate: 96000` with `overruns` ≈ 0.
- **A known stream that does not decode is counted, never silent (issue 1467).** 23.10.2026 the
  FOH console sent `fohabl-strih` as 24-bit PCM to a hub built before the PCM24 arm: the old
  `route_packet` decoded BEFORE the name lookup, turned the error into `None`, and the cutters lost
  FOH for ~90 min with no counter and no log.
  - `classify_packet` (`hub/src/vban_classify.rs`, re-exported from `vban_io`) reads the
    stream name from the raw header (`vban_stream_name`: magic + the 16-byte name, any sub-protocol),
    looks it up, and only then decodes: `Audio` / `Undecodable { id, stream, reason }` / `Foreign`
    (unknown name or not VBAN, silent). `route_packet` stays the audio-only wrapper.
  - Undecodable = an unsupported codec (`unsupported VBAN codec 0x..`), a non-audio sub-protocol, or a
    payload without one whole frame (`malformed VBAN payload`, no byte count in the reason so one
    stream keeps one reason). A reserved rate index still decodes to rate 0 and stays a
    `rate_rejects` count (the converter's).
  - The receive task (`spawn_vban_receive` in main.rs, out of `main()` for its size) owns a
    `DecodeRejects` per participant: a warn per transition (the first reject, a changed reason:
    stream, sender, reason, count) and an info when the stream decodes again, at most one line per
    stream every `DECODE_LOG_FLOOR` (10 s; the next line carries `suppressed_transitions`), so a
    sender mixing good and bad packets never logs at packet rate. A suppressed transition stays
    PENDING: the first packet after the floor logs the stream's CURRENT state, so the journal's last
    line never says the opposite of what the hub does (review round 2). The count is published through
    the same `VbanRateStats` slot (`publish_decode_rejects`, which `publish` never resets).
  - `/api/state`: `decode_rejects` on every VBAN participant; the status line appends
    `decode_rejects=N(<worst leg>)` only when > 0. verify-strih item 16 NOTEs a leg with a non-zero
    count (`strih_intercom_hub_version_grade`, below).
  - Tests: `hub/tests/it/vban_decode_rejects_1467.rs` (its `mod wiring` = the matrix + serde
    half).
  - Open (review round 1, design-accepted): verify item 16 NOTEs a hub older than the checkout on
    nearly every run, because the workspace version moves on every PR while an installed hub is
    never replaced; grading by "the hub source changed since the hub's commit" needs git history the
    staged tree does not carry.
- **The hub binary of the checkout's own commit (issue 1467).** setup-strih step 13
  (`strih_intercom_hub_binary_install BIN ROOT`, `scripts/lib/strih-ci-artifact.sh`) fetches the
  `intercom-hub-linux-amd64` artifact of the provisioning tree's commit (`strih_checkout_source_sha`:
  a git checkout's HEAD when ROOT is its top level, read with `-c safe.directory=<ROOT>` so a root run
  from the operator's clone is not refused by git's ownership check, else the `CAMERA_BOX_SOURCE_SHA` file the
  strih-snv deploy writes into its staged tree, which also carries `Cargo.toml` now), `main` only
  when that commit has no artifact (a WARNING names it), `STRIH_LX_HUB_SRC` still first. The log
  names the ref; `<bin>.version` records version / source_sha / artifact_ref. An installed binary is
  still kept (its version is recorded when the file is missing or differs). verify-strih item 16
  (`strih_intercom_hub_version_grade BASE_URL BOX [ROOT] [BIN]`, `strih-intercom-hub-unit.sh`) grades
  the RUNNING hub's `/api/version` (else the recorded version) against the checkout's workspace
  version: OLDER = a NOTE with the reinstall line (`sudo mv` the binary to `.pre-<version>`, re-run
  setup-strih, restart the hub), the same or newer = PASS, nothing readable = NOTE. Tests:
  `tests/python/test_strih_hub_artifact_1467.py`.
- **Shared FIR.** The Kaiser taps + the stateful `FirDecimator` live in `intercom-audio`'s `fir`
  (the PCMU decimator that also wrapped it went with Janus in 1.9.43). A future non-integer source rate slots in as a new converter arm here, not as a
  new crate.

## M3a — the Janus audio edge (issue 1345) — REMOVED in 1.9.43 (intercom#42)

The phones ran through a supervised Janus audiobridge room that the hub joined as a plain-RTP
participant (`janus_rtp`, `janus_sender`, `mulaw` / PCMU, the `[janus]` table and its room secret
credential, the `/janus` WebSocket relay of issue 1453, the vendored `web/janus.js`). Since
intercom#42 the hub ITSELF is the phones' WebRTC endpoint ("The in-hub WebRTC phone leg" below):
both strih hubs ran it from v1.9.42 (owner 6.12.2026: no more double track), and 1.9.43 deleted
Janus. The Janus contract is in the git history before v1.9.43. What holds now:

- `Matrix::from_toml` REFUSES a `[janus]` table and `adapter = "janus"`, naming `JANUS_REMOVED`
  (removed in 1.9.43, pin v1.9.42 to keep Janus): an old TOML fails loudly, never a hub that
  silently drops the phones. Rollback = camera-box pins v1.9.42.
- Gone from the hub: the per-participant `janus` facet on `/api/state`, `/api/turn-rest` (Janus's
  TURN REST), `/janus` and `/janus.js` (404 now), `LoadCredential=janus-room.secret` in the unit,
  `GET /api/phone` answering `janus` (it always says `webrtc`; the page no longer asks).
- Kept for the WebRTC leg, renamed only: `phone_pacing` (was `janus_pacing`), `phone_codec` (was
  `janus_codec`, now Opus only), `JitterBuffer::phone_capture` / `BufferKind::PhoneCapture` (was
  `janus_capture` / `JanusCapture`); the block loop's `stereo_to_mono` moved into `phone_pacing`.

## Milestone map

- **M1 (this lane):** the vban crate extraction + hub engine + VBAN adapter + converter + TOML +
  `/api/state` + CI + unit + the enable-only systemd unit. Zero production impact.
- **M1b (supervisor):** the cam1 env override on the appliance + the live cam1 ↔ strih-snv loopback.
- **M2 (issue 1344, DONE — this lane):** the local PipeWire audio bridge — the `program_out` sink
  (the OBS `ASIO zvuk` program capture) + the MiniFuse talkback capture into the N-1 mix. **The
  root cause corrected the M1-era framing:** the OBS program (`ASIO zvuk` = VASIO8) is a NETWORK
  stream (fohabl-strih + lv1-strih VBAN), NOT the MiniFuse — the MiniFuse carries only the operator
  talkback mic (design 20.9., comment 5750031080). See the "M2 — the local PipeWire audio bridge"
  section below. (The cutters' cans / speakers / −8/−10 dB monitor outputs remain a later
  local-monitor lane — the same `LocalAudioSink` trait serves them.)
- **M3:** the phones' audio (Janus at M3a, the hub's own WebRTC leg since intercom#42, Janus removed
  in 1.9.43) + the phone PWA (M3b) + the Interkom video (M3c, `STRIH-SNV (interkom)` NDI republish,
  issue 1347).
- **M4:** the cut-over — repoint the 7 camboxes + fohabl/lv1/mbc VBAN targets to strih-snv, retire
  VB-Matrix + the OBS browser source.

## Gotchas folded from the M1 review

- **A removed leg is refused, never ignored** (`[janus]` / `JANUS_REMOVED` in 1.9.43, `alsa_hdmi` /
  `ALSA_HDMI_REMOVED` in 1.9.68, intercom#85): `Participant` has no `deny_unknown_fields`, so a
  removed key is silently dropped unless kept as a refusal-only `Option<toml::Value>`. Check the
  adapter and its keys BEFORE the role check (an old block's role is gone too and would read as
  merely `unknown role`), name the pin that keeps the leg, and pin the refusal on the old deployed
  block in the deployed-matrix test.
- **Jitter underruns count ONLY for a previously-LIVE stream that ran dry** (`vban_io.rs::pop_block`
  guards on `last_rx.is_some()`). A buffer that has NEVER received a packet — an `adapter="none"`
  participant, an unrouted program ref, or a vban leg before startup — pops silence with NO
  underrun, so the watchdog status line isn't swamped by ~1 phantom underrun/participant/block.
- **`mbc` was a declared-but-unrouted `program_ref`** (`in_channels=0`/`out_channels=0`); since
  intercom#69 the converter drops it with lv1 (`DEAD_VBAN_LEGS`, both 0 packets on an event day).
  A program leg that comes back needs it removed from `DEAD_VBAN_LEGS` and the TOML regenerated.
- **The deployed matrix is load-tested through the REAL `Matrix::from_toml`** (not just tomllib) by
  `hub/tests/it/deployed_matrix.rs` (`include_str!("../../../intercom.strih-snv.toml")`) — so a
  future converter/XML change that produces a byte-parity-passing but daemon-REJECTED TOML fails at
  CI, not at rig startup. Keep that test's expected shape (12 participants / 208 points since
  intercom#69) in sync.

## Verification

- **A routing-TOML change runs through the REAL `Matrix::from_toml`** (issue 1439):
  `cargo run -p intercom-hub -- --check-config --config intercom.<box>.toml` prints `loads (N
  participants, M points)` or the refusal. Pin the counts the hub prints in the deployed-matrix tests.
- **Also:** the converter pytest, `python3 -c "import yaml; yaml.safe_load(open('.github/workflows/ci.yml'))"`,
  `bash -n`/`shellcheck -S warning` on the scripts, the doc-lazy grep on touched `.rs`.
- **CI:** the `intercom-hub` job runs the Rust unit tests (matrix/engine/vban_io/state/http, incl.
  the random-port VBAN loopback) + the moved codec tests; the appliance `test` job runs
  `hub/tests/it/hub_unit_provisioning_1345.rs` (the unit anchors; the setup-strih / verify-strih anchors are in camera-box).
- **What the first compile actually caught (19.9.2026, three CI rounds):** (1) `chunks_exact(N)`
  with a constant N → the Rust 1.98 deny lint `chunks_exact_to_as_chunks` (use `as_chunks::<N>().0.iter()` + `from_le_bytes(*c)`; bkshading.md
  lists the same trap); (2) an axum handler returning `Json<Arc<T>>` fails the `Handler` bound
  (E0277) unless serde's **`rc`** feature is on — serde has no `Serialize for Arc<T>` otherwise;
  (3) clippy `-D warnings` on the hub: a struct field only ever WRITTEN (`dead_code`), `if n == 0 {0}
  else {a / n}` (manual checked division → `a.checked_div(n).unwrap_or(0)`), and a fn with 8 params
  incl. `self` (`too_many_arguments`, cap 7 → group them in a borrowed `OutBlock<'_>` struct, not an
  `#[allow]`). A lib lint stops clippy before the bin/tests are linted, so each round can reveal a
  NEW layer.
  (4) issue 1344: `io::Error::new(io::ErrorKind::Other, msg)` → the warn-by-default `style` lint
  `clippy::io_other_error` (Rust ≥ 1.87), which is a HARD error under the hub's `-D warnings` gate;
  use `io::Error::other(msg)`.

## 25.9.2026 phone audio: a paced 20 ms sender + Opus (issue 1345, design comment 5828489060)

The owner heard the cutter's voice as "robotic" on the phone. Built for the Janus leg; since
intercom#42 the same pieces drive the in-hub WebRTC phones-room thread (`webrtc_room.rs`), and since
1.9.43 (Janus removed) only it. Read this before touching `phone_pacing` (was `janus_pacing`),
`phone_codec` (was `janus_codec`) or `webrtc_room`.

- **The cause was a send beat, not the network.** The old Janus sender sent a 20 ms packet whenever
  960 frames had piled up from 256-frame (5.33 ms) mix blocks, which is every 3.75 blocks (live
  capture: spacing sd 2.29 ms, min 15.3, max 22.4); a receiver that mixes every 20 ms from a small
  buffer conceals on such a beat.
- **Rule: a packetized egress whose packet duration is NOT the block duration gets its own clock.**
  - The block loop only `push`es the phones' N-1 mix (mono, `phone_pacing::stereo_to_mono`) into a
    `phone_pacing::PacedRing`.
  - The phones-room OS thread ("phones-room") sleeps to absolute 20 ms deadlines (`PaceSchedule`).
    Each tick it pops exactly one 960-frame frame and sends one packet per phone.
  - An underflow sends a whole silent frame and re-primes to the target (2 frames + the
    resampler's 15-frame history). An overflow above 5 frames resyncs the oldest back to it.
  - A stall over 100 ms restarts the grid instead of bursting the missed packets.
  - It is an OS thread, not a tokio task: the tokio timer wheel rounds to whole ms.
    `std::thread::sleep` on strih-snv wakes with sd 0.027 ms / max 0.29 ms (measured 25.9.).
- **The block period is exact (`phone_pacing::hub_block_period`).** It used to be whole µs:
  `256*1_000_000/48_000` = 5333 instead of 5333.33, so the loop ran 62.5 ppm fast. Every egress
  (the phones' ring, VBAN to the camboxes, the program/cutters pw-cat pipes) gained about 3
  samples/s against its 48 kHz consumer. Never compute a period in truncated µs again.
- **The ring is a resampler leg (issue 1461 lane 2; the 1 ms splice servo is gone).** A lost mix
  tick (since issue 1401 only a tick beyond the four the hub-mix thread runs late) or a rate offset
  between the block loop's grid and the sender's drifts the fill. `PacedRing` is the VBAN legs'
  `vban_jitter::NetworkFill` over a sample queue: every push is a point of its rate fit, timed
  BEFORE the ring's lock (`PacedRing::push_at`, `main.rs` stamps the block), every pop renders
  exactly one 960-frame frame from a fractional read point (`asrc::render`); target 1920 (40 ms),
  dead band +-480. The sender plans the frame under the ring's lock (`take_frame` /
  `take_frame_into`) and renders it after the lock (`PoppedFrame::render_into`), so the SCHED_FIFO
  pusher never waits on a sinc render. `/api/state` `webrtc` carries the ring's
  `bus_underflows` / `bus_overflow_trims` / `bus_rate_ppm` / `bus_asrc_phase_frames`.
  - Priming ends EXACTLY at the target + the 15-frame history (the excess that piled up during
    the silent priming ticks is the oldest audio, dropped inaudibly). Pinned for 16 start phases.
  - 20-minute simulations at +-62.5 ppm (the ratio within 2 ppm of the feed) and with a lost
    block every 30 s pin 0 resyncs and 0 underflows; a 997 Hz tone through the ring at +-62.5 /
    +-500 ppm stays under -80 dB THD+N in every 50 ms window (`egress_asrc_1461.rs`; the old 1 ms
    splices failed 16 of 600 at +500 ppm, and a 1 kHz tone hides a 1 ms splice: 48 samples = one
    period). Tests: `phone_pacing_1345.rs`.
- **The phones' INGRESS** is the resampler leg too (`JitterBuffer::phone_capture`, target 2048 or
  the phones' `target_ms`), fed by the phones-room thread.
- **`rx_gap`** treats only a backward step of up to `MAX_MISORDER` (100) as late. A bigger backward
  jump is a restart, so one stray packet cannot lock a stream out for ~11 min; a new SSRC restarts
  the sequence plan and the codec state (`RxDecoder::observe_ssrc`).
- **The egress audit ("everywhere", owner 25.9.).** The other hub egresses do NOT have this beat
  (they shared only the 62.5 ppm period error above, now fixed):
  - VBAN to the camboxes sends one 256-frame packet per 5.33 ms block (packet = tick, sd 0.6);
  - the `program_out` / cutters `pw-cat --playback` sinks are PULLED by the PipeWire driver.
    pw-cat raw mode `fread`s the requested quantum from stdin (pw-cat.c `stdin_play`). **CORRECTED
    4.10.2026 (issue 1401):** "our write cadence only sets the pipe fill" was wrong. Writing at
    exactly the consumer's rate means nothing ever refills the pipe, so every block the hub does
    not write drains it for good, and once it holds less than a quantum every cycle blocks and
    xruns (ERR ~50/s live). The 40430 s ERR-0 reading was a run with no lost blocks. Since issue
    1401 every write measures the pipe and tops a drained one up to 2 quanta. Since its egress step
    2 the pipe holds a fixed depth, since issue 1461 by the resampler, because the cans' sink runs
    on the card's crystal, not the hub's clock (see "VBAN legs" above, the egress bullets).
- **Opus (`phone_codec`, the only codec since 1.9.43; PCMU went with Janus).**
  - Opus 48 kHz mono, VoIP, 32 kbit/s, in-band FEC with 10 % expected loss (FEC is only produced
    when that is above 0); the phones-room encodes with no DTX (a packet every 20 ms keeps the
    page's media watchdog meaningful).
  - `RxDecoder` uses `phone_pacing::rx_gap`: for a gap of n (≤ 5) it runs PLC for n-1 frames, then
    FEC from the current packet for the frame right before it, then decodes the packet. Duplicates
    and late packets are dropped; a longer gap is a fresh start. Tests: `phone_codec_1345.rs`.
  - The `opus` 0.4 crate → `opusic-sys` default `bundled`: cmake builds the vendored libopus and
    links it statically. No libopus-dev, no runtime libopus.so. The CI `intercom-hub` job ensures
    cmake.

## M3b — the phone PWA (served by the hub) + the LAN-HTTPS interkom front (issue 1345)

M3b is the CLIENT half of M3: the installable phone web app the hub serves at `/`, plus the second
dev1 nginx TLS site that fronts it so a phone gets a full PWA install + a secure context for
`getUserMedia`. Design: issue 1345 comment "Design (main, 19.9.2026)", Prístup 1. Since 1.9.43 its
audio is a native RTCPeerConnection to the hub's own WebRTC leg ("The in-hub WebRTC phone leg"
below); the Janus path (janus.js, the `/janus` WebSocket, the audiobridge join / configure, the
`/api/phone` transport switch) is in the git history before v1.9.43.

### The embedded phone PWA — the Leptos UI (`ui/`, page `phone`) + `web/`, served by `hub/src/http.rs`

- **Since intercom#48 phase B (1.9.44) the page is the Leptos UI**: `ui/src/phone/*.rs` +
  `ui/src/phone_logic.rs`, `ui/phone.css` (the old `web/style.css`), `ui/head/phone.html`; the
  structure, the hooks and the port's gotchas are `.claude/rules/web-ui.md`. Every `app.js` /
  `index.html` / `style.css` named below is that port now (same names: `startSession` =
  `start_session`, `scheduleReconnect` = `schedule_reconnect`, `confirmMediaOrRebuild` =
  `confirm_media_or_rebuild`, the constants in `phone_logic`); `web/` keeps `sw.js`, the manifest,
  the icons and the favicon.
- **Embedded, self-contained** (the bkshading model): the hub serves the UI from `ui/dist`
  (`hub/build.rs`, `ui_assets::ui_routes("phone")`) and the PWA's own files via
  `include_str!`/`include_bytes!` from `../../web/…` (relative to `hub/src/` →
  `web/`), so the binary is self-contained on strih-snv with no runtime file/CDN
  dependency. The M1 plain-text `/` index is REPLACED by the PWA index; `/api/version`,
  `/api/state`, `/ws` stay byte-identical. Each asset has a pure `*_asset()` fn + a
  `*_CONTENT_TYPE` const so the route tests (`hub/tests/it/webui_assets_1345.rs`) pin the
  payload + type without a server. `/sw.js` carries `Service-Worker-Allowed: /`. NO new crate.
- **The page contract — the phone UX rework (owner ruling 25.9.2026, design comment 5828494404).**
  Opening the link CONNECTS: there is NO connect button. At boot `startSession()` opens the native
  session with the mic OFF: ONE `sendrecv` audio transceiver with an EMPTY sender (no
  `getUserMedia`, no permission prompt at load). The screen answers three questions with LIVE data,
  never a static label:
  - **Connection** — one bar `data-role="conn"`: `Pripojené` (green) / `Pripájam…` (amber) /
    `Odpojené – skúšam znova` (red + a countdown). "Connected" = the PeerConnection's
    `connectionState` `connected`. A `failed` / `closed` state, a `disconnected` one past the 5 s
    ICE grace, a refused or unanswered offer (10 s, `ANSWER_TIMEOUT_MS`), a session with no media
    after 15 s, or no room-audio packet for 4 s while connected (issue 36, `MEDIA_STALL_MS`, a
    `getStats` watchdog) → `scheduleReconnect()` with a 1 s → 4 s backoff (`RECONNECT_MAX_MS`, 15 s
    before issue 36); `online` and "page visible again" retry at once. Every callback checks a
    session generation counter, so a torn-down session never acts.
  - **Incoming** — `data-role="meter-in"` labelled "Strihač / réžia": a WebAudio `AnalyserNode` on
    the received track (analysed only, never routed to the speakers), RMS dBFS with fast attack /
    30 dB/s release, `data-db` + `data-active` for tests, "hovorí" / "ticho".
  - **My mic** — one huge toggle (`data-muted="true"` by default). `acquireMic()` is the ONLY
    `getUserMedia` call site, reached on the first ON; the track then goes onto the transceiver's
    sender (`pushMicToSession`, `replaceTrack`), never a renegotiation. OFF = `track.enabled =
    false` (the sender sends silence; the hub has no mute message); ON again only re-enables it. A
    device change is a plain sender swap. The granted track is kept, so a reconnect offers WITH it
    (no second prompt) and keeps the mic state. A denied mic shows `setMicUi("denied")` and the
    page keeps listening. While ON the button is red with a live meter of my own mic
    (`data-role="meter-mic"`); the hint says "Počujú ťa" only while connected, else "Zapnutý —
    čakám na spojenie".
  - The **AudioContext** is created only once sound may play (`play()` resolved, or a click /
    touchend / keydown — never a touch `pointerdown`, which is not an activation event), so Chrome
    never logs "The AudioContext was not allowed to start". If `play()` is rejected, a one-time
    full-screen "Ťukni pre zvuk" layer (`data-role="tap-for-sound"`) appears; the connection is
    already up underneath.
  - **Picture** — fills the phone width; a tap toggles fullscreen (Fullscreen API + a best-effort
    landscape lock; a `.is-max` CSS overlay where element fullscreen is missing — iPhone Safari);
    `data-fullscreen` mirrors the state; pinch-zoom stays allowed (the viewport never disables
    scaling). The manifest orientation is `any` so the installed app can rotate.
  - The name is asked ONCE in a sheet (`interkom.display` in `localStorage`); the session never
    waits for it and a change is sent with `POST /api/phone/<id>/display`. The mic device
    (`interkom.micDevice`) and the hub/room info lines live in a small settings sheet.
  - The client never names a codec — it works with whatever the hub answers (Opus).
- **Console-clean discipline** — the page (was `app.js`) NEVER writes to the console; every hub /
  session / picture failure becomes visible page state (the connection bar, the settings info
  lines). The hub info uses an `/api/state` FETCH poll (3 s), NOT a `/ws` connection, precisely so
  an unreachable hub logs no browser WS network error; and the picture `<img src>` is set ONLY once
  the hub is reachable, so a bare 404 to a missing route never fires while the hub is down. A dead
  hub still logs the browser's own network line on each retry (network class, not a JS error).
- **The MJPEG picture contract with M3c (issue 1347)** — the `<img id="interkom">` shows
  `/interkom.mjpeg`, which **M3c** serves. Until then (and whenever the hub is up but M3c is not),
  the `<img>` `error` handler shows the "Obraz zatiaľ nie je k dispozícii" placeholder and a 5 s
  timer retries. **Frame-age is deliberately NOT computed in M3b** — a plain `<img>` MJPEG does not
  fire a reliable per-frame `load` event, so M3b only distinguishes streaming vs not-available
  ("Obraz: beží" vs the placeholder); a precise "frozen picture" chip needs M3c's real stream
  semantics and is an M3c refinement.
- **The icons** are generated by `web/gen-icons.py` (stdlib zlib+struct PNG writer, no
  dependency — the bkshading `gen-icons.py` pattern) as deterministic maskable-safe RGBA PNGs +
  `favicon.svg`; committed as small binaries the hub embeds.

### The LAN-HTTPS interkom front — the SECOND site rendered by `scripts/lib/shading-https.sh`

- The shading-https lib is GENERALISED: `shading_https_site_content <host> <upstream> [extra]
  [fronted] [served] [aliases]` — an empty `$extra`/`$fronted`/`$served`/`$aliases` reproduces the
  shading site BYTE-IDENTICALLY (a drift-guard test pins it), so
  `scripts/nginx/shading.newlevel.media.conf` is untouched. `interkom_https_site_content` = the same
  renderer with the interkom PRIMARY host (`interkom_https_hostname` = `interkom-lx.newlevel.media`,
  the cert-keyed name), the strih.lan upstream (`http://strih.lan:8790` = the hub) + the extra
  `location = /janus { proxy_pass http://strih.lan:8188; … }` block (since issue 1453 `strih.lan:8790`, the hub's relay) from
  `interkom_https_janus_location` (HTTP/1.1 Upgrade passthrough + `proxy_read_timeout 3600s` for the
  persistent WS). **Obsolete since 1.9.43:** the hub has no `/janus` any more (camera-box owns the
  render and drops it with the Janus provisioning). The `/ws` upgrade for the hub is already carried by `location /`. The rendered
  site is committed at `scripts/nginx/interkom.newlevel.media.conf` and the python test
  (`tests/python/test_shading_https_install_808.py`) pins BOTH rendered files against the lib.
- **Production hostnames as GENERATED config (issue 1345 M4).** The `[aliases]` arg (6th) appends
  extra `server_name` SANs to BOTH the :80 and :443 blocks (empty ⇒ byte-identical single-name
  render). The interkom default alias set = `interkom_https_aliases()` =
  `interkom.newlevel.media interkom-snv.newlevel.media` (the crew's production phone names) — the
  SAME 3-SAN cert the M4 cut-over made by hand. **`interkom-pp.newlevel.media` is DELIBERATELY
  EXCLUDED** — Poprad stays on VDO.Ninja until its rework (~4.10.2026, owner ruling); append it to
  `interkom_https_aliases()` only when that lands. The upstreams use the router-resolvable
  `strih.lan` identity (the notebook took the strih identity, `strih.lan -> 10.77.9.202` today) so
  they follow future box swaps without a code change — **never the retired `10.77.9.203`, never a
  literal `.202`** (the python test asserts neither appears in the render or the committed conf).
  The certbot argv (`shading_https_certbot_argv … <aliases>`) emits `-d` per SAN + `--expand` +
  `--cert-name <primary>` so the cert path stays keyed on `interkom-lx.newlevel.media` (exactly the
  live `--expand`); with no aliases the argv is byte-identical to the single-name shading issuance.
- `scripts/dev1-shading-https-install.sh` gains `--site interkom|shading` (default `shading`,
  existing behaviour unchanged) + a repeatable `--alias NAME` (and `SHADING_HTTPS_ALIASES` env). An
  explicit alias set (flag or env) REPLACES the per-site default. `--site interkom` adopts the
  interkom host/upstream/site-name + the default crew aliases + the `/janus` extra block (explicit
  `--hostname`/`--upstream`/`--alias` still override); the A record still points at dev1's LAN IP
  (dev1 is the nginx front for both sites). `--check` REPORTS each alias's A-record resolution but
  never FAILS on a lagging alias (a fresh cut-over's alias records may lag the primary's — the
  verdict is gated on the primary probes only).
- **Supervisor-only live steps** (NOT a lane): the DNS `interkom.newlevel.media` A record (→ dev1
  LAN IP), `certbot` DNS-01 issuance, and the install on dev1 are run by the supervisor with
  `scripts/dev1-shading-https-install.sh --site interkom --install` / `--check`, exactly like the
  shading site. The lane only renders + tests.

### Verification (M3b)

- `cargo fmt --all --check`; `python3 -m pytest` on `test_intercom_webui_1345.py` (since phase B
  it reads the Rust page's sources); `node --check` on `sw.js`; the `ui/` checks of
  `.claude/rules/web-ui.md`; the doc-lazy grep on the touched `.rs`.
- **The real browser check is COMMITTED and runs in CI** (`web-e2e`, `npm ci` on a committed
  lockfile). Since 1.9.43 the phone UX runs against the REAL hub: `tests/e2e/phone.spec.js` in the
  `webrtc` project (webrtc.toml through `webrtc-hub.js`, a VBAN tone as the cutter's voice,
  Chromium's fake microphone, the hub's `/api/state` `webrtc.phones` / `sessions_started` as the
  backend effect): connect with the mic OFF, the incoming meter, the mic toggle / device swap, the
  picture taps (one still frame routed in: this hub has no `[video]`), a lost hub with the mic state
  kept, a silent media stall (frozen inbound stats), the capped backoff, the name, blocked autoplay.
  The picture with the service worker and the ICE servers stay on `stub_hub.py` (the moving MJPEG,
  the `/api/ice` modes) in the `phone` project, the page's audio held by `quiet-phone.js` (it
  records the PeerConnection's ICE servers and the offer, and never answers it). Until 1.9.43 the
  `phone` project ran a Janus double (`fake-janus-server.js`). 390x844 viewport; every test asserts
  a COMPLETELY empty console (a hub outage allows only `net::ERR_CONNECTION_REFUSED` lines inside
  its window). The specs neutralise the SW registration and wrap `getUserMedia` to count the
  page's prompts.
- **Local run:** "E2E from a lane worktree" in `.claude/rules/release-ci.md` (a script FILE;
  the worktree guard refuses the inline shape).
- **Gotcha — automated Chromium NEVER blocks autoplay.** Probed 25.9.2026: under Playwright a plain
  WAV and a MediaStream both `play()` with `--autoplay-policy=user-gesture-required` or
  `document-user-activation-required`, headless shell AND headed, and
  `navigator.userActivation.hasBeenActive` already reads true on a fresh page. A second project
  with a different policy flag tests nothing. The blocked-autoplay test EMULATES the policy:
  `HTMLMediaElement.prototype.play` rejects `NotAllowedError` until the first TRUSTED
  click/touchend/keydown (its own flag, not `userActivation`), and it counts any `AudioContext`
  created before that tap (must be 0).
- Gotchas kept from M3b: a python static test can't catch a JS/CSS runtime bug — run the browser
  check; and the service worker + HTTP cache serve a stale `app.js` across a same-origin re-run
  after an edit — verify on a FRESH origin (a different port).
- **CI:** the `intercom-hub` job runs the Rust route/asset unit tests (the M1 first-compile list
  above still applies — axum `Json<Arc<T>>` needs serde `rc` (already on), `chunks_exact` deny lint, etc.).

## M3c — Interkom picture (MJPEG) (issue 1345)

M3c is the VIDEO half of M3: the phone's Interkom monitor picture. It does NOT touch the M3a audio
edge or the M3b PWA client (those are the sibling lanes' files) — it adds the SERVER route the M3b
`<img src="/interkom.mjpeg">` already expects. Design: issue 1345 comment "Design (main, 19.9.2026)",
Prístup 1 ("Video: MJPEG, not WebRTC video").

### The pipe: NDI low-bandwidth → decimate → JPEG → multipart

`hub/src/ndi_video.rs` (+ its `ndi_video/` submodules) is a feature-`ndi` (DEFAULT ON)
picture leg, mirroring the bkshading service preview VERBATIM (`bkshading/service/src/preview/*.rs`,
copied WITH a `keep in sync` header — the hub does NOT depend on the bkshading crate). One dedicated
OS thread (`worker.rs`, NOT tokio — the NDI recv is a blocking FFI call) connects the
`[video].ndi_source_name` NDI source at **bandwidth LOWEST + the BGRX/BGRA colour format** (the
minimal recv FFI copied from `src/ndi.rs` → `bkshading .../ndi_source.rs`, recv name
`intercom-video`), thins it to `[video].fps` on a MONOTONIC `Instant` (`decimate::Decimator`),
converts BGRX→RGB (`convert::bgra_to_rgb`), and JPEG-encodes at `[video].jpeg_quality`
(`jpeg-encoder 0.7`, pure Rust) into the shared `slot::VideoState` (the design's
`Arc<RwLock<Option<Arc<Vec<u8>>>>>` + a wall-clock `updated_ms` + a monotonic frame counter).

### Keep-alive runtime (reconnect-safe)

The libndi runtime is loaded ONCE per process and kept alive for the process lifetime
(`shared_runtime::SharedRuntime` + `ndi_source::NdiLib::shared()`) — the SDK's destroy is
process-GLOBAL, so a per-connect load would tear the SDK down under any other receiver on a routine
reconnect. Only the RECEIVER handle is per-source. Any failure (runtime missing / source not found /
capture timeout) logs ONE `tracing::warn!` per transition, backs off (1 → 10 s) and retries FOREVER —
fail-loud, non-crashing, never a stub image (the `--features ndi` default). The `--no-default-features`
build swaps the real receiver for the stub test-pattern source so the libndi-free path can't bit-rot
(CI runs the `--no-default-features` clippy/test step pair, exactly like the bkshading job).

### The routes (`hub/src/http.rs`)

- `GET /interkom.mjpeg` → `multipart/x-mixed-replace; boundary=frame`, `Cache-Control: no-store`.
  A background pump polls the slot at ~`fps × 2` (never a busy-loop) and streams a
  `--frame\r\nContent-Type: image/jpeg\r\nContent-Length: N\r\n\r\n<jpeg>\r\n` part whenever the
  slot's frame counter ADVANCES. **The stale-stream-ends contract with the PWA:** a client with no
  new frame for **> 5 s** gets the stream ENDED (the pump returns → the body closes), so the M3b
  `<img>` `onerror` placeholder + 5 s retry kicks in — never a hung connection. Uses
  `axum::body::Body::from_stream` over a `tokio-stream` `ReceiverStream`.
- `GET /interkom.jpg` → the latest single JPEG (200), or 503 + a short text body when there is no
  frame yet / video is disabled. A curl-able liveness check.
- Pure helpers `mjpeg_part(&[u8]) -> Vec<u8>` (the framing) + `frame_is_stale(updated, now, max_age)`
  are unit-tested WITHOUT a server (`hub/tests/it/ndi_video_1345.rs`).
- `/api/state` gains a HUB-LEVEL additive `video` facet (`slot::VideoStats`:
  `{source, connected, fps_actual, last_frame_age_ms, frames, last_error}`), present only when a
  `[video]` config is declared (`#[serde(skip_serializing_if = "Option::is_none")]`) — an additive
  facet like the per-participant ones, one level up (on `HubState`, not per-participant).

### Config (`[video]` table) + the dev source pointer

`matrix.rs` gains an optional `[video]` table (`VideoConfig`): `ndi_source_name` (default
`STRIH-SNV (interkom)`), `fps` (default 10, validated **1..=30**), `jpeg_quality` (default 70,
validated **30..=95**), `enabled` (default true). `Matrix::from_toml` validates the bounds at load
(fail-closed). The converter (`scripts/vbmatrix_to_intercom_toml.py`) emits the `[video]` table with
defaults; the byte-parity fixture test is regenerated in the SAME commit (never hand-edit the TOML).
**Until issue 1347 builds the `STRIH-SNV (interkom)` NDI republish output, the supervisor points
`ndi_source_name` at `CAM1 (usb)`** (a config edit on the box — no code change, no re-generate).
Bandwidth per phone ≈ 2 Mbit/s at 480p / 10 fps (~25 KB/frame) on the LAN. **A client through
Cloudflare (`cf-connecting-ip`, the tunnel for mobile data) is paced to 40 KB/s** (`MjpegPacer`,
`TUNNEL_MJPEG_BYTES_PER_S`, issue 36): unpaced it ran 2-7 Mbit/s on 19.11.2026 next to the live
stream, the tunnel timed out ("no recent network activity") and the phones lost the audio
signalling with it. A skipped frame is dropped, never queued. Tests: `hub/tests/it/mjpeg_pacer_36.rs`.

### How to verify

- Curl-able liveness once the hub runs against a live NDI source:
  `curl -o f.jpg http://strih-snv:8790/interkom.jpg` (200 + a JPEG when a frame is flowing; 503 until
  the first frame). The `video` facet is on `curl http://strih-snv:8790/api/state`.
- **Checks:** `cargo fmt --all --check`; the converter pytest; `python3 -c "import yaml;
  yaml.safe_load(open('.github/workflows/ci.yml'))"`; the doc-lazy grep. CI runs the `intercom-hub`
  job default + `--no-default-features`; the ndi-gated `ndi_source.rs` compiles ONLY under `--features ndi`.
- **Live end-to-end (supervisor, needs the rig):** run the hub `--features ndi` against a live NDI
  source, open the phone PWA, confirm the picture appears within ~2 s and the placeholder/retry kicks
  in when the source drops.

## Diagnosing phone dropouts from the box logs (issue 36, 20.11.2026)

- **nginx logs a request when it ENDS**, so an `/interkom.mjpeg` line carries the whole stream's bytes: divide by the time since the previous
  picture line for the rate. `GET /` from the same client = a manual reload (the page never reloads
  itself).
- Line them up with `journalctl -u cloudflared-interkom | grep 'no recent network activity'`
  (both tunnel connections timing out together = the uplink or the tunnel was saturated) and the
  hub's `webrtc:` session lines (`phone session ended` with its `why`; before 1.9.43 the Janus
  relay's `/janus 101` + `phone disconnected` lines).
- 19.11. that showed the picture at 2-7 Mbit/s ending exactly at each tunnel drop, and a reload 2 s
  after each WebSocket close. Hence the tunnel pacing above and the PWA's media watchdog
  (`MEDIA_STALL_MS`, a `getStats` inbound-rtp packet check) with the 4 s backoff cap.
- Live check of the pacing: `curl --max-time 10 https://interkom.newlevel.media/interkom.mjpeg`
  must land near 40 KB/s (+ the 80 KB burst), the same on the box's `127.0.0.1:8790` at the full
  rate; the hub logs `interkom picture: a client through Cloudflare, paced to 40000 B/s`.

## The per-event phone report + why a phone was gone (intercom#36, owner 7.12.2026)

The owner's acceptance is long-term stability measured on real events: a report after every
event, every outage explained, three events in a row with none hub/network-side.

- **The report:** `scripts/phone_report.py` (stdlib; `tests/python/test_phone_report_36.py`). On
  the box (read-only): `journalctl -u intercom-hub -o short-iso --since "<from>" --until "<to>" |
  python3 scripts/phone_report.py --since <from> --until <to>` (ISO; no offset = Europe/Bratislava;
  it prints local times). Per display name: connected time, each outage (start, length, side,
  how it healed) and a `=` line; last a `SUMMARY:` line, which ends with `every outage explained,
  none hub/network-side` when that holds.
- **What it reads** (`webrtc_leg.rs`, keyed by `phone` = short id and `display`): `phone session
  started` (+ `reconnect_of` = the id whose claim the offer spent, since 1.9.48), `ICE disconnected,
  keeping the session for the grace` / `ICE recovered` (`after_ms`: an outage healed within the
  grace), `phone session ended` (`why`, `grace_ms`, `page_hidden_ms` since 1.9.75), `phone renamed` (`new`), `phone back` (below), `phone leg
  listening` (= a hub start: every open session ends at the OLD hub's last journal line, its last
  sign of life, side `hub`). The display is logged UNQUOTED (`display=Jozef 7 why=...`) and anyone
  may name a phone: the parser cuts it at the LAST occurrence of the key the hub logs after it
  (`slot` / `why` / `grace_ms` / `after_ms` / `cause`), so a name like `x why=left` injects
  nothing.
- **Rows are PHONES, not names** (review round 1: two phones on the default `Kameraman`, or a
  rename, mixed outages up). Sessions chain by `reconnect_of`; a fresh join (no claim: a reload,
  a restarted hub) continues the same-named session that ended last within 30 min and that
  nothing continues yet. Two phones of one name on at once are two rows (`Kameraman (2)`). An
  outage starts when the PAGE was gone (`away_ms` back from its reconnect), which can be before
  the hub ended the session: that stretch is taken out of the connected time.
- **The page's report (`away`).** The page keeps an away episode (`ui/src/phone_away.rs`, pure,
  `ui/tests/it/phone_away_36.rs`; browser glue `ui/src/phone/away.rs` + hooks in `mod.rs` /
  `system.rs`) from the moment it was hidden, froze, or lost its session (`Phone::lose(trigger)`,
  an offer the hub did not take) until it is connected again; a return that KEEPS the session ends
  it unreported. The reconnect's own offer carries it as the additive `away` object of `POST
  /api/phone/offer` (no new route or port); the hub bounds it (`hub/src/phone_away.rs`: fixed
  cause / trigger / net-type lists, anything else `other`, numbers clamped, a malformed one
  dropped, never a refused offer) and logs ONE `webrtc: phone back` line when that session
  connects (`cause`, `away_ms`, `hidden_ms`, `frozen_ms`, `offline_ms`, `net_changes`,
  `failed_offers`, `reload`, `trigger`, `net_type`, `reconnect_of`).
- **Causes -> sides:** `hidden` (screen locked / app in background), `frozen` (a gap in the page's
  own 1 s ticks; ignored on a hidden page), `reload` (a page loaded within 30 min of the previous
  page's last sign of life, `interkom.alive` in localStorage, AND either that page was hidden (iOS
  killed it in the background: `hidden` with `reload=true`) or this load's navigation type is
  `reload`; a page closed on purpose and opened again reports nothing, `left`) -> phone; a loss
  while the page is STILL hidden (it reconnected hidden) is `hidden` again; `network` (offline,
  or a connection TYPE change within 15 s before the loss; `navigator.connection` `change` also
  fires on rtt / downlink, ignored),
  `link_lost` (visible, network unchanged, the hub answered: the media path broke) -> network;
  `hub_unreachable` (an offer the hub did not take while visible) -> hub. The start of the episode
  wins (hidden / frozen), then network, then hub, then reload, else link_lost. No report: `hidden`
  -> phone when the hub's end line says `ICE disconnected` with the page hidden at most 60 s before
  the grace began (`HIDDEN_LOSS_S`), else `unknown`; a page closed (`why="left"`) = `left`, not an outage at the end.
- **Limits.** The web has no "screen locked" signal apart from Page Visibility, so locked and
  background are one class. `navigator.connection` exists only on Android Chromium (iOS: no
  `net_type`). A reload cannot be told from a close-and-reopen within 30 min.
- **Gotcha (tests):** a pytest loading a script with `@dataclass` through `importlib` must put the
  module into `sys.modules` before `exec_module` (dataclasses look their module up by name;
  `AttributeError: 'NoneType' object has no attribute '__dict__'` otherwise).
- **E2E** (`webrtc.spec.js`, the hub's `hub.log`): a page hidden past its session reports
  `hidden` with its hidden time and `reconnect_of`; an offline page `network`; the killed-hub test
  `hub_unreachable` (a restarted hub knows no claim: no `reconnect_of`).

## The service worker must never proxy the picture stream (issue 1379, 27.9.2026)

- **What broke.** `web/sw.js` answered every fetch with `respondWith(fetch(event.request))`,
  including the endless `multipart/x-mixed-replace` `/interkom.mjpeg`. WebKit (iPhone Safari) never
  hands that never-ending response to the page's `<img>` through a worker.
  - The `load` event never fires, so the `<img>` stays `hidden` and the 5 s retry loops forever.
  - dev1 nginx logged the iPhone's picture requests as 200 with 0 bytes on hub 711 AND hub 676. The
    phone keeps its registered worker across hub versions, so the 711 rollback could not help.
  - Chromium delivers the same stream fine through the worker. And `phone.spec.js` neutralises the
    worker registration. So no Chromium run could catch it.
- **The rule for `sw.js`.**
  - Requests in `STREAM_PATHS` (matched on the URL pathname, so the `?t=` buster still matches) and
    every non-GET request get NO `respondWith`, so the browser fetches them itself. Everything else
    keeps the passthrough.
  - Any NEW endless or streaming route (another MJPEG, SSE) goes into `STREAM_PATHS` in the same
    change.
  - Never delete the `fetch` handler: the Android install path keys on it (design comment
    5858372332, approach 2 rejected).
  - Bump the `Worker version:` line on every `sw.js` change. An installed phone replaces its worker
    only when the bytes of `/sw.js` differ; the update check runs on the next navigation.
    - iPhone (WebKit): the new worker activates at once (`skipWaiting` + `clients.claim`) and the
      page's 5 s picture retry then fetches the stream natively. In headless WebKit that swap can
      race the reloaded page's own requests ("Service Worker context closed", about 1 in 60 runs),
      so a real phone may need ONE extra reload on the first visit after the hub update.
    - Android (Chromium): a skip-waiting worker stays in `waiting` while the old one still serves
      the endless stream and activates once the old one is idle (probed 27.9.2026). The next
      navigation tears the old stream down, so it swaps then. The picture worked there throughout.
  - `bkshading/service/web/sw.js` has the same proxy-everything shape. Its preview is a polled
    single JPEG (`preview.jpg?t=`), a finite response, so it is not affected. If it ever moves to a
    multipart stream, give it the same exclusion.
- **The regression tests** (`tests/e2e/`, shared helpers in `picture-helpers.js`) never
  neutralise the worker.
  - `picture-sw.spec.js` waits for `navigator.serviceWorker.ready`, reloads so the worker controls
    the page, and asserts `controller` is set. The picture must decode at 320x180, and its centre
    band must change colour (at least two of red / green / blue), which proves progressive delivery
    and not one frozen part. Its second test is the iPhone native-player tap with the worker in
    control; it also requires the video's track to be the mirror canvas's capture track
    (`track.canvas === nativeCanvas`). It runs in the Chromium `phone` project AND the
    `iphone-webkit` project (`devices["iPhone 14"]`), with a completely clean console.
  - `picture-sw-upgrade.spec.js` (WebKit only; the `phone` project ignores it) is the upgrade every
    installed iPhone takes. `/__test/legacy-sw/on` makes the stub serve the old proxy-everything
    worker; the page is loaded under it; the test PROVES that worker breaks the picture (a failed
    `/interkom.mjpeg` request in the controlled page, counted after `openControlledByWorker`
    because its reload also cancels the uncontrolled page's stream); `/off`; then an explicit
    `reg.update()` must end in a `controllerchange`. The running page must then heal by itself
    (its 5 s picture retry goes past the new worker; about 1-4 s), and the next load must show the
    moving picture too. Both must keep a clean console and no failed picture request, the running
    page from the moment its picture is back, the next load from its commit on.
    - Why not a bare reload under the old worker: it races the swap (the "context closed" above),
      and while the old worker proxies the picture WebKit logs a varying set of errors per failed
      request (page errors `""` / `"Cannot load ."` / `"Load failed"`, sometimes a console `Failed
      to load resource: ...`). Three review rounds tried to excuse that noise by text, then by
      coincidence; both flaked (about 8 %). The fix was to assert nothing before the swap: that
      console belongs to the old worker, and the new worker's own console is proven clean from a
      fresh load by `picture-sw.spec.js`.
    - Mutants it catches: the switch path broken (404), the switch silently serving the new worker,
      and the pre-fix worker as the "new" one. Local stability (27.9.2026): 55/55 WebKit repeats of
      the final version (with the same-document heal check), 195/195 across the explicit-update
      design.
  - `stub_hub.py` streams the three committed frames `fixtures/picture-{0,1,2}.jpg` as HTTP/1.1
    chunked multipart parts framed like `mjpeg_part`, at 10 fps, until the client leaves. Stdlib
    Python has no JPEG encoder, so the frames are committed files (made once with PIL). The real
    phone gets HTTP/2 over TLS from the dev1 nginx front; the bypass does not depend on the
    transport.
  - Timing coupling: the mirror check needs `NATIVE_IDLE_MS` (500 ms) NOT to be a multiple of the
    stub's 300 ms colour cycle, or every redraw lands on the same colour. Change the stub's frame
    count or rate if that interval ever moves.
  - `tests/python/test_intercom_webui_1345.py` also checks statically that `sw.js` names
    `"/interkom.mjpeg"`, carries the version line, and returns for bypassed requests before its
    `respondWith`.
  - The audio specs need Chromium's fake media devices, so WebKit runs only the picture specs. The
    `intercom-web-e2e` CI job installs `chromium webkit`.
- **Gotcha: in Playwright's headless WebKit, `drawImage` of ANY `captureStream`-fed `<video>` reads
  transparent `[0,0,0,0]`.** A control video fed by a solid-green canvas stream reads the same
  (probed 27.9.2026). So verify the native player through its mirror canvas and the video's
  `readyState` / `videoWidth`, never through a video pixel. The mirror is `nativeCanvas`, a
  getter on `window` (the classic `app.js` had it as a top-level `let`; the Leptos page keeps the
  name, `system::install_hooks`), reachable by name from `page.evaluate`.
- **Local run on dev1.** `npm ci` in `tests/e2e`. Playwright 1.58.0's WebKit
  (revision 2248) is in `/opt/ms-playwright`. Run the script-file wrapper with
  `--project=iphone-webkit`.
- **After merge (supervisor).** The web assets are embedded, so the new `sw.js` ships with the hub
  binary. Redeploy the hub on strih-snv with `install`, keeping the old binary. Then read `/sw.js`
  from the public URL and confirm it carries `Worker version: 2`. The real-iPhone check is passive:
  the owner's next use.

## M3 live findings on strih-snv / dev1 (19.9.2026) — read before the phone test or the M4 cut-over

- The Janus findings of this day (the join request's top-level `codec`, the exact-match nginx
  `location = /janus`, the packet-level Janus probe) went with Janus in 1.9.43: git history before
  v1.9.43.
- **`interkom.newlevel.media` is the owner's LIVE VDO.Ninja CNAME (proxied, since 2024) — never touch
  it before M4.** The Linux hub's front is `interkom-lx.newlevel.media` (dev1 nginx,
  `dev1-shading-https-install.sh --site interkom --hostname interkom-lx.newlevel.media --install`).
  Under `sudo` that installer needs `HOME=/home/newlevel` (it resolves the airuleset Cloudflare
  client and the token file from `$HOME`).
- **Gotchas hit wiring a credential (the Janus room secret, removed in 1.9.43; still true for the
  TURN key):** (1) a NEW test/source file with `secret` in its FILENAME is blocked by
  `block-sensitive-staging.sh` at `git add` — name intercom secret-handling files `*_cred_*`, the
  CONTENT may say "secret" freely. (2) A `git commit -m` / heredoc / `Write` whose PROSE puts
  "secret" next to a path trips `block-vault-store-read.sh` — pass the commit message via
  `git commit -F <file>` and write scratch files with the `Write` tool (not a Bash heredoc).
- **Listen-only when the microphone is unavailable/denied** — SUPERSEDED by the 25.9.2026 phone UX
  rework: every session now STARTS with an empty sender, the mic is asked only on the first ON, and a denied
  mic shows `setMicUi("denied")` while the page keeps listening (a later tap asks again). While the
  hub is down the page still logs one Chromium `502`/`404` resource error per poll (network class,
  not a JS error) — expected.
- **The live M3 test shape that worked:** transient `intercom-hub-m3` unit (NO DynamicUser, at M3
  for the Janus room secret) on a cam1 + cutters + phones matrix with
  `[video].ndi_source_name = "CAM1 (usb)"` (until issue 1347 builds `STRIH-SNV (interkom)`); the PWA
  showed the live cam1 picture through the HTTPS front at ~9.3 fps; stop the transient hub right
  after — it is a second sender of stream `cam1` into cam1's headset.

## The in-hub WebRTC phone leg (intercom#42, phases 1-4)

Owner decision B (20.11.2026): the hub ITSELF is the phones' WebRTC endpoint, no Janus. Design:
issue 42 comment 7041415746. `adapter = "webrtc"` on the `phones` participant: strih-snv since
phase 4, strih-pp since v1.9.42 (owner 6.12.2026, no more double track), pinned by
`webrtc_signal_42.rs`; phase 3 added the hub-side TURN relay ("The hub's own TURN relay" below).
1.9.43 removed Janus (decision issuecomment-7461154001, "M3a" above): the phones' only leg.

- **Crate:** `str0m = "=0.25.0"`, `default-features = false`, `features = ["rust-crypto"]`
  (sans-IO ICE + DTLS + SRTP; pinned exactly, pre-1.0). No openssl. **But `rust-crypto` is not
  C-free:** `str0m-rust-crypto` turns on dimpl's `rcgen` feature, which pulls `aws-lc-rs` /
  `aws-lc-sys` (C, built with cmake/cc) ONLY for the self-signed DTLS certificate; DTLS and SRTP
  themselves are RustCrypto. CI already has cmake (libopus). Chromium 131 interoperates (DTLS up in
  ~60 ms on localhost).
- **Config** (`webrtc_signal::WebrtcConfig`, `deny_unknown_fields`): `[webrtc]` `udp_bind`
  (default `0.0.0.0:6992`, a fixed port, IPv4 only (`[::]` would deliver v4-mapped sources and no
  `IP_PKTINFO` destination), never a Dante address), `host_ips` (default: the bind's IP
  when specific, else the box's LAN addresses only, `is_lan_candidate`: RFC 1918 IPv4 on a real
  interface, never loopback, link-local, 100.64/10 (the tailnet), a public address, a
  `docker`/`br-`/`veth`/`virbr`/`tailscale`/`tun`/`wg`... interface or the Dante leg; the answer
  goes to anonymous POSTers, so it must not leak an internal address),
  `max_phones` (default 16, 1..=64), `turn` = `"cloudflare"` | `"off"` (default off; anything
  else fails the load; `WebrtcConfig::turn_mode`, phase 3).
  `Matrix::from_toml`: `webrtc` only on role `phones`, 2 in / 2 out, at most one, and the table iff
  the adapter (a `janus` adapter or `[janus]` table is refused since 1.9.43).
- **Signalling** (`webrtc_http.rs`, merged next to `http::router`, so `AppState` is unchanged):
  `GET /api/phone` -> `{"transport":"webrtc"}` always (the page stopped asking in 1.9.43; it said
  `janus` on a hub without the leg before);
  `POST /api/phone/offer {sdp, display, replaces?}` -> `{id, sdp}`; `POST /api/phone/<id>/display`
  -> 204 / 404; `DELETE /api/phone/<id>` -> 204 ALWAYS (an id the hub already dropped too, so the
  page never logs a 404); `POST /api/phone/<id>/page {visible, seq}` -> 204 ALWAYS too (intercom#36,
  1.9.75: told at each connect, hide and show; `page_hidden_ms` on the session's end line). The id is 128 random bits (32 hex) from `/dev/urandom` and is the phone's
  only credential: `/api/state` shows its first 8 characters.
- **The offer route is public** (cloudflared, no credential; review round 1 🔴1, 🟡3, 🟡4). It
  checks in the cheapest order: `Content-Type: application/json` or 415 (a page elsewhere then
  needs a CORS preflight, which the hub never answers), the body limits (413 / 400), then a slot
  on the media task (`Reserve`), and only then the SDP parse, the DTLS
  certificate and the answer on the blocking pool (`RtcFactory::answer` in `spawn_blocking`), the
  ready `Rtc` handed back (`Adopt`; a failed build `Release`s; a reservation nobody adopts is freed
  after 5 s).
- **Who may hold a slot (`reserve`, review rounds 1-3).** The venue's DNS sends the crew's phone
  names to Cloudflare, so EVERY phone on the venue Wi-Fi arrives through cloudflared with ONE key
  (the venue's public address or /64): a key is a venue, not a phone.
  - A RECONNECT is an offer whose `replaces` names a live phone THAT CONNECTED (dropped at once,
    "replaced by its reconnect"; a pending phone's id, readable from its own answer, is no claim,
    review round 5) or one connected within the last 120 s (`RECENT_WINDOW`). It is exempt from every
    cap and spends no rate token, so a whole crew comes back at once after a blip. The PWA sends
    the id of its last session that CONNECTED as `replaces` (round 4: `lastPhoneId` is set on
    connect, never on an answer, so the page always names the claim the hub keeps). A reconnecting
    phone that is adopted but not connected yet is not a pending offer either.
  - A claim is SPENT by its use (round 2): a `recent` entry is removed when it admits an offer, a
    replaced phone's id never enters `recent`, one id has at most one open reservation. It is
    GIVEN BACK (round 3, its original time, still inside the 120 s) when the offer it admitted is
    released (400 build failure), its reservation expires, or its phone ends without connecting:
    the page already names its new id, so a flaky phone keeps its protection.
  - A FRESH offer needs a token from its key's bucket (`RateLimiter`, `offer_rate(max_phones)`:
    burst `max_phones` (at least 5), one a second; looked at with `peek` in the handler, spent
    only when the offer got a slot; at most 4096 buckets, least-recently-used eviction, never a
    shared one), may be one of at most `pending_cap_per_client` = half the hub-wide pending cap
    (at least 3; 4 on a 16-slot hub) PENDING fresh offers of its key (connected phones never
    count), 429 beyond, and the hub-wide pending fresh offers may hold at most `pending_cap` = half
    the slots (503), with the 3 s STUN deadline freeing them: that is the real flood guard; the
    per-key one keeps one key from taking all of it on a hub of 8+ slots (on a smaller hub it is the
    whole hub-wide cap: harmless, a venue is one key). The page's reconnect delay is the capped
    1 -> 4 s step times 0.7..1.0 (jitter applied AFTER the cap, so it also spreads a crew at the
    cap and never exceeds 4 s; the phone.spec.js backoff test's worst case stays 19 s). Measured: 16 phones behind
    one key all connect, all 16 reconnect at once on their first try, a flood from that key
    neither passes the caps nor knocks one off, and after a hub RESTART (no claims) 10 phones
    behind one key retrying with the page's backoff in step (no jitter, the worst case) are all
    connected in ~3 s (7.1 s with the round-3 cap of 3).
  - **Accepted: the peek/spend race.** The handler looks at the bucket (`peek`) before the media
    task decides, and spends the token (`spend`) only after a fresh offer got its slot, so two
    concurrent offers of one key can both pass a bucket holding one token. Bounded: every such
    offer still needs room under the per-key and the hub-wide pending caps, and a spend on an
    empty bucket is a no-op (never a debt).
  Every refusal counts in `offers_refused` (`offers_rate_limited` for the 429s); a warning names
  the count at most every 10 s (`RefusalLog`), never a line per request.
- **The client key (`client_key`, review round 2 🟡1).** The hub listens on `0.0.0.0:8790`, so a
  LAN host can skip the box's nginx and send any header. A forwarding header counts ONLY when the
  TCP peer is loopback (the box's nginx, which sets `X-Forwarded-For $remote_addr`: its last hop;
  every address is made canonical first, so `::ffff:127.0.0.1` is loopback too);
  `CF-Connecting-IP` counts only when that nginx-set address is itself loopback (cloudflared on the
  box); a header that is not one IP address, or any other peer, keys on the TCP peer. IPv6 is keyed
  by its /64 (a v4-mapped peer by its IPv4). The test server passes the peer like the hub's own
  accept loop (`into_make_service_with_connect_info`). **Follow-up (not this repo):** binding the
  hub's HTTP port to loopback only (nginx and cloudflared both live on the box) would close the
  nginx bypass for good; camera-box provisioning owns `[hub].bind` / the box's front, so it stays
  `0.0.0.0:8790` here.
- **Accepted residual: an IPv6 /48 (review round 3).** A client holding a /48 has 65 536 /64 keys,
  so it can get a fresh rate bucket per offer. Accepted: the LRU never starves a key (a new key
  evicts the oldest bucket, it never shares one), the per-key pending cap only matters per key,
  and the hub-wide pending cap (half the slots) plus the 3 s STUN deadline bound what any number
  of keys can hold; connected phones and reconnects are never affected.
- **Network task** (`webrtc_leg.rs`, tokio): ONE UDP socket, every phone's `Rtc`; `IP_PKTINFO`
  gives each datagram's destination (str0m needs it to pair a local candidate) and the Dante guard
  drops the Dante leg first; `Rtc::accepts` demuxes. Every send names its source
  (`pktinfo::try_send_from`, `IP_PKTINFO` `ipi_spec_dst` = str0m's `Transmit::source`), so a
  0.0.0.0 bind with several host IPs answers each phone from the address it talks to. Opus only
  (`clear_codecs` + `enable_opus`), frame mode; the decoder is `phone_codec::RxDecoder` (FEC + PLC)
  on the packet's seq.
- **ICE-lite (review round 1 🔴2).** `set_ice_lite(true)`: the hub never sends a connectivity
  check, it only answers the phone's, so an anonymous offer cannot aim it at a third address (full
  ICE checked every offer candidate, up to 100 pairs: a reflector / LAN scanner). The offer's
  candidates are filtered anyway (`filter_offer_candidates`: UDP, port >= 1024, unicast, not the
  hub's own, at most 8; `.local` kept). str0m's lite agent drops a pair 15 s after its last check
  (`RECENT_BINDING_REQUEST`) and says `Disconnected`; the hub ends that phone only after the 10 s
  ICE grace below (`why="ICE disconnected"`, 25 s after a vanished phone's last check). **Phase 3
  (TURN) stays lite:** the hub's relayed address goes into the answer, the hub creates a TURN
  permission per plausible offer candidate IP (that is what the filter keeps them for) and answers
  the phone's checks that arrive through the relay; it still never initiates a check. "Not the
  hub's own" compares the HOST candidates only: a phone's relay candidate often has the hub
  relay's IP (one TURN service, shared anycast addresses), and dropping it would leave that phone
  without its permission (found by the forced-relay E2E; `webrtc_turn_relay_42` puts its phone on
  coturn's own IP to pin it).
- **Slot deadlines.** A phone's slot is held 3 s (`STUN_DEADLINE`) for its first valid STUN
  binding request (`is_stun` + `Rtc::accepts`), then 10 s (`CONNECT_DEADLINE`) for ICE + DTLS. A
  phone is also dropped on leave, ICE `Disconnected` past its grace, a dead `Rtc`, an rtc error
  or its replace; its slot frees with a new generation, so a late packet never reaches the next
  phone. Each packet carries its room tick and the RTP time is `(tick - first tick) x 960`
  (`rtp_time_for`), so a packet the full queue dropped still moves the phone's clock on.
- **The ICE grace (intercom#42, the 29.11.2026 SNV drops; design issuecomment-7294358437).** One
  phone lost 7 of 10 sessions to `why="ICE disconnected"` 19-29 s after the start: a short gap in
  its STUN checks (Wi-Fi power save, a roam) made str0m say `Disconnected` 15 s later, and the hub
  ended the session at the first one. `Disconnected` is transient (str0m's own docs: it "may
  resolve just as spontaneously"): when the checks resume, the agent goes back to `Completed`.
  Straight there only when the phone's check carries USE-CANDIDATE (a str0m peer, on every
  check); a browser (libwebrtc nominates a lite peer again only once its pair is writable) goes
  through `Checking` first.
  - On `Disconnected` the phone's `disconnected_since` is set and the journal says `webrtc: ICE
    disconnected, keeping the session for the grace` (`grace_ms`). The session, its slot and its
    audio stay (str0m keeps the pair's destination, so the room still goes out to the phone);
    `/api/state` shows `ice_state: disconnected`, `connected` stays true and the phone still
    counts in `phones_connected`.
  - Back to `Connected` / `Completed` = cancelled, `webrtc: ICE recovered` (`after_ms`). `Checking`
    on the way back, or a second `Disconnected`, keeps the grace running from its first start
    (the pure `ice_grace_step`, unit-tested for the browser's `Checking` path).
  - `ICE_DISCONNECT_GRACE` (10 s) runs out in `drive`'s timeout pass: the session ends as before,
    `why="ICE disconnected"`, plus `grace_ms` on the end line.
  - str0m 0.25 has no `Failed` / `Closed` ICE state; a dead `Rtc` (`why="closed"`), a leave, a
    replace or an rtc error still end at once, also during the grace.
  - Trade-off (accepted): a vanished phone holds its slot 10 s longer (25 s after its last check).
    A phone that reconnects on its own names its old id as `replaces`, which drops the old one at
    once.
  - Rejected: raising str0m's 15 s (a library constant, a fork, and the session would still die on
    the first `Disconnected`); a phone-side fast rejoin alone (an audible gap and a lost slot on
    every short gap).
  - Tests: `hub/tests/it/webrtc_ice_grace_42.rs` (a str0m phone with a radio gap, `ClientOpts::gap` in
    the shared harness `hub/tests/it/webrtc_phone/`): its sends lost for 17 s (`gap_uplink_only`, the
    29.11. shape) and back = the same session and slot, ICE recovered well inside the grace, the
    room heard through the whole gap, its audio in the slot again; quiet both ways for good = kept
    for the grace, then ended; both read the journal (`ICE recovered` + `after_ms`, the end line's
    `grace_ms`). `webrtc.spec.js` (a crashed page) checks the journal too: the grace line and the
    end line with `grace_ms` >= 10000.
- **phones-room thread** (`webrtc_room.rs`, "phones-room", `PaceSchedule` 20 ms): takes H from the
  phones bus ring the block loop feeds (`phones_ring = (pid, ring)`, a `PacedRing`; the Janus
  sender popped the same ring until 1.9.43), each phone's mic from its own
  `PacedRing` (target 2048, cap 5760, reset after 500 ms without packets), pushes Σ mics into the
  `phones` jitter buffer (a `phone_capture` leg), builds outᵢ = H + Σ_{j≠i} mⱼ
  with a skip-self loop (`mix_minus`), encodes Opus FEC no-DTX with `TxEncoder::encode_into` into
  a fixed buffer and `try_send`s it (a full queue counts `room_dropped`). The hub-mix thread only
  pushes the ring (unchanged) and clones the facet's `Arc`.
- **`/api/state` `webrtc`** (top level, omitted without the leg; `WebrtcStateRef` serializes the
  shared counters when the snapshot is serialized): udp_bind, host_candidates, max_phones,
  phones_connected, phones_pending, sessions_started/ended, sessions_never_connected, send_errors,
  offers_refused, offers_rate_limited,
  rx_refused, room_ticks/packets/dropped/
  encode_errors, bus_underflows/overflow_trims/rate_ppm/asrc_phase_frames, tx_interval_ms_sd/max,
  and per phone id (8 hex), display, slot, ice_state, connected, age_s, rx/tx_packets,
  rx_lost_frames, mic_active (a packet above ~-60 dBFS within 1 s: a disabled track sends digital
  silence), mic_rate_ppm. The seed snapshot carries it too (a fresh hub answers with it at once).
- **Journal:** a session is logged at info only once its phone CONNECTS ("phone session started
  (ICE + DTLS up)") and when a connected one ends (why, packets, lost frames); an accepted offer is
  a debug line, and offers that end without connecting are a summary line at most every 10 s with
  the count (`sessions_never_connected` on `/api/state`), never a line each (review round 2 🔵4).
  ICE state changes, renames and errors are logged; never a line per packet. A send the kernel
  refuses (not a full buffer) warns once when sending to THAT phone starts to fail and logs once
  when it works again, both with the count (`SendFailures`, a field of each phone since round 3:
  one failing phone never makes a healthy one log; `send_errors` on `/api/state`).
- **Accepted residual: a forged-source STUN reflection (review round 2 🔵6).** A host that can send
  UDP with a forged source address AND knows an offer's ICE credentials (its ufrag + password, which
  only the offer's own client and the hub see) can make the hub answer a binding request "to" a
  victim. The answer is about the size of the request (~1x, no amplification), it needs a live
  offer (3 s without a valid check, 13 s with), DTLS and media need a two-way path the forger does
  not have, and source forging is a LAN-only capability on the venue network, which the hub already
  treats as trusted (the VBAN legs accept any LAN sender, issue 1431). Accepted, not mitigated.
- **Coming back (intercom#36, event 22.11.2026).** An iPhone (iOS 18.7, Brave) locked or switched
  away is dropped by the hub after 15 s, yet back on the page WebKit still says "connected" for
  ~30 s, and a browser with no inbound audio stats entry left the media watchdog blind: the
  cameraman reloaded 11 times in one morning. Now after the page was hidden, or frozen (a gap in its
  own 1 s ticks), for `RESUME_CHECK_MS` (5 s), `confirmMediaOrRebuild` reads the inbound audio
  packets twice `RESUME_PROBE_MS` (1.2 s) apart: no growth, or no way to tell, rebuilds the session
  at once. Tests: `webrtc.spec.js` "coming back to the page…" and "a page the phone froze…".
  One probe at a time (`probing`), the freeze tick reset by every visibility event (so a return is
  one check, not two), and `sessionLive` (startSession until teardownSession) guards `reconnectNow`
  against a second session in the window before nativePc exists. A live session is kept
  (pinned: "coming back to the page keeps a session whose audio still flows"). Accepted: on a
  browser with no inbound audio stats a VISIBLE main-thread stall of 5 s+ also rebuilds (~1 s of
  audio, never a loop: it needs a new gap).
- **PWA test switch (phase 3):** `?relay=1` (exactly) sets `iceTransportPolicy: "relay"` on the
  native PeerConnection (`nativePcConfig`); without it the browser picks any path.
- **PWA** (the Leptos page since intercom#48 phase B, was `web/app.js`): every session is `startNative` (the `fetchTransport()` switch and the
  Janus path went in 1.9.43): one `RTCPeerConnection` (the `/api/ice`
  servers when TURN is on), one `sendrecv` audio transceiver with an empty sender (or the kept mic
  on a reconnect), offer POSTed after ICE gathering (3 s at most), the answer applied; mic ON =
  `replaceTrack`, OFF = `track.enabled = false`, never a renegotiation; teardown closes the pc and
  `DELETE`s (keepalive), `pagehide` too unless `persisted` (a back/forward-cache page keeps its
  PeerConnection); the next offer names the last id as `replaces`. The backoff, the generation
  counter, `MEDIA_STALL_MS` and the UX are the M3b contract above.
- **Tests:** `hub/tests/it/webrtc_signal_42.rs` (config, matrix, ids, limits, slots),
  `webrtc_room_42.rs` (N-1 with a distinct tone per phone graded by a Hann-windowed Goertzel: own
  tone < -90 dB pure / < -50 dB after Opus; the hub hears every phone and never the bus; slot
  generations), `webrtc_leg_42.rs` (a str0m CLIENT against the real network task + room over
  localhost: tone both ways, 503 / 413 / 404 / rename / leave frees the slot, the flood (10
  never-connecting offers from 10 addresses hold only the pending cap; a reconnect with `replaces`
  is admitted during it; a new phone connects once the flood's slots expire after 3 s), 415 and the
  per-client 429, an offer naming a foreign address that never gets a datagram, the RTP tick
  arithmetic, `is_stun`; round 2: a reconnect claim spent once (recent and live), a key's
  share of the pending offers and forged LAN headers that do not change the key, `SendFailures`; round 3:
  16 phones behind one venue key connect, all reconnect at once and survive a flood from that
  key, a flood with free slots stays inside the caps, a claim comes back after a never-connected
  or a failed reconnect, per-phone send failures, `peek`/`spend`, `offer_rate`, the canonical
  key; round 4: 10 phones behind one key back within 6 s after a restart (page backoff, no
  jitter), reconnects in flight never hold the pending cap, `pending_cap_per_client`), and the
  Playwright `webrtc` project (`webrtc.spec.js` + `webrtc-hub.js` + `webrtc.toml`, the REAL
  binary on the base port + 4..6, started and SIGKILLed by the spec itself): two phones, a VBAN tone
  reaches both meters, A's fake mic reaches B and never A, mic OFF silences B, rename, a closed page
  frees its slot by DELETE, a vanished one (the renderer crashed with CDP `Page.crash`, which never
  answers, so it is not awaited) by ICE (`why="ICE disconnected"` read from the run's hub.log;
  closing the context instead would fire pagehide -> DELETE), a killed hub is reconnected by itself
  (the outage window for console lines ends once the page is connected again). The
  spec serves one still frame for `/interkom.mjpeg` (this hub has no `[video]`; its 503 would be a
  console line). During the kill window only `Failed to load resource: net::ERR_CONNECTION_REFUSED`
  lines are allowed; outside it the console must be empty.
- **The hub's own TURN relay (phase 3, `webrtc_turn.rs`).** The venue uplink is CGNAT: a phone on
  mobile data reaches no host candidate, not even through its own relay. With `[webrtc].turn =
  "cloudflare"` the network task holds ONE allocation on Cloudflare's TURN (UDP to the `turn:` url
  without `transport=tcp`, `turn_udp_server`, resolved to IPv4).
  - **One socket PER ALLOCATION (coordinator, 21.11.2026: the root fix).** The phones' host
    candidates stay on `[webrtc].udp_bind` (fixed port, IP_PKTINFO source-addressed sends,
    unchanged). Every TURN allocation talks from its OWN socket (`bind_turn_socket`, `TurnSock`):
    IPv4 `0.0.0.0:0`, an EPHEMERAL port, one per relay epoch (`TurnTransmit::epoch`; the network
    task binds a socket on an epoch's first datagram and closes every socket
    `TurnRelay::live_epochs` no longer names). Why: an allocation the server still holds answers an
    Allocate from the same 5-tuple with 437 for its whole lifetime (~10 min), and three layers of
    437 handling grew on that one spot (the hub restart on the phones' fixed port, a 437-after-
    release retry window for rotations, `Readopt` for a passing outage, then their channel tables
    carried over wrongly). A new 5-tuple never meets a 437 and a new allocation starts with empty
    permission and channel tables by construction; all three layers are gone. Each socket sends
    plain `send_to` (the kernel picks the source by route, the default route's address, which stays
    the allocation's 5-tuple while the route holds), has `IP_PKTINFO` + the Dante guard
    (intercom#25), and a reader task hands its datagrams (epoch, source, bytes) to the network
    task (`Drop for TurnSock` aborts the reader, so a closed allocation or an ended task leaves no
    reader behind); the relay takes only its TURN server's exact address on a live allocation's
    socket (`TurnRelay::accepts`), anything else (another sender, a late answer on a retiring
    socket) counts in `webrtc.rx_refused`. The
    live socket's local address is `webrtc.turn.local`. The relayed candidate's port is the
    server's, so the box firewall needs nothing new.
  - **Credentials:** `feed_turn_credentials` asks the same `TurnMinter` `/api/ice` serves (its
    cache, its refresher), hands every NEW username/server over (`Command::TurnCredentials`), a
    failure once per change as the reason (`TurnUnavailable`: the facet reads `off` with it when
    the box has no key). The key never leaves the hub; the password never reaches a log, Debug or
    the facet. The minter moved before `start_webrtc_leg` in `main.rs`; `--turn-api` (hidden,
    default Cloudflare's) is the E2E seam.
  - **Own state machine, rtc-turn's codecs.** `rtc-stun` / `rtc-turn` 0.21.1 (`crypto-ring`, ring
    was in the lockfile; no openssl; aws-lc only from str0m's dimpl as before) supply the message
    codecs. rtc-turn's `Client` was read and rejected: a permission per ip:port with no removal,
    all refreshed forever (an unbounded table), the lifetime hidden, and `update_credentials`
    re-signs the allocation with a new username, which RFC 5766 §6.2 answers 441.
  - **States** (`TurnPhase`): waiting -> allocating (unsigned Allocate, 401 realm + nonce, signed
    Allocate) -> allocated (refresh at half the lifetime, 438 retried with the new nonce up to
    twice) | backoff (an Allocate refused or unanswered after 0 / 0.5 / 1.5 / 3.5 s = 7.5 s; 1 s
    doubling to 60 s, reset by a success). **A LOST allocation** = a 437 or no answer on ANY later
    request (Refresh, CreatePermission, ChannelBind, the keepalive), a refused refresh, or an
    expiry (`TurnRelay::lost`): it is ABANDONED (no release on a dead path; it expires on the
    server) and a new one is allocated AT ONCE from a new socket. **The back-off restarts only
    after an allocation LIVED 60 s** (`TURN_LOSS_AT_ONCE_WINDOW`, `restart_backoff_if_settled`),
    never on a mere successful Allocate: each further loss of a younger allocation waits the
    back-off, which keeps doubling to 60 s (review of e6ed4df: a server answering no Binding, or a
    437 on every CreatePermission, made it allocate about once a second forever, each abandoned
    allocation an orphan on the server for 10 min, then 486). A credential change drops a rotation's
    half-made allocation; one that is already up gets its best-effort release first. **A ROTATION** (a new username from the minter)
    allocates with the NEW credential on a new socket while the old allocation keeps carrying the
    phones (`webrtc.turn.rotating`), switches the answers' relayed candidate over once it is up,
    then sends a best-effort release (Refresh LIFETIME 0) with the OLD credential on the OLD socket
    and closes that socket after `TURN_RETIRE_GRACE` (2 s). **A phone still on the old relay loses
    it at the switch and reconnects through the page's media watchdog (`MEDIA_STALL_MS`, about
    4 s)**; that is why the rotation waits while a connected phone is on the relay (a relayed
    datagram within 30 s), never closer than 10 min to the old credential's expiry (the minter
    renews at 2/3 of 24 h, so 8 h of slack). A rotation's new allocation that fails leaves the old
    one in place and is tried again after 30 s (`TURN_ROTATE_RETRY`).
  - **Keepalive (review of phase 3).** An IDLE relay (no phones) sent the TURN server only its
    Refresh every 300 s, while the venue's CGNAT / conntrack drops an idle UDP mapping in 30-180 s:
    the first mobile phone's CreatePermission then left on a NEW mapping (437). Now a STUN Binding
    request goes to the TURN server whenever nothing else went there for 15 s (`TURN_KEEPALIVE`,
    any datagram to the server resets the clock, so a relay carrying media sends none); no answer
    after its retransmissions = a lost allocation. Its answer is not checked further (a Binding
    needs no allocation): it keeps the mapping, the next request's 437 detects a loss. **It needs a
    TURN server that answers STUN Binding:** Cloudflare and coturn do; a coturn run with
    `--no-stun` would not, and every keepalive would then read as a lost allocation.
  - **ICE-lite takes host candidates only** (`is` 0.12 `agent.rs` `add_local_candidate`: "Reject
    non-host candidate due to ice-lite mode"). So the relayed address is added as
    `Candidate::host` (a lite agent only matches the destination a check came to and answers from
    it), and `advertise_relayed` rewrites exactly that SDP line to `typ relay raddr 0.0.0.0 rport
    0` with priority (65535 << 8) | 255: below every host candidate, so a phone on the venue Wi-Fi
    nominates the host pair, never the relay.
  - **Demux:** a datagram on the TURN socket from the TURN server's exact address goes to the
    relay (`NetTask::receive_turn`); a Data indication / ChannelData comes out as (peer, payload)
    and is fed to str0m from the peer TO the relayed address (`deliver`). A transmit whose
    `source` is the relayed address is wrapped (`send_to`) and sent to the server from the TURN
    socket (`after_turn`). The phones' socket is phase 2 unchanged. **Routing a transmit
    (`transmit_route`, review of phase 3):** from a host candidate -> the phones' socket; from the
    LIVE relayed address -> the relay; from anything else (an OLD relayed address still in a
    phone's `Rtc` during or after a re-allocation) -> dropped and counted on `webrtc.turn.tx_refused`,
    never the host socket (a non-local source there is EINVAL, a false `send_errors` warning). No
    log line per refused packet. `/api/state` `phones[].pair` = `host` / `relay` is the path of the
    phone's LAST datagram (str0m reports the nominated pair only in its stats events, not cheaply);
    a rotation counts a connected phone as on the relay while a relayed datagram came within 30 s
    (`relay_recent`, `RELAY_BUSY_WINDOW`).
  - **Permissions** per IP: the GLOBAL IPv4 addresses of the live phones' kept offer candidates
    (`offer_candidate_ips`, `set_wanted` on adopt and sweep; 0.0.0.0/8, RFC 1918, 100.64/10,
    127/8, 169.254/16, 192.0.0.0/24, 198.18.0.0/15, multicast and 240/4 get none: a public TURN service answers 403 and a LAN phone reaches a host candidate;
    the test-only `TurnOptions::allow_private_peers` / hidden `--turn-private-peers` lets the
    loopback tests through), at most `8 x max_phones` (counted in `permissions_refused` beyond),
    refreshed every 240 s only while wanted (the server lets a dropped one lapse at 300 s), a
    refused one (not 437) retried after 60 s. **Channels:** the first relayed send to a peer is a
    Send indication and starts a ChannelBind; ChannelData after, at most `2 x max_phones` live,
    rebound after 300 s while used; numbers 0x4000..=0x4FFF (RFC 8656 §12, `TURN_MAX_CHANNEL_NUMBER`)
    from a reverse map (`chan_peer`), a number still held is skipped. A departed peer's channel is
    REMEMBERED 900 s after its last bind (`TURN_CHANNEL_REMEMBER`: the server keeps a binding 600 s
    and refuses its number / peer to another binding 300 s more): its late ChannelData is still
    accepted, and the same ip:port coming back reuses its number (a new number was a 400 and a
    phone that heard nothing). Past the server's 600 s binding (`TURN_CHANNEL_LIFETIME`) the
    remembered channel is NOT ready: the first send is a Send indication and binds the same number
    again, ChannelData only after. Channels and permissions belong to ONE allocation: a new
    allocation (a loss, a rotation) starts with empty tables. A refused bind (not 437) is retried after 30 s
    (`TURN_CHANNEL_RETRY`), Send indications meanwhile, never failed for life. The table holds at
    most 4 x `max_channels` entries (the oldest departed go first). A send to an IP without a
    permission is refused (`tx_refused`): a permission is not a check, str0m still only answers
    checks. **Accepted (review):** refused binds and permissions still being wanted keep their
    entries until their peer leaves; both tables are bounded.
  - **`/api/state` `webrtc.turn`** (omitted with turn off): state, server, local (the live
    allocation's socket), relayed, lifetime_left_s, rotating, allocations, refreshes, failures,
    last_error, permissions, permissions_refused, channels, rx/tx_packets, tx_refused.
    **Journal:** `relay allocated` (server, relayed), `relay failed, backing off` (error,
    retry_in_s), `the allocation is lost, allocating again from a new socket` (error), `credential
    rotated, allocating with it on a new socket`, `credential rotated, the new allocation carries
    the answers`, `the rotation's new allocation failed`, `off` (reason); sockets, permissions and
    channels are debug lines.
  - **Not verified against Cloudflare itself:** dev1 has no TURN key and the strih boxes were not
    touched (a live event). Phase 4's first step: a hub with `turn = "cloudflare"` reads
    `webrtc.turn.state = allocated` with a relayed address, then a phone on mobile data reads
    `pair: relay`; then let the hub sit IDLE (no phone) for more than 5 min and connect a mobile
    phone again: it must connect at once, `webrtc.turn.failures` unchanged (the keepalive held the
    mapping; a loss would show as a `lost, allocating again` line and failures + 1).
  - **Tests:** `webrtc_turn_42.rs` (the state machine against the in-process `fake_turn` server,
    which keys its allocation by the client's 5-tuple = the relay's socket epoch: 401 -> signed
    Allocate, refresh at half the lifetime and with `refresh_cap`, 438, lost allocations (437 on a
    refresh / permission / bind, no answer, the keepalive) replaced at once from a new socket, the
    back-off series to 60 s, retransmissions + the 7.5 s timeout, the rotation idle / busy / near
    expiry and the old relay carrying the phones until the switch, permissions global + bounded +
    refreshed while wanted, channels (bounded, remembered, rebound past 600 s, retried after a
    refusal, 0x4FFF), wrap / unwrap, `transmit_route`, `relay_recent`, `advertise_relayed`,
    `turn_udp_server`, `offer_candidate_ips`), `webrtc_turn_relay_42.rs` (REAL coturn,
    `hub/tests/it/coturn`: a str0m phone that sees only the relay candidate, tone both ways, every
    datagram it got came from the relayed address, `pair` relay, channels in use; refresh and
    rotation against coturn; a hub restart on the same `udp_bind` allocates at once; coturn frozen
    past the keepalive timeout (`Coturn::pause`) and thawed: a new allocation from a new local
    socket within 5 s, no back-off), and the Playwright `webrtc-turn.spec.js` (two relay-only
    Chromium pages via `?relay=1`, the fake key API + coturn + the real hub, `webrtc-turn-env.js`).
  - **coturn for tests:** `$INTERCOM_TURNSERVER` or `turnserver` on PATH; missing = the tests FAIL.
    It listens and relays on 127.0.0.2 and denies 127.0.0.1 as a peer (the hub's host address), so
    the relay is the only path. CI installs the `coturn` package in the rust, coverage and web-e2e
    jobs. On dev1 (no root): `apt-get download coturn libmysqlclient21`, `dpkg -x` both into a
    scratch dir, and point `INTERCOM_TURNSERVER` at a wrapper that sets `LD_LIBRARY_PATH` to its
    `usr/lib/x86_64-linux-gnu` and execs its `usr/bin/turnserver`.
- **Gotchas:** a top-level `display` binding inside `tracing::info!(... = %display ...)` collides
  with tracing's `display` helper (E0277): rename the binding. Chromium answers a stereo
  `opus/48000/2` rtpmap; the hub encodes and decodes mono, which Opus allows.

### Phase 4 — strih-snv on webrtc (intercom#42)

- **The switch.** The converter (`WEBRTC`, `render()`) emits for strih-snv the `phones`
  participant `adapter = "webrtc"` and `[webrtc]` `udp_bind = "0.0.0.0:6992"`, `turn =
  "cloudflare"`; `max_phones` and `host_ips` stay the hub's defaults. strih-pp (hand-edited) has the same
  `[webrtc]` since v1.9.42; neither has a `[janus]` table since 1.9.43. On strih-pp
  the hub reads its TURN key from `/etc/intercom-hub/turn.toml` (drop-in `30-turn-credential.conf`,
  camera-box, since 18.10) and the Dante guard drops `enp5s0f1.70` from the host candidates; after
  the deploy check `webrtc.host_candidates` (LAN address only) and `webrtc.turn.state = allocated`
  on `https://interkom-pp.newlevel.media/api/state`. Pinned by `deployed_matrix.rs`, `webrtc_signal_42.rs` and the converter pytest.
- **Host candidates on strih-snv: the default is right, no `host_ips`.** The box has `enp7s0`
  10.77.9.202 (the LAN) and `enp7s0.70` 10.77.7.202 (the Dante VLAN). Both are RFC 1918, so
  `is_lan_candidate` alone would offer both. The hub drops the Dante one through `is_excluded` =
  `DanteGuard::is_dante`: the guard is built from `[dlink] iface = "enp7s0.70"` (its addresses and
  subnet) before `start_webrtc_leg` reads the interfaces. tailscale / docker interfaces are left out
  by name. A literal `host_ips` would pin a DHCP address into a generated file. Check after the
  deploy: `/api/state` `webrtc.host_candidates` lists only `10.77.9.202:6992`.
- **TURN credentials: nothing new on the box.** `turn = "cloudflare"` takes its credentials from the
  same `TurnMinter` `/api/ice` already uses (`--turn-config`, default
  `/etc/intercom-hub/turn.toml`, read through the unit's `turn.toml` systemd credential drop-in that
  camera-box's setup-strih writes). A box without the key reads `webrtc.turn.state = off` with the
  reason; the phones on the venue Wi-Fi still connect on the host candidate.
- **`--check-config`:** `intercom.strih-snv.toml loads (12 participants, 208 points)` (since intercom#69).
- **The fallback** (the Janus leg) is gone with 1.9.43: going back is camera-box pinning v1.9.42
  (its TOMLs still carry `[janus]`, its hub still has the leg), never a config edit on this
  release, which refuses `adapter = "janus"` and a `[janus]` table at load.
- **Live checks after the deploy (the supervisor, in this order):**
  1. `curl -s http://strih-snv:8790/api/state | jq .webrtc.turn` -> `state: "allocated"` with a
     `relayed` address, `failures` 0, and `.webrtc.host_candidates` = the LAN address only.
  2. A browser through the tunnel (`https://interkom.newlevel.media/?relay=1`): it connects, and
     `/api/state` `webrtc.phones[].pair` reads `relay` for it (the forced-relay path through
     Cloudflare's TURN), with a clean console.
  3. Later, a real phone on mobile data after the hub sat IDLE (no phone) for more than 5 min:
     it connects at once with `pair: relay` and `webrtc.turn.failures` unchanged (the keepalive held
     the CGNAT mapping; a loss would show a `lost, allocating again` journal line).
