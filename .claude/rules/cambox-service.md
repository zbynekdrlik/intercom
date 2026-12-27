---
paths:
  - "cambox/**"
  - "audio/**"
  - "systemd/intercom-cambox.service"
  - "scripts/package_cambox.sh"
---

# The camera box service (`cambox/`, intercom#55)

The binding design is the record 7289428412 on intercom#55, with its amendments, and the owner's
ruling of 30.11.2026 (the newest ROZHODNUTÉ there): ONE hub per camera, no fan-out, no duplicate
traffic. Never add a second target or a second return queue. `cambox/README.md`
ships with the package and holds the config keys, the status and the PRIVACY text. Update it with
every change to one of them. camera-box pins and installs the service; agree any change to a fixed
value with it first.

- **Mic samples leave only through `gate.rs`.** `MicAudio`'s samples are private there, and a packet
  is built from a `Payload`, which only a gate makes. Never add another reader (a `compile_fail`
  doctest guards it). A closed gate sends zeros, never nothing: the hub has to hear a camera's new
  address before it sends return audio there (`tests/hub_learning.rs`, the hub's real code).
- **The limiter holds 24 frames.** The first real packet after the gate opens zeroes them
  (`STALE_HEAD_FRAMES`), or audio from before the opening would leave.
- **`NetworkFill` wants arrival times on the CONSUMER's clock.** Here that is the headset card, so
  `CardClock` counts played blocks. Timed on CLOCK_MONOTONIC, a +540 ppm card breaks the rate fit.
- **Locks:** nobody does I/O or logs while holding the `HubLink`. A guard made inside a larger
  expression lives to the end of its statement. `Run { a: lock(x).len(), b: f_that_locks_x() }`
  deadlocks, and `match lock(x).foo() { .. }` holds the lock through every arm.
- **The hub's sending socket is replaced when its address changes**, so packets held for an old
  address that does not answer ARP never fill it.
- **Fixed for camera-box:** unit `intercom-cambox.service`, main thread `intercom-cambox`, exit 78 for a
  config error, 70 for a panic. The `audio` thread opens both PCMs. Neither the card nor UDP 6980 is
  held during the 2 s wait.
- **The cutter's remote mic OFF (intercom#80).** The hub's VBAN TEXT `mute` (sub-protocol 0x40,
  `intercom_vban::VbanText`, the frame counter = the command id) is taken in `HubLink::receive`
  ONLY from the hub's current address and with our own stream name (`wire::mute_command`), one
  `Event::RemoteMute` per id within `COMMAND_REPEAT_WINDOW` (2 s; the hub sends 3 copies). The
  receive thread applies it AFTER the lock (`receiver::apply` -> `Mute::remote`): an open mic is
  muted with `Cause::Cutter` (`mute_reason` `cutter`, healthy), a muted one is left alone. It does
  NOT move the epoch (but for an open mic that is off because the button's reader is stuck, intercom#119:
  there a waiting press was his own mute and is voided): a fault's epoch bump makes the button reader close and re-open its devices,
  and the next single press must unmute exactly as after his own mute. Accepted race: a press
  decided in the same instant as the command toggles from the muted state (it unmutes); the
  cutter sees the mic live again and can press again. Never add an unmute command (owner: off
  only). Trust: the source IP is the only check, the same as for the return audio (the rig LAN is
  trusted); a host spoofing the hub's IP can at worst switch a mic off. `wire::mute_command` turns
  an audio packet away by its two header bytes (`is_text_packet`) before any decode: it runs for
  every return packet inside the `HubLink` lock on the real-time `vban-rx` thread. Tests: `mute.rs`, `hub.rs`, `receiver.rs` (`_80`), `tests/hub_mute_80.rs` (the hub's
  real packet through the real `HubLink` + `Mute`).
- **The button** follows `button-vectors.json`, which camera-box reads too. Work out each expected
  result from the rule, never from this code's output. Any loss re-opens ALL devices.
- **Fake card:** `tests/support/fake_card.rs` runs the real service in a child process; locked files
  stand in for the PCMs. It is never packaged. Release times from it are not a real card's.
- **Played levels and the headset path (intercom#59, #53, `levels.rs`).** The receiver keeps the
  return audio's peak in `HubLink` (`take_received_peak`), the audio loop the written peak and the
  counters (atomics, plain arithmetic). The monitor thread's `StatusBuilder` feeds one `Second` a
  snapshot to `HeadsetWatch` and logs what `take_log` returns, off the audio thread. Thresholds are
  constants there: fed > -50 dBFS (the hub's pip is -30 every 10 s), silent <= -90, more than 3 s,
  no_feed after 12 s, starved < 99 %. `healthy` is NOT changed by them (camera-box's contract).
- **The headset report to the hub (intercom#53, `report.rs`).** Once a second the `monitor`
  thread sends the hub ONE VBAN TEXT packet on our own stream name (`intercom_vban::HeadsetReport`,
  body `hs1 w=.. r=.. p=ok|swf|nf m=0|1 st=0|1 c=0|1`, <= 53 bytes) from its own non-blocking
  ephemeral socket (`ReportSender`) to the hub's current address and VBAN port, muted or not.
  `StatusBuilder::build` fills it from the same second it judged (`report()`); nothing of it runs on
  the audio thread and it takes no lock of its own (the address comes from the
  snapshot's view). A failing send = one warn per transition. The README's PRIVACY text says it
  goes while muted (levels + flags, never audio). A hub before 1.9.57 counts it in
  `decode_rejects`: the hub goes in first. Tests: `report.rs`, `status_tests.rs`
  (the status tests, out of `status.rs` for its size) `each_second_carries_the_headset_report_for_the_hub_53`, `tests/hub_report_53.rs` (the real
  sender into the hub's real `Proofs`). The hub side: `.claude/rules/strih-intercom-levels.md`
  "The headset proof".
- **The playback lead (intercom#55, `lead.rs`).** Sidetone latency = `snd_pcm_delay` after the
  write + the 1 ms capture packet (the capture period cancels out). `PlaybackLead` is a PI
  controller on the 1 s mean of the pre-write delay (goal margin + 23.5: the USB estimate counts
  played frames per 1 ms USB frame, so a reading is 0..47 high) whose output is the RATIO of
  `OutputResampler` (the hub's `asrc`, issue 1461: never a dropped or repeated frame); a stopped
  stream is primed with the margin of silence. The margin is config `playback_lead_frames`
  (default `LEAD_MARGIN_FRAMES` 256, refused outside 64..768), shown as
  `card.playback_lead_target_frames`. The min-of-8 + integral variant wandered to -120 ppm
  on the quantized readings (bench), so keep the mean. The ratio wobbles +-5 ppm from second to
  second on those readings (P 6 ppm per frame of the 1 s mean): judge it by its mean, never one
  instant (the bench's `rate_mean_ppm`).
  cam7's in-program intercom (same 256/1024 settings) read 256..768, median 576; a capture
  clock slower than the playback's drains an unheld lead into underruns.
- **The card period is half a block (intercom#55 sidetone cut, design 7474313654).**
  `card::PERIOD_FRAMES` = 128: the ALSA period, the start threshold and each read and write; the
  ring stays `RING_FRAMES` 1024 (8 periods). `Run::play` reads a 256-frame block in
  `PERIODS_PER_BLOCK` halves: each half's sidetone (`Voice::sidetone`) goes out with that half's
  write, the hub's return block is taken once at the first half, the two mic packets leave once
  the block is read. The network side (return queue, VBAN, mic send) keeps `BLOCK_FRAMES` 256.
  `STEER_WRITES` follows the write (375 a second). Sidetone = lead + 128 + the 1 ms packet:
  `sidetone_bench` at 256: 9.6 ms after (+ ~1 ms converters; 12.3 with 256-frame writes, cam7
  1.9.46 read 519..551 frames after a write), 11.7..17 before (a model of the old loop, drifting to
  31 ms at +30 ppm), a late wake-up up to 4.8 ms covered; +-540 ppm settles in ~30 s; busy-wake
  model 0 underruns at 256 (362 at 128). The right channel's NEXT sidetone sample is missing at
  the end of every write: `headset` repeats the left one (0 there was a one-sample dip per
  write). Live check after the install: `card.playback_queue_frames` ~384 (the lead + 128),
  `/proc/asound/card0/pcm0p/sub0/hw_params` period_size 128, buffer_size 1024 (the `ALSA Playback:`
  journal line prints what the driver set, and warns when it is not 128 / 1024), `levels 10 s`
  underruns 0 over >= 1 h. Fake cards pace a read by its length and return `LEAD_MARGIN_FRAMES` as
  their delay, so they are never primed at the default.
- **A held lead needs a real-time writer (intercom#55, cam7 1.9.45, 7.12.2026).** At 128 frames
  (2.7 ms) and the `audio` thread SCHED_OTHER nice 10 (`LimitRTPRIO=0`), cam7's `levels 10 s` lines
  showed 0..50 underruns per 10 s for an hour (most 1..46, consumed 47640..48387 frames/s), each a
  gap in the headset. Fix, both halves: the thread asks SCHED_FIFO 10 with `SCHED_RESET_ON_FORK`
  (`audio_sched.rs`; since SNV 10.12.2026 `vban-rx` asks for the same FIFO 10 itself, see below; 10 is under camera-box's
  capture/emit 90 and painter 40), the unit grants `LimitRTPRIO=10` (pinned in `tests/package.rs`),
  a refusal is ONE warning naming the grant, and status `audio_thread_sched` shows the real class;
  AND the margin went to 256. The bench's `Wake::Busy` (0..4 ms late on every 40th write)
  is a model tuned to the live range: 186 underruns in 120 s at 128 with 256-frame writes (362 with 128-frame writes, which wake twice as often), 0 at 256 (the 0 rests on its
  assumed 4 ms tail, so the live 1 h check decides). The `HubLink` was a std mutex without priority
  inheritance, so a SCHED_OTHER holder preempted inside it delayed `audio`: at SNV 10.12.2026
  (1.9.47) cam2 had 30 and cam5 9 underruns against cam3's 0, with cam5's `vban-rx` waiting 3x
  longer for a CPU. So `vban-rx` (the lock for every packet) asks SCHED_FIFO 10 too
  (`enter_realtime_rx`); `monitor` and `dns` stay SCHED_OTHER. Since
  intercom#137 the `HubLink` and `Mute` locks are `intercom_audio::pi_mutex::PiMutex`: who waits lends
  the holder their priority (cam5 27.12.2026: `monitor` held it 11.5 ms while the encoder had its CPU).
  Every lock `audio` or `vban-rx` takes must be one; the holder's own work still counts. No SCHED_FIFO
  grant is needed to test it: `/proc/self/task/<tid>/stat` field 18 shows a lent normal priority too
  (`tests/lock_priority_137.rs`). Cost: a packet flood now runs at
  FIFO 10 on CPUs 0-1 (`receive_loop` never blocks while data waits), starving the SCHED_OTHER
  threads down to the RT-throttling share; the hub sends ~187/s. The refusal warning repeats once
  per audio run (every 2 s retry when the card keeps failing). The request/read-back is the
  hub's, moved to `intercom_audio::realtime` (the hub re-exports it from `mix_thread`). No
  `mlockall`: it needs `LimitMEMLOCK=infinity` and pins every thread stack on the camera. Live
  check (camera-box installs the unit): `audio_thread_sched` = `SCHED_FIFO 10`, `ps -L -o
  tid,cls,rtprio,comm -p $(pidof intercom-cambox)` shows `audio` and `vban-rx` `FF 10` and every other row `TS`,
  and `levels 10 s` underruns 0 over >= 1 h.
- **Latency:** `cargo test -p intercom-cambox --test latency_bench -- --nocapture`. Never render
  minutes of audio in a debug build (one run took over 8 min); use frame counts. The owner decides
  about added latency before any install.
- **Local tests build the hub** (`tests/hub_learning.rs` dev-depends on it), so `cargo test -p
  intercom-cambox` in a fresh worktree needs `cd ui && trunk build --release` first.
- **Reading a camera's card (read-only, fleet `linux-camN`, `Shell`):** `/proc/asound/card0/pcm0p/sub0/status`
  (`delay`, `hw_ptr`, `appl_ptr`: delay minus the ring is what sits in USB URBs),
  `.../hw_params`, `/proc/asound/card0/stream0` (playback ADAPTIVE, capture ASYNC on the CSCTEK
  card). A 300-read loop with `sleep 0.0017` gives the lead's spread (cam7 7.12.2026: 256..768).
- Not tested here: a real card, a headset, CPU use on a camera, lost picture frames, the unit on a
  read-only root, and a hub address that does not answer ARP (unprivileged network namespaces are
  blocked on dev1).

## Headset loudness (intercom#96, owner by ear on cam5, 17.12.2026)

- Return -> headset = `headphone_gain` (default 5.5x = +14.8 dB, clamped at full scale) + the card's
  `PCM` (CSCTEK 0573:1573: -64..-8 dB), which belongs at its maximum, 896 = -8.00 dB: the same loudness
  as the 8x at -11.38 dB he approved, with more room before the clip. The clip comes BEFORE the card, so a
  bigger gain lifts only the noise once speech is loud. Never raise it again for "too quiet": first
  the cutter's distance to the mic, then the gain knob on his sound card.
- `PCM` and `Mic` belong to camera-box's setup, not to this service. On 17.12.2026 `PCM` differed:
  cam1/3/4 -19.75, cam2 -8.00, cam5/6/7 -11.38 dB. Read it before comparing two cameras by ear.
- The sidetone (`sidetone_gain` 68x, was 100x at -11.38 dB) passes the same `PCM`.
