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
- **The playback lead (intercom#55, `lead.rs`).** Sidetone latency = `snd_pcm_delay` after the
  write + the 1 ms capture packet (the capture period cancels out). `PlaybackLead` is a PI
  controller on the 1 s mean of the pre-write delay (goal 128 + 23.5: the USB estimate counts played
  frames per 1 ms USB frame, so a reading is 0..47 high) whose output is the RATIO of
  `OutputResampler` (the hub's `asrc`, issue 1461: never a dropped or repeated frame); a stopped
  stream is primed with 128 frames of silence. The min-of-8 + integral variant wandered to -120 ppm
  on the quantized readings (bench), so keep the mean.
  cam7's in-program intercom (same 256/1024 settings) read 256..768, median 576; a capture
  clock slower than the playback's drains an unheld lead into underruns. `cargo test -p intercom-cambox --test
  sidetone_bench -- --nocapture`: 9.6 ms after (+ ~1 ms converters), 11.7..17 before (a model
  of the old loop), a late wake-up up to 2.4 ms; +-540 ppm settles in ~30 s, 1.7 ms off meanwhile
  covered. Fake cards return the margin as their delay, so they are never primed.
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
