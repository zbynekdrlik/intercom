---
paths:
  - "hub/**"
  - "vban/**"
  - "web/**"
  - "tests/**"
  - "intercom.*.toml"
  - "scripts/vbmatrix_to_intercom_toml.py"
  - "systemd/intercom-hub.service"
---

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

The full text of this rule is in `.claude/rules-reference/strih-intercom.md`, which is not loaded automatically: before you change this area, grep that file for the topic, or take the line number from the index, and read that section there.

## Index of the full text (line number: section)

- 16: The workspace crates
- 30: `/api/status` — the hub on the av-rig contract (intercom#69)
  - 38: Hub health = the hub's own problems only:
  - 43: **Links:** one per participant that holds a connection (not `adapter = "none"`, not a 0/0 unrouted one like `mbc`), `kind` = the adapter…
  - 58: "Rising" = rose within `RISE_WINDOW` (60 s)
  - 63: `to` and `detail` per the agreement with dcontroller (issue comment 7493270161):
  - 87: `run_id` = 32 random hex from `/dev/urandom` per process (a change = the hub restarted).
- 91: `/api/config` + `/api/schema` + `/api/sources` — dcontroller sets the sliders and the pip (intercom#69)
  - 96: `GET /api/config` = `{levels: {<slider>: {db, muted}}, pip: {enabled}}` (`pip` only on a hub with listener legs AND sliders: without…
  - 100: `PUT /api/config`, in this order: the TCP peer (`ConnectInfo`, never `X-Forwarded-For` / `CF-Connecting-IP`) must be a site controller AND…
  - 118: `GET /api/schema` = JSON Schema 2020-12: per slider an object titled with its label, `db` a number (`unit: "dB"`, `minimum` / `maximum` =…
  - 121: The allowlist is a SITE file, never a shipped TOML (the repo is public).
  - 135: The loopback `:8791` controls are unchanged; `/api/state` is unchanged.
- 137: The cambox wire contract (keep byte-identical — never break it)
- 158: Each return leg follows its own stream's source (issue 1431, a joint event)
  - 165: `hub/src/return_addr.rs` (pure).
  - 171: **The locks.** The receive task keeps a `LearnFilter` (the accepted source IP + a candidate per participant) and takes the table's lock…
  - 179: **IPv4 only.** The senders are IPv4 sockets: an IPv4-mapped source (`::ffff:a.b.c.d`, a dual-stack `vban_bind`) is learned as its IPv4…
  - 181: **`/api/state`:** each leg's `return_addr: {addr, source}`, `source` = `learned` / `configured` / `unresolved`; absent on a participant…
  - 183: Both venue hubs list cam1-7.
  - 187: N-1 and the sockets are unchanged:
  - 189: The "never send VBAN to a real cambox while another hub is live" rule holds only while the two venue hubs are on separate camera LANs.
  - 195: **The rig LAN is trusted:** a host sending a steady `camN` stream redirects that leg, as it could already inject audio into it.
  - 197: Known limit: a muted cambox sends nothing
  - 201: Tests: `hub/tests/it/return_addr_1431.rs` (the table, the filter, `/api/state`, both TOMLs' legs, the PP mesh, the `main.rs` wiring anchor)…
- 206: The N-1 (mix-minus) invariant — enforced structurally, not by config
- 214: The converter + the fixture-parity rule
- 246: NEVER send VBAN to a real cambox while the Windows strih is its live hub
- 266: M1b — repointing ONE cambox at the Linux hub (`CAMERA_BOX_INTERCOM_TARGET`)
  - 271: `CAMERA_BOX_INTERCOM_TARGET=<host>`
  - 278: **The `/run` drop-in** carries that env into the systemd unit without touching the ro root: `scripts/lib/intercom-target-dropin.sh` builds…
  - 291: This lib is a **supervisor tool** — it is deliberately NOT wired into `recording-e2e.sh` / `rig-mode.sh`.
  - 295: **NEVER repoint cam2-7** at strih-snv before the M4 cut-over — those camboxes are on the LIVE Windows strih, and a second hub sending VBAN…
  - 298: The M1b live-loopback recipe (ran 19.9.2026 — what actually worked)
- 338: M2 — the local PipeWire audio bridge (issue 1344, DONE)
  - 352: The last VB-Matrix function the strih-snv notebook lacked: local audio I/O.
  - 357: Root cause (corrected 20.9. — the OBS program is a NETWORK stream, not the MiniFuse)
  - 388: The two directions (`hub/src/local_audio.rs`)
  - 411: The converter + the OBS input
  - 425: Provisioning + the DynamicUser decision (setup-strih step 12)
- 449: 24.9.2026 production audio fix (issue 1345, design comment 5813703805)
  - 454: The operator heard nothing.
  - 466: **The capture ring.** The MiniFuse drives the graph at quantum 1024 (`clock.quantum 1024`, ALSA `period-size 1024`), so `pw-cat --record`…
  - 472: `pw-cat --latency` takes SAMPLES or a time unit, never `N/rate`.
  - 486: **Talkback gain.** `TALKBACK_MAKEUP_DB` (converter, +12 dB) is added to every cutters → phones/camN point.
  - 491: **Stale streams.** Once a stream has had no packet for > `STALE_STREAM_MS` (500 ms), it stops counting underruns, and its `level_dbfs`…
  - 494: **Mono camboxes.** The camboxes send MONO VBAN (`channels = 1`).
- 499: VBAN legs — fixed target fill + the resampler (issues 1401 + 1461)
  - 511: Who gets which buffer (`inputs::input_buffers`, tested on the deployed TOML).
  - 534: The policy lives in the std-only `vban_jitter::NetworkFill`
  - 574: Underruns, mutes, stalls (`vban_io::JitterBuffer`).
  - 581: **Observability.** - `/api/state`, every resampler leg (VBAN and the card capture): `jitter: {target_frames (fixed), depth_frames (1 s mean…
  - 598: The program audio delay is fixed
  - 601: Supervisor live check after a hub deploy (lane 1):
  - 611: The egress: a fill target on every pw-cat pipe, one non-blocking socket per VBAN destination (design comment 5979128757, live findings…
  - 787: The real-time block loop (design 5980775411)
  - 792: **Tests + the bench.** - `tests/it/asrc_1461.rs`: the resampler (unity ratio at phase 0 = a delayed identity, DC gain 1 at every phase and…
  - 811: Issue 1461 lane 2 (the egress + the phones)
- 814: VBAN rate — the hub honours the header sample rate (issue 1345, 24.9.2026)
  - 816: **The live cause.** `fohabl-strih` from the FOH desk (10.77.7.30) arrives at VBAN rate index 4 = **96 kHz**, 103 frames × 2 ch per packet…
  - 820: **The seam.** `vban_io::decode_packet` / `route_packet` carry the header rate.
  - 832: **Observability.** `/api/state`, VBAN participants only: `sample_rate` (omitted before the first packet) + `rate_rejects`.
  - 837: A known stream that does not decode is counted, never silent (issue 1467).
  - 866: The hub binary of the checkout's own commit (issue 1467).
  - 880: **Shared FIR.** The Kaiser taps + the stateful `FirDecimator` live in `intercom-audio`'s `fir` (the PCMU decimator that also wrapped it…
- 884: M3a — the Janus audio edge (issue 1345) — REMOVED in 1.9.43 (intercom#42)
- 903: Milestone map
- 921: Gotchas folded from the M1 review
- 942: Verification
- 965: 25.9.2026 phone audio: a paced 20 ms sender + Opus (issue 1345, design comment 5828489060)
  - 972: The cause was a send beat, not the network.
  - 976: Rule: a packetized egress whose packet duration is NOT the block duration gets its own clock.
  - 986: The block period is exact (`phone_pacing::hub_block_period`).
  - 990: The ring is a resampler leg (issue 1461 lane 2; the 1 ms splice servo is gone).
  - 1007: **The phones' INGRESS** is the resampler leg too (`JitterBuffer::phone_capture`, target 2048 or the phones' `target_ms`), fed by the…
  - 1009: **`rx_gap`** treats only a backward step of up to `MAX_MISORDER` (100) as late.
  - 1012: The egress audit ("everywhere", owner 25.9.).
  - 1024: Opus (`phone_codec`, the only codec since 1.9.43; PCMU went with Janus).
- 1035: M3b — the phone PWA (served by the hub) + the LAN-HTTPS interkom front (issue 1345)
  - 1044: The embedded phone PWA — the Leptos UI (`ui/`, page `phone`) + `web/`, served by `hub/src/http.rs`
    - 1046: Since intercom#48 phase B (1.9.44) the page is the Leptos UI
    - 1053: **Embedded, self-contained** (the bkshading model): the hub serves the UI from `ui/dist` (`hub/build.rs`, `ui_assets::ui_routes("phone")`)…
    - 1061: The page contract — the phone UX rework (owner ruling 25.9.2026, design comment 5828494404).
    - 1099: **Console-clean discipline** — the page (was `app.js`) NEVER writes to the console; every hub / session / picture failure becomes visible…
    - 1105: The MJPEG picture contract with M3c (issue 1347)
    - 1112: **The icons** are generated by `web/gen-icons.py` (stdlib zlib+struct PNG writer, no dependency — the bkshading `gen-icons.py` pattern) as…
  - 1116: The LAN-HTTPS interkom front — the SECOND site rendered by `scripts/lib/shading-https.sh`
    - 1118: The shading-https lib is GENERALISED: `shading_https_site_content <host> <upstream> [extra] [fronted] [served] [aliases]` — an empty…
    - 1130: Production hostnames as GENERATED config (issue 1345 M4).
    - 1143: `scripts/dev1-shading-https-install.sh` gains `--site interkom|shading` (default `shading`, existing behaviour unchanged) + a repeatable…
    - 1151: Supervisor-only live steps
  - 1156: Verification (M3b)
- 1191: M3c — Interkom picture (MJPEG) (issue 1345)
  - 1198: The pipe: NDI low-bandwidth → decimate → JPEG → multipart
  - 1211: Keep-alive runtime (reconnect-safe)
  - 1222: The routes (`hub/src/http.rs`)
  - 1240: Config (`[video]` table) + the dev source pointer
  - 1255: How to verify
- 1267: Diagnosing phone dropouts from the box logs (issue 36, 20.11.2026)
- 1283: The per-event phone report + why a phone was gone (intercom#36, owner 7.12.2026)
  - 1288: **The report:** `scripts/phone_report.py` (stdlib; `tests/python/test_phone_report_36.py`).
  - 1294: **What it reads** (`webrtc_leg.rs`, keyed by `phone` = short id and `display`): `phone session started` (+ `reconnect_of` = the id whose…
  - 1303: Rows are PHONES, not names
  - 1309: The page's report (`away`).
  - 1319: **Causes -> sides:** `hidden` (screen locked / app in background), `frozen` (a gap in the page's own 1 s ticks; ignored on a hidden page)…
  - 1331: **Limits.** The web has no "screen locked" signal apart from Page Visibility, so locked and background are one class.
  - 1334: **Gotcha (tests):** a pytest loading a script with `@dataclass` through `importlib` must put the module into `sys.modules` before…
  - 1337: **E2E** (`webrtc.spec.js`, the hub's `hub.log`): a page hidden past its session reports `hidden` with its hidden time and `reconnect_of`…
- 1341: The service worker must never proxy the picture stream (issue 1379, 27.9.2026)
  - 1343: **What broke.** `web/sw.js` answered every fetch with `respondWith(fetch(event.request))`, including the endless…
  - 1351: **The rule for `sw.js`.** - Requests in `STREAM_PATHS` (matched on the URL pathname, so the `?t=` buster still matches) and every non-GET…
  - 1371: **The regression tests** (`tests/e2e/`, shared helpers in `picture-helpers.js`) never neutralise the worker. - `picture-sw.spec.js` waits…
  - 1413: Gotcha: in Playwright's headless WebKit, `drawImage` of ANY `captureStream`-fed `<video>` reads transparent `[0,0,0,0]`.
  - 1419: **Local run on dev1.** `npm ci` in `tests/e2e`.
  - 1422: After merge (supervisor).
- 1427: M3 live findings on strih-snv / dev1 (19.9.2026) — read before the phone test or the M4 cut-over
- 1454: The in-hub WebRTC phone leg (intercom#42, phases 1-4)
  - 1462: **Crate:** `str0m = "=0.25.0"`, `default-features = false`, `features = ["rust-crypto"]` (sans-IO ICE + DTLS + SRTP; pinned exactly…
  - 1468: **Config** (`webrtc_signal::WebrtcConfig`, `deny_unknown_fields`): `[webrtc]` `udp_bind` (default `0.0.0.0:6992`, a fixed port, IPv4 only…
  - 1479: **Signalling** (`webrtc_http.rs`, merged next to `http::router`, so `AppState` is unchanged): `GET /api/phone` -> `{"transport":"webrtc"}`…
  - 1486: The offer route is public
  - 1493: Who may hold a slot (`reserve`, review rounds 1-3).
  - 1530: The client key (`client_key`, review round 2 🟡1).
  - 1541: Accepted residual: an IPv6 /48 (review round 3).
  - 1546: **Network task** (`webrtc_leg.rs`, tokio): ONE UDP socket, every phone's `Rtc`; `IP_PKTINFO` gives each datagram's destination (str0m needs…
  - 1553: ICE-lite (review round 1 🔴2).
  - 1567: **Slot deadlines.** A phone's slot is held 3 s (`STUN_DEADLINE`) for its first valid STUN binding request (`is_stun` + `Rtc::accepts`)…
  - 1573: The ICE grace (intercom#42, the 29.11.2026 SNV drops; design issuecomment-7294358437).
  - 1606: **phones-room thread** (`webrtc_room.rs`, "phones-room", `PaceSchedule` 20 ms): takes H from the phones bus ring the block loop feeds…
  - 1614: **`/api/state` `webrtc`** (top level, omitted without the leg; `WebrtcStateRef` serializes the shared counters when the snapshot is…
  - 1623: **Journal:** a session is logged at info only once its phone CONNECTS ("phone session started (ICE + DTLS up)") and when a connected one…
  - 1631: Accepted residual: a forged-source STUN reflection (review round 2 🔵6).
  - 1638: Coming back (intercom#36, event 22.11.2026).
  - 1651: PWA test switch (phase 3):
  - 1653: **PWA** (the Leptos page since intercom#48 phase B, was `web/app.js`): every session is `startNative` (the `fetchTransport()` switch and…
  - 1661: **Tests:** `hub/tests/it/webrtc_signal_42.rs` (config, matrix, ids, limits, slots), `webrtc_room_42.rs` (N-1 with a distinct tone per phone…
  - 1686: The hub's own TURN relay (phase 3, `webrtc_turn.rs`).
  - 1828: **Gotchas:** a top-level `display` binding inside `tracing::info!(... = %display ...)` collides with tracing's `display` helper (E0277)…
  - 1832: Phase 4 — strih-snv on webrtc (intercom#42)

<!-- rules-split 6b3107c3 095f345f 3154ce4d 2adeb6c8 9ce6bc9e b2401791 3af20cc9 38894aa5 cc070d1c d1230d19 97b49012 86646465 ecb26510 -->

## Newest sections, in full

## The in-hub WebRTC phone leg (intercom#42, phases 1-4)

[… the earlier parts of this section are in the reference file]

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
