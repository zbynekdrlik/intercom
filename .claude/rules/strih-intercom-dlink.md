---
paths:
  - "hub/src/dlink_leg.rs"
  - "hub/tests/it/dlink_5.rs"
  - "hub/src/inputs.rs"
  - "intercom.strih-snv.toml"
  - "intercom.strih-pp.toml"
  - "hub/src/dante_guard.rs"
  - "hub/src/pktinfo.rs"
  - "hub/src/http_serve.rs"
  - "hub/tests/it/dante_guard_25.rs"
  - "hub/tests/it/dlink_*_56.rs"
  - "hub/tests/dlink_late_pass_56.rs"
  - "hub/tests/it/support/dlink_sim.rs"
  - "hub/examples/dlink_56_*.rs"
---

# The hub's own Dante device: dstack `dlink` in process (intercom#5)

Owner ruling (dstack#20, 1.11.2026; dstack#68, 2.11.2026): every app carries its own Dante device;
no relaying between apps. The embeddable part is dstack's `dlink` crate at its default latency terms (the 15 ms
reference path each way; owner 4.11.2026: robustness over low latency), normal priority, no pinning, Dante PTP followed in process (UDP 319, the unit's one
capability) with the dsync service as fallback (a loopback UDP poll, works under the sandbox). strih-snv, and since intercom#32 (18.11.2026, the PP rig upgrade) strih-pp: `strih-pp-intercom` on
`enp5s0f1.70`, dsg (Dante name `soundgrid-pp` since 27.12.2026) `STREAM master L/R` (96 kHz) as `dsg_dante`, the PP program feed. Since the cut-over
(3.11.2026, FOH turned its VBAN `fohabl-strih` off) the Dante device is the FOH program feed.

## The pieces

- **Config:** the optional `[dlink]` table (`dlink_leg::DlinkConfig`, `deny_unknown_fields`):
  `name`, `iface`, `rx` (channel names), the optional latency terms `network_latency_ms` / `receive_buffer_ms` (ms with decimals; dlink
  v0.6.106, dstack#244: (a) `Config::network_latency_ns`, default 1 ms, and (b)
  `Config::receive_buffer_ns`; P = (a) + (b). Unset, P / W / the RX path are exactly the old 15 ms
  budget's; the removed `latency_ms` fails the load, intercom#28), `state_file`
  (`/var/lib/intercom-hub/dlink.toml`), and `arc_port` / `cmc_port` / `flows_port` (all three or
  none), `process_id`. **No flow port base** (intercom#28, dstack v0.6.117 #264): a device's
  flow ports come from its slot (ARC port - 4440 = k: RX `29800 + 64k` .. +31, TX the next 32,
  inside 29800-31847, the range camera-box's generic Dante-leg filter accepts; camera-box#1519 deploys
  the v0.6.118 hub together with that filter, so the old 30100-30131 nft opening is never the only one); strih-snv's hub
  device is slot 1 (RX 29864-29895), strih-pp's slot 2 (ARC 4442 / cmc 8802 / flows 4457, RX
  29928-29959), OBS's strih-obs slot 0 on each box. `rx_port_base` / `tx_port_base` fail
  the load. An ARC port outside 4440-4471 has no slot, and dstack refuses to start it: the tests' own
  devices use slots 29-31 (dev1 holds slot 0 on its routed address). `Matrix::from_toml` runs dstack's own
  `Config::device()` and `Config::split()` checks, so a bad table fails the load, and keeps the
  split (`DlinkConfig::latency`) for `/api/state`. Exactly one `adapter = "dlink"`
  participant iff the table; input only, `in_channels` 1..=rx.len().
- **Declared subscriptions** (dlink v0.5.12): `[[dlink.subscribe]]` with `rx` (our RX channel by
  its NAME in `rx`; the hub turns it into dstack's 1-based number), `tx_channel`, `tx_device`
  (Dante's names). An unknown or repeated `rx` fails the load. At start an RX channel the
  state_file holds no subscription for takes the declared one; one Dante Controller sets is saved
  and wins. Declared ones are never saved (v0.5.12; v0.5.11 saved them with the next save, so a
  TOML edit stopped reaching the channel); a Controller change of the channel clears the mark.
- **strih-snv's mapping** (dcontroller's rename of 20.12. and 22.12.2026, dcontroller#164, intercom#91, #108; 96 kHz):
  `foh-card-snv` `PA 0DB L` / `PA 0DB R`, `band-snv` `CLICK BEAT 3` /
  `GUIDE IEM`. dcontroller owns the names; a TX rename must follow in the converter's `DLINK`, which
  counts only when the state file is lost.
- **strih-pp's mapping** (intercom#32, owner 18.11.2026, the PP rig upgrade): dsg's `STREAM master L` /
  `STREAM master R` (96 kHz) as `dsg_dante`. Since LV1 stopped sending VBAN `strih` to strih-pp
  (18.11.2026, the vestibule went silent) it took every lv1 point, the SNV cut-over pattern: the
  vestibule HDMI at unity (since intercom#85 dstack's dlisten plays it, not the hub), the cutters'
  cans at -8 dB; the dead lv1 leg left the TOML on 22.12.2026
  (intercom#69), so the program never sounds twice. The PP TOML
  is hand-edited (the converter generates strih-snv only), so a dsg TX rename must follow in
  `intercom.strih-pp.toml` `[[dlink.subscribe]]`.
- **A running flow of zeros is a SOURCE question, not ours:** 1.9.6 had status 9 and a granted
  flow from the card, yet -120 dBFS; the wire carried zero audio bytes because FOH had moved
  Ableton off the card. Ask dstack/dasio what feeds the TX channel now before touching the hub.
- **`/api/state` `dlink.rx[]` (dlink v0.6.3 `Link::rx_channels`, read every 200 ms):** per RX
  channel `rx`, `name`, `tx_channel`, `tx_device`, `status` (Dante's label), `state`
  (`connected`/`pending`/`error`/`idle`, absent = not subscribed), `flow`, `packets`, `written`.
  `written` standing still while `connected` = a lost flow (journal WARN `connected but no samples
  — the flow is lost` after `RX_STALL` 1 s, `RxWatch`; each new state restarts that timer, so a
  reconnect, or the start, gets 1 s for its first samples); growing `written` over -120 dBFS = a quiet source. Each
  state change logs once (an `error` at warn). Two transmitters on one address must show two
  `flow` numbers (v0.6.2 keys a transmitter by its flow-control address and port; v0.5.x put
  master-asio-dante and band-asio-dante into ONE flow).
- **`blocks` / `running` / `ends 0` never prove a flow.** dlink's pump runs on the media clock with
  or without an RX flow, so a lost flow reads as a running device at -120 dBFS (1.9.7, 3.11.2026:
  audio 03:16:04-03:17:51, then TX_FAIL with the pump still counting; called a PASS by mistake).
  Audio is proven only by dstack reading RX status 9 from the Dante side AND a level above -120
  held over time; a level that drops to exactly -120 mid-music is a flow question first.
- **The network rate (dlink v0.5.20, `network_rate`):** a Dante flow needs both ends at ONE rate.
  The FOH Dante sources run 96 kHz, so a device at the hub's 48 kHz showed every subscription as
  status 21 (TX_FAIL; v0.5.20 reads 16, format mismatch, with a warning naming both rates) and no
  RX flow: `-120 dBFS` on `foh_dante` with a healthy pump and 0 drops. Silence plus a running
  device is NOT a quiet FOH: ask dstack to read the RX status from the Dante side (dev1 is not on
  VLAN 70). `network_rate = 96000` runs the device at 96 kHz and dlink converts to the hub's 48 kHz
  (v0.5.20: a 2:1 half-band step, 0.16 ms each way, 1x/2x only; v0.6: `Rated`, any Dante rate,
  `Config::converts()` replaced `halved()`).
- **The cut-over (converter `DANTE_REPLACES = "fohabl"`):** every fohabl point (cutters -8/-10 dB,
  speakers) reads `foh_dante`, same channel/output/gain; `rx` order = fohabl-strih's channel
  order. The VBAN fohabl leg is dropped (intercom#69), and so are lv1/mbc (dead on the 13.12.2026 event).
- **Changing `rx` names over a saved state (dstack v1.5.3, dstack#718):** the state file records the
  config's channel names (`#@` lines). A name the TOML changes wins and the channel keeps its
  subscription; a name set in Dante Controller stays while the TOML keeps its own. At the first
  start over a file without the record (written before v1.5.3) the saved names stay and the TOML's
  are recorded, so a rename made before that start is ignored for good: change the name once more, or
  in Dante Controller. Only a saved name that clashes with another channel's TOML name gives way.
  Routing is by number, so audio is unaffected. The hub pins the names with and without the record
  (`strih_snv_s_device_loads_over_the_phase_1_state_file`); the rest is dstack's own test matter. Which source feeds Master/Click is the
  owner's call, and the TX names belong to that device: dstack never picks them.
- **Two devices on one address** (the hub + OBS's strih-obs) need distinct ARC/CMC/flows ports and
  process ids; the info port 8700 is shared by dstack itself. camera-box's nft names the RX range.
- **The crossing:** dlink's pump calls `RxProcessor::process` once per device block, converted to
  the hub's rate by `Rated` with `network_rate` (dstack rule I7: no alloc, lock, syscall or log). It only copies RX as i16 into the lock-free `SampleRing`. The
  `dlink-rx` thread drains whole hub blocks into the participant's `JitterBuffer::card_capture`
  leg with `push_at` (the card leg's path), so the issue-1461 resampler crosses the clock. Never
  push into the JitterBuffer from `process` (it locks and allocates).
- **Supervision:** the `dlink` thread starts the `Link`, polls `ended()` every 200 ms, restarts
  with `restart_backoff`; a start failure logs once per distinct reason. `main` stops the leg after
  the HTTP server's graceful shutdown so the device sends its goodbyes.
- **The clock: the in-process PTP follower, the dsync service only as fallback (owner, 4.11.2026
  10:26, verbatim on dstack#1).** Every dstack device follows Dante PTP in process (dsync-ptp) like
  DVS. The follower binds UDP 319, so the unit grants `AmbientCapabilities=CAP_NET_BIND_SERVICE`
  (ambient: holds for setup-strih's non-root `User=`) with `CapabilityBoundingSet` of that one cap.
  camera-box owns the box side: nft lets UDP 319/320 in, verify-strih item 16 expects the cap.
  Healthy log: the LAST dstack `media clock source` line reads `source=Internal` (dsync-ptp; camera-box
  verify item 16 grades it); `source=Service` plus "port 319
  needs CAP_NET_BIND_SERVICE" means the grant or the firewall is missing. History: a rig rule
  relayed at 10:19 the same day said the opposite; the owner's later word replaced it. A relayed
  rule that contradicts a verbatim owner decision: find the decision's ticket before changing the
  unit. Pinned by `the_unit_lets_the_ptp_follower_bind_port_319_and_grants_no_other_capability`.
- **No CPU pinning (owner, dlink v0.6.28):** dstack removed `Config::pump_cpu` / `io_cpu` /
  `rx_cpu` ("no CPU pinning for dlink apps"); hub 1.9.14's `[dlink] pump_cpu` / `rx_cpu` keys and
  hub-mix's reserved-CPU exclusion went with them (1.9.15), and camera-box dropped its pinner. A
  config still naming them fails the load (`deny_unknown_fields`). Do not re-add pinning: a pump
  losing blocks under load is a dstack matter.
- **W of an RX-only device = 15 ms (dlink v0.6.32; `dlink::RX_WORK_MARGIN_NS` since v0.6.106):**
  the hub is RX-only, so its pump margin is 1440 samples at 96 kHz, not 576;
  P and the RX path are unchanged (P was 13041666 ns then; strih-snv 26 ms since intercom#92). A late pump catches up instead of re-bootstrapping.
  The pump WARN's `max_process_us` is that second's max.
- **The unit:** `StateDirectory=intercom-hub` (ProtectSystem=strict leaves nothing else writable).
- **`/api/state`:** `participants[].dlink` on the dlink participant only: device, iface,
  `latency` (the split's terms in ns: `network_latency_ns`, `receive_buffer_ns`, `latency_ns` = P,
  `rx_handoff_ns`, `work_margin_ns`, `rx_path_ns`; was the budget `latency_ms` before hub 1.9.23), rx_channels, running, starts, ends, blocks, ring_frames, ring_dropped_frames. The
  participant's `jitter` facet is the resampler leg's as on the card capture.

## Tests

`hub/tests/it/dlink_5.rs`: the ring (order, wrap, drops), `to_i16`, the processor, the drain, every
matrix refusal, the ports reaching `DeviceConfig`, the facet, the unit, and one REAL dlink device
on `Clock::System` hearing its own test TX tone through `RxProcessor`, subscribed only by the
TOML's `[[dlink.subscribe]]` (no seeded state file; dstack's own dlink test
shape; one device per test file, the timing profile is process-global). The test needs `dstack`
as a dev-dependency at the SAME tag as `dlink` (one dstack in the lockfile).

## License

`intercom-hub` is GPL-3.0-or-later since intercom#5 (owner 2.11.2026): it links dstack's GPL-3.0
`dlink`. `intercom-vban` stays MIT; camera-box links only that crate, never the hub.

## Moving the dstack version

Both `dlink` and the `dstack` dev-dependency move together in `hub/Cargo.toml`; then
`cargo update -p dstack`. A Dante need or bug goes to dstack over peer; intercom only moves the tag.
**One dstack version for every app (owner, dstack#399, 18.11.2026):** dstack checks the pins once a
week (Wednesday morning) and sends ONE upgrade ask with notes measured from our pin; take that tag
then, release, and send dstack and camera-box the tag + the
`intercom-hub-linux-amd64.tar.gz.sha256` value.
The resend server (v0.6.261, on for dlink's `normal` profile) listens on UDP `31848 + slot`
(strih-snv 31849, strih-pp 31850): the box's leg filter must let it in (dstack's generic filter
covers 29800-31879). Since v0.6.313 the hub's device asks every dstack source
for lost packets by itself (Dante hardware is never asked) and warns after 60 s without an answer
(`dstack_resend=` in its record): look at the SOURCE's version and filter first. Only a service in
`dleg.slice` may send on strih-snv's Dante leg (dstack#629): camera-box's drop-in puts the hub there. A consumer workspace does NOT get dstack's `[patch.crates-io] cpal`
(v0.6.293); the hub has no cpal, so nothing to add.
Read dstack's CHANGELOG between the two tags first: a `Port:` line names an API that moved
(v0.6.22: `Config::latency_ns` gone, `budget_ns` replaces it) and a test that pinned the old value.
Then run the 96k test under CPU contention before pushing: CI's Coverage runner is slow enough to
expose a pump-margin regression a quiet dev box hides (v0.6.22/v0.6.23 shrank W and lost blocks;
fixed in v0.6.24). Recipe: pin the test and two shell busy loops (`while :; do :; done`, killed by
PID, never `pkill -f`) to one core with `taskset -c 0`, then
`taskset -c 0 cargo test -p intercom-hub --test it dlink_5::a_96k_transmitter`, three times.
A failure prints both devices' `Link::status()` JSON: read `engine` (`overruns`, `rebootstraps`,
`missed`, `max_process_us`), `rx[].gaps` and `tx[].holes` to tell which side lost the tone. Since v0.6.25 the journal also carries a 1/s WARN `engine pump lost or overran blocks this second` (deltas, `max_process_us`, B/W/P/offset): a tone gap in that second is the pump, one without it is the flow.
**Keep `[profile.dev.package.rubato]` and `[profile.dev.package.dstack-resample]` at `opt-level = 3`** in the workspace `Cargo.toml` (dlink docs, v0.6.25): unoptimised,
rubato (dlink's converter, under dstack-resample) took 2.3-3.3 ms per 1.33 ms 96 kHz block, so every
debug/llvm-cov block overran and the pump kept restarting (4.11.2026; dstack and dlink at opt 3 did
not help, rubato alone did). Release builds read 0 overruns either way.

**Never pin dstack v0.6.98 (12.11.2026).** Its `Link::start` waits with no limit for a missing
iface (dstack#225) and ignores the hub's stop flag, so `leg.stop()`'s join hangs a hub shutdown
until systemd's SIGKILL. dstack#230 restores the fail-at-once start (the `supervise` loop's
stop-aware backoff stays the only wait) and adds `Link::start_until(config, &AtomicBool)`; take
the tag after v0.6.98, which dstack announces over peer. On any dstack move, check that a missing
iface still lets the hub stop within `dlink::STOP_WAIT`.

## The other sockets stay off the Dante leg (intercom#25, dstack two-networks.md §4)

dstack owns the one standard for a PC with a Dante leg (`docs/two-networks.md`). For an app that is a
Dante device and a LAN service, its ruling on intercom#25 is **option B**: listen on all addresses and
drop at once whatever arrives on the Dante leg. That way a LAN address that changes needs no rebind,
and the box's nginx keeps `127.0.0.1:8790`.

- **`dante_guard::DanteGuard` is the one decision point.** The Dante leg is the union of two sets:
  - the dlink `iface`: its ifindex, every IPv4 on it and their subnets, re-resolved every 2 s;
  - `DANTE_SUBNET`, §4's per-app setting (env, CIDR, comma list). The site's subnet is never in
    this public repo.

  Neither set means no filter (stream-snv, stream-pp). A malformed `DANTE_SUBNET` stops the hub at start. The
  iface part counts only once the interface exists. strih-snv's and strih-pp's NM VLANs (strih-pp:
  `vban-dante70`, camera-box 18.11.2026) are up before the hub starts (NM-wait-online + the
  unit's `After=network-online.target`); anywhere else, set `DANTE_SUBNET` for cover from the first second.
- **TCP:** `http_serve::serve` is the hub's own accept loop. axum 0.7's `serve` has no accept hook:
  its `make_service` future is `Infallible`. The loop drops a stream whose local **or peer**
  address is Dante before reading a byte. Linux accepts a packet for any local address on any
  interface, so a Dante host that dials the LAN address over the Dante leg is caught by its own
  address. The rest is served through hyper-util `auto` with upgrades and graceful shutdown, and
  the WebSocket, h2c and shutdown tests pin that. Never go back to `axum::serve` (also pinned).
- **UDP:** VBAN and the WebRTC leg (its phones' socket and every TURN allocation's socket; the Janus
  RTP socket until 1.9.43) enable `IP_PKTINFO` with `pktinfo::enable_guarded`, which is fatal while
  the guard is active. VBAN reads only through `pktinfo::recv_admitted`, a `recvmsg` loop on tokio's
  `async_io` that drops a refused datagram before the caller sees it; the WebRTC leg reads through
  `pktinfo::recv_from_with_info` and asks `DanteGuard::check_datagram` for every datagram. A datagram is refused
  when its ingress ifindex is the dlink iface or its destination or source is Dante. An active
  guard refuses a datagram without packet info (a truncated control message, warned once).
- **IPv4 binds only while the guard is active** (`check_bind`). Linux attaches `IP_PKTINFO` to
  IPv4-mapped datagrams on a dual-stack socket, but native IPv6 on the Dante iface could not be
  told apart.
- **Refusals** are counted per local port in lock-free slots, so the SCHED_FIFO hub-mix thread
  reads them once a second without waiting. The first refusal on each port is a warning, and the
  counts appear on `/api/state` as `dante_refusals` (omitted while empty). On a box whose nft
  already blocks the leg they stay empty; a count means that line was missing.
- **Announcements:** a `bind` / `vban_bind` / `[webrtc] udp_bind` inside the Dante leg fails at
  start (`check_bind`); the WebRTC leg's default host candidates leave the Dante leg out
  (`is_excluded` = `DanteGuard::is_dante`). (The Janus `rtp_bind` and Janus's own ICE candidates, camera-box#1499,
  went with Janus in 1.9.43.)
- Tests: `hub/tests/it/dante_guard_25.rs`. It drives the real `IP_PKTINFO` on loopback (`lo` as the
  dlink iface) and the real accept loop (`DANTE_SUBNET` 127.0.0.0/8: closed with no byte; another
  subnet: 200).

## The deployed latency terms (intercom#46, 21.11.2026)

- strih-pp: `receive_buffer_ms = 5.0`, so P = 6 ms (dstack#381, intercom#77, 16.12.2026, with dstack
  v0.6.298's #526 pump fixes; a late packet in dstack's read of the 20.12 PP service puts it back to
  7.0 = P 8 ms, the step after the PP link fix dstack#487, 29.11.2026 max network latency 2362 us). History: 4.5 ms from 25.11 had a late packet and went back
  to the default 13.041666 ms (the exact default; 13.04 is rounded). A late packet in dstack's
  next-day read means back to the default. Pinned in `hub/tests/it/dlink_5.rs`.
- strih-snv: `receive_buffer_ms = 25.0`, so P = 26 ms (intercom#92, owner 16.12.2026: the intercom has no
  low-latency need; the default 13.04 ms went red on dcontroller whenever the hub's pump ran late on the busy
  box, `behind_max_us` up to 21.6 ms on CPUs 0-1). Set in the converter's `DLINK`, never in the TOML by hand.
  `hub/tests/it/support/dlink_sim.rs` strips it, so the intercom#56 model stays at the P it was measured at
  (13.04 ms). Before: the default terms (50 late, 6.39 ms max).

## The optional pump margin `work_margin_ms` (intercom#56, dstack#526; OFF by default)

- **What it is:** `[dlink] work_margin_ms` (ms, decimals) goes to dlink's `Config::work_margin_ns`
  only when set: W, how late dlink's pump may run before it skips blocks. Unset = dlink's RX-only
  default, 1440 samples (15 ms), so the config and the split stay exactly as before (pinned for both
  shipped TOMLs in `hub/tests/it/dlink_work_margin_56.rs`). dlink's `device()` / `split()` decide the
  limits (192..=4096 samples at 96 kHz, rounded to the nearest sample) and word the refusal; the
  hub checks only the ms format of its other terms. 42.67 ms = 4096 samples = 42.666666 ms.
- **strih-snv ships 42.67 ms since 1.9.67 (intercom#92, owner 18.12.2026 "zvys").** Under service
  load on CPUs 0-1 (production 17.12.2026) the pump ran 15-32 ms late in 90 % of the 640 seconds
  that lost blocks; no CPU or priority change. Costs the FOH program and click about 28 ms in the
  cutters' ears. strih-pp stays unset. The tests take the shipped line out (`snv_unset()`,
  `support/dlink_sim.rs`) to test the key from "unset"; a new value is decided by the owner.
- **Seen:** `/api/state` `participants[<foh_dante>].dlink.latency.work_margin_ns` (the W used,
  whole samples: 42666666 for 42.67); the start line `dlink: the hub's Dante device enabled`
  carries `work_margin_ms` (the key) and `latency` (the split). No `/api/state` field was added.
- **The baseline of a trial is the SAME build with the key unset**, compared with the key set,
  never 1.9.37 (which also lacks the late-pass log below).
- **Install note:** the release package also carries `intercom.strih-pp.toml` with
  `receive_buffer_ms = 5.0` (P = 6 ms since 1.9.61, dstack#381; 7.0 / P 8 ms before). A build for dstack#526 must NOT be installed on
  strih-pp: dstack#381 is a separate step after 2.12.2026 and needs dstack's OK for its 24 h read.
- **Rollback order:** REMOVE the key from `/etc/intercom-hub/intercom.toml` FIRST, then install
  1.9.37 or 1.9.38: both refuse an unknown `[dlink]` key and would not start.
- **What the model says** (`hub/tests/it/dlink_late_burst_56.rs` + `support/dlink_sim.rs`, simulated
  time; real: dstack's pump schedule, dlink's `Rated`, the hub's processor, ring, drain and leg;
  modelled: the pump loop, sockets, Dante rings, the `dlink-rx` and hub-mix loops, one clock). The
  matrix (672 runs of 120 s, `cargo run --release -p intercom-hub --example dlink_56_matrix --
  <out.csv>`) is in `~/.claude/work-products/intercom-56/matrix.csv` on dev1, not in the repo.
  50 us blocks unless named; "never played" counts source audio the hub skipped:
  - W 1440, `dlink-rx` not held: 16 ms late skips 0-12 blocks (up to 16 ms never played, by the
    offset). 20-30 ms skips 15-23 blocks, 20-31 ms never played, no silence; the leg's latency drops
    by as much and walks back over minutes (still 2-9 ms short after 119 s). 40 ms: 42.7 ms of
    silence (37.3 ms at 400 / 800 us blocks) + 40 ms never played, latency +2.7 ms after (at 400 / 800 us blocks 2.6 ms under its
    own 57.9 ms before).
  - W 4096, not held: up to 30 ms nothing is lost. 40 ms: no skip, but the leg runs dry once:
    5-11 ms of silence and up to 5 ms never played (400 us blocks: 11-16 ms / up to 16 ms; 800 us:
    21-27 ms / up to 5 ms), and its latency stays higher: +5.3 ms (inside the leg's dead band, so for
    good), up to +10.7 ms at 400 us (0 to +10.7 by the offset), +21.3 ms at 800 us (+6.4 ms after 119 s). 46 ms: exactly W 1440's loss.
  - `dlink-rx` held as long as the pump: nearly as not held (W 4096 at 40 ms: up to 5 ms more
    never played). 20 ms longer: W 4096 has less silence up to a 40 ms pump, the same at 46 ms. 40 ms
    longer: about the same loss. 60 ms longer: never played within -192 .. +65 frames of W 1440, by
    the offset (more at some offsets, less at others), and W 4096 overflows the hub's 4096-frame ring (0-192 / 256-448 / 704-960 frames dropped
    with the pump 25 / 30 / 40 ms late, none at 16, 20 or 46 ms); W 1440 never overflows it.
  - The clock-back restart (dstack `Blocks::next`) moves with W: a step back of W + 1 .. W + B
    samples, 15.0-16.3 ms at W 1440, 42.7-44.0 ms at W 4096 (dstack's schedule, pinned; the PTP
    re-anchor path around it not run).

## The late `dlink-rx` pass log (intercom#56)

- `dlink-rx` reads the clock once at each pass's start. A gap of `LATE_PASS_GAP` (10 ms) or more
  between two starts (the loop sleeps 1 ms) is a late pass; `LatePasses` (pure) keeps the count and
  the longest gap. At most one WARN per `LATE_PASS_LOG_FLOOR` (10 s), written after the pass's drain:
  `dlink: dlink-rx passes were late participant=foh_dante late_wakes=N max_gap_ms=X total=T`. It
  says only that a pass was LATE, never why. Normal 1 ms passes log nothing.
- Cost on dev1 (release, not strih-snv; `cargo run --release -p intercom-hub --example
  dlink_56_cost`): 32-33 ns a pass (clock read + check, 13-15 ns the check), 2.2-2.3 us for a pass that
  formats the WARN (into a sink, the journal's write not included). No allocation except the line,
  no lock, thread or timer in the check (pinned in `hub/tests/dlink_late_pass_56.rs`).
- What is shown about the audio: by its signature the check reaches only its own counters and the
  log, never the ring, the drain or the leg; the real loop adds one clock read before the drain and
  the check after it (order pinned). The line is written on the `dlink-rx` thread itself, at most
  once per 10 s, so a stalled journal write would hold that thread, as the existing ring-drop
  warning can. Nothing proves more than that (an earlier simulated "with vs without" test could not
  fail by construction and was removed, review round 1).

## Dante dropouts on a strih box: read the history before touching placement (intercom#92, owner 16.12.2026)

dcontroller's red FOH -> hub lines are the hub's own heartbeat late counter (0x8004): a packet older than
P + one block at the READ, not on the wire (`dstack/src/media/rx/intake.rs`). When they rise, the hub's
journal says why: `dstack::stream::watch: engine pump lost or overran blocks this second` (`missed=`,
`cause=late`) and `dstack::media::late: RX holes`; per-thread run-queue wait comes from
`/proc/<pid>/task/*/schedstat` (fields 2 and 3 over 10 s).

The owner's rule after the 1.12 -> 16.12 episode: CPU placement, priority and buffer changes on a strih
box went left-right for weeks because each session forgot the earlier moves. So:
- **Read camera-box `.claude/rules/strih-cpu-map.md` "Attempt history" FIRST** (`gh api
  repos/zbynekdrlik/camera-box/contents/.claude/rules/strih-cpu-map.md?ref=dev`). The hub was on 0-1 before
  23.11 (rx holes), on CPU 0 from 1.12 (accepted on a 1.5 h quiet read, then failed every day:
  2.6k-23k pump-lost seconds/day 10.-16.12), on 0-1 since 16.12 13:18 (CPU 1 = the Dante RX IRQ).
- **Never propose or ask for a placement/priority change without the owner's go**, and never a single
  core move as a fix: the box is CPU-bound; a move only trades which neighbour starves the hub. RT
  priority for dlink's threads is rejected by the owner (risk to OBS / capture).
- **A change is accepted only on a read under SERVICE load** (a production with all cameras), never on a
  quiet window; the read goes on the ticket AND as a row in camera-box's attempt history.
