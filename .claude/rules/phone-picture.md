---
paths:
  - "picture/**"
  - "hub/src/picture_leg.rs"
  - "hub/src/picture_gate.rs"
  - "hub/src/webrtc_leg.rs"
  - "hub/tests/picture_103.rs"
  - "hub/tests/phone_program_121.rs"
  - "hub/src/bin/intercom-phone/**"
  - "ui/src/phone/picture.rs"
  - "tests/e2e/picture*"
  - "systemd/intercom-picture.service"
---

# The phones' picture (intercom#103)

vswitcher's picture (`vswitcher/crew` in vstack's share) -> `intercom-picture` (its own process and
unit, H.264 on the NVIDIA card) -> `/run/intercom-picture/picture.sock` -> the hub -> a video track in
each phone's call. No NDI, no MJPEG, no second path: going back = an older hub release with OBS.

- **Two streams**: large 1920x1080 4 Mbit/s for a good line, small 960x540 600 kbit/s for a relayed or
  weak one; a line too weak for the small one gets the sound alone. `picture_gate.rs` decides.
- **The hub never links `card`** (CI checks `cargo tree`): a driver's fault must not reach the sound.
- **Access**: the group `video` opens the share and the socket (camera-box#1656). A drop-in on the hub
  that sets `User=` keeps `SupplementaryGroups=video` from the unit.

- **`intercom-phone`** (intercom#121) loads the hub as the crew's phones do, for the rig's release test
  from stream-snv: `intercom-phone --hub http://strih-snv.lan:8790 --phones 4 --seconds 900`. All its
  phones share one key (`~/.local/state/intercom-phone/key`), so the cutter approves the machine once.

## Tests

- On a machine short of CPU (dev1 often is) the phones' tests fail: the hub takes the late packets for a
  weak line. CI decides.
- A machine may have more cards: strih-snv has an Intel one that encodes H.264 too and comes first. Only
  the NVIDIA one is taken; dev1 has one card, so its tests do not show this.
- The card: `picture/tests/card.rs` needs an NVIDIA card and its Vulkan driver, CI has neither:
  `cargo test -p intercom-picture --features card --test card` on dev1 before a release that changes
  `picture/`. An account without the driver's Vulkan files needs `VK_DRIVER_FILES` + `LD_LIBRARY_PATH`.
- `hub/tests/picture_103.rs` is its own program: its phones starve among the 700 of `it`, and the
  hub rightly takes that for a weak line. Under nextest `.config/nextest.toml` gives it all threads.
- E2E `picture.spec.js`: `intercom-picture-clip` serves recorded streams to the real hub; build it with
  `cargo build --release -p intercom-hub -p intercom-picture`.
- Playwright's headless WebKit reads transparent pixels when a canvas draws a `<video>` that plays a
  stream, so the specs read colours from a screenshot.

## str0m's bandwidth estimate (0.25)

- `EgressBitrateEstimate` is the average of the last 3 s, and `bwe().reset()` does not clear it.
- Its probes are 15 ms bursts of a few packets; a busy receiver takes them in late and they measure too
  little. So a probed line is also padded (`set_bitrate`'s minimum): the estimate then climbs by about a
  sixth each second, which `PROBE_FOR` (10 s) allows for. The padding fills a weak line's queue, and
  str0m does not call a queue that stays full overuse: the sound was 200 to 300 ms late. So a probing
  starts from the rate the line carries and its padding ends as soon as the estimate falls or stands still.
- What it reports is the average of the different values of the last 3 s: after a jump it stands still, too
  low, for up to 3 s. So the gate waits for the answer longer than it pads (`PROBE_ANSWERS`).
- After a loss str0m sends no probes until its own estimate recovers, so each probe of ours starts
  with `bwe().reset()`.
- Its pacer asks to be called again 1 us after each packet. A loop that sleeps (at least 1 ms) between
  them limits the rate; `drive` handles what is due within 500 us at once (`STEPS_AT_ONCE`).
- Each media has its own msid stream. In one stream with the sound the browser holds the sound back
  for the picture.
