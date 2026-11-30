# intercom-cambox

The camera box's intercom as its own service: the cameraman's microphone to its one hub, and that
hub's return audio to the headset. Restarting it does not touch the picture. camera-box
pins, installs and configures it.

| File | What it is |
|---|---|
| `intercom-cambox` | the program; `--version` shows the version and the git commit |
| `intercom-cambox.service` | the systemd unit; the CPU set comes from a drop-in |
| `intercom-cambox.example.toml` | every config key with its default |
| `button-vectors.json` | the power button's rule and its test cases, shared with camera-box |
| `README.md` | this file |
| `status-sample.json` | an example of `GET /api/status` |

It needs glibc 2.39 or newer (it is built on Ubuntu 24.04) and `libasound.so.2`. Licence:
GPL-3.0-or-later. Parts are ported from camera-box (MIT, same author); their files say so.

## PRIVACY: read this before you configure `hub`

Real microphone audio goes to the hub ONLY while valid return packets with this camera's stream name
arrive from exactly that address. The gate opens after 8 of them within 1 second and closes after 2
seconds without one, when the hub's address changes and when the audio starts. While the mic is
unmuted and the gate is closed, the hub gets packets in the same format whose samples are all zero.
They are never made from microphone audio. They let the hub learn this camera's address again after
it changed. Muted, nothing is sent to anybody.

**This is not authentication.** What remains:

- A device that has the hub's address AND sends a valid VBAN stream with this camera's name passes
  the gate and gets the microphone audio. Somebody on that network can do this on purpose. Another
  real hub at that address also passes, because it looks the same.
- **A hub's address may belong to another device at another venue.** Before the install, check at
  EACH venue that the configured address is free or belongs to that hub. An address that looks
  free proves nothing: a device that is off, or has a fixed address, cannot be seen. A device that
  only listens at such an address gets no speech, only the zero packets, which show that this
  camera's mic is unmuted. If it also sends a valid stream with this camera's name, it RECEIVES THE
  MIC AUDIO.
- After a hub disappears, real audio can still go to its address for up to 2 seconds, also to a
  device that takes over the address in that time.
- VBAN is not encrypted: anyone who can capture the traffic can hear it.
- A device that spoofs a configured hub's address can play sound into the headset. A spoofed source
  address cannot redirect the microphone. Taking over the hub's address can (by ARP, or by DNS for a
  hub that is a name).

Real protection needs a key for each camera and hub, a challenge-response handshake, and encrypted,
authenticated and replay-protected audio both ways. That is a separate decision. No partial version
is built in.

Our stream name from any other address is never played. It is counted, listed under
`unconfigured_sources`, and makes `healthy` false. A hub that sends from another address than the
configured one is therefore silent in the headset and gets no microphone audio.

## What else to know

- **Mute.** It starts muted. A single press of the power button toggles it. Every fault mutes it:
  lost button events, a changed or unusable button device, a stuck button reader, and whenever the
  audio stops or the card or its playback is opened again. With `button = false` it stays muted.
- **One hub only** (owner, 30.11.2026): no second target, no duplicate traffic. Our stream name
  from any other address is dropped and counted, so two senders are never interleaved.
- **Return latency.** The return queue has a fixed depth of 768 frames (16 ms) and never adapts.
  `cargo test -p intercom-cambox --test latency_bench -- --nocapture` compares it with a model of
  the in-program intercom. These are simulated numbers, not measured on a camera. A packet more
  than 5.5 to 10.5 ms late (it depends on the phase between hub and card) causes a dropout.
- **A muted camera teaches a hub nothing.** When its address changed, the hub's return audio comes
  back only after the mic was unmuted. The in-program intercom has the same limit.
- **A hub that restarts quickly counts its packets from 0 again.** Its return audio plays at once.
  Its gate closes 2 s after the last valid packet and opens again right after that. If its new
  count passes the old one before then, the gate stays open.
- **The card and UDP 6980 go together.** UDP 6980 is bound first. When either is refused, the
  service holds neither and tries again after 2 s. Never run it next to the in-program intercom.
- **It never resets a USB device, a controller or the card.** It only opens the playback again, at
  most 3 times a minute.

## Config

`--check-config --config <file>` exits 0, or 1 with the reason. An error when the service itself
starts is exit code 78, which the unit does not restart. An unknown key is an error.

| Key | Type | Default | Allowed |
|---|---|---|---|
| `stream_name` | text | required | 1 to 15 printable ASCII characters, no spaces |
| `hub` | text | required | one IPv4 address or host name, no port |
| `status_bind` | `address:port` | required | never every interface (`0.0.0.0`, `::`), never port 0 |
| `card` | text | `"HID"` | an ALSA card id |
| `button` | true or false | `true` | |
| `sidetone_gain` | number | `100.0` | 0 to 1000 |
| `mic_gain` | number | `12.0` | 0 to 1000 |
| `headphone_gain` | number | `15.0` | 0 to 1000 |
| `limiter_enabled` | true or false | `true` | |
| `limiter_threshold` | number | `0.5` | 0.01 to 1 |

Names are looked up every 10 s. A failed or hung lookup keeps the last good address.

## Status

`GET /api/status` on `status_bind` (read-only, one snapshot a second). When the port is taken, the
audio runs on and the same port is tried again every 10 s. Every counter starts at 0 with a new
`run_id`. Values that can be missing look like `{"value": null, "reason": "why"}`.

- `hub.hub` is the config's `hub` exactly as written. `hub.mic_tx`: `muted`, `open`,
  `closed_no_return`, `closed_too_few`, `closed_address_changed`, `unresolved` or `send_error`.
  `hub.gate` shows the gate alone, also while muted.
- `hub.audio_packets_sent` counts real audio and `zero_packets_sent` the zeros. A growing packet
  count on the HUB does not prove that microphone audio arrives.
- `healthy` is true when the hub's gate is open, the card and the button work, no unconfigured
  source is active, and the mic is not muted by a fault. `reasons` lists why not, each a machine
  code with its detail after ` -- `: `card`, `button`, `hub:<state>` (`unresolved`, `send_error` or
  a closed gate's state), `unconfigured_source:<ip>`, `mute_fault:<code>`, `stale_status`.
- `mute_reason` is `start` (muted since the start, nobody pressed yet), `user` (the cameraman's own
  press, muted or not) or the code of the fault that muted an OPEN mic: `card_error`,
  `audio_restart`, `playback_reopened`, `button_unreadable`, `no_clock_monotonic`, `button_lost`
  (SYN_DROPPED, a late event, a read error), `button_device_changed`, `button_stuck`. A fault on a
  mic that is muted already keeps its cause; the fault shows in `card` or `button`. A fault mute
  lasts until the next press. `status-sample.json` is an example.
- `card.output_level_dbfs` is what was written to the card. It does not prove sound in the headset.
