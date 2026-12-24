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
it changed. Muted, no audio is sent to anybody. The status and the journal carry audio LEVELS (peaks
in dBFS, once a second and per 10 s), never audio. Once a second, muted or not, the hub gets the
headset report (intercom#53, below): the headset's played peak, the return audio's peak, the mute
and card flags. Levels only, never audio; it shows the hub that this camera's mic is muted or not.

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
  lost button events, a changed or unusable button device, a stuck button reader (until it runs), and whenever the
  audio stops or the card or its playback is opened again. With `button = false` it stays muted.
- **The cutter can switch the mic OFF remotely** (intercom#80, the level page's "Vypnúť mikrofón").
  The hub sends a VBAN TEXT packet (sub-protocol 0x40, UTF-8 body `mute`, the frame counter = the
  command id) to UDP 6980 with this camera's stream name, three times. It is taken ONLY from the
  hub's current address and with this camera's own stream name, like the return audio; the copies
  of one command id within 2 s are one mute. It mutes an open mic (`mute_reason` `cutter`, the
  journal says `microphone MUTED remotely by the cutter`) and does nothing to a muted one. It is
  no fault: the button stays open and the next single press unmutes as usual. The cutter can
  never switch a mic on. Another name or body from the hub is counted in `hub.rejected_packets.not_audio`;
  the same packet from another address is an unconfigured source like any other.
- **The headset report to the hub** (intercom#53). Once a second the `monitor` thread sends the
  configured hub (its current address, the hub's VBAN port, from an ephemeral port of its own) ONE
  VBAN TEXT packet (sub-protocol 0x40, UTF-8) with this camera's stream name and the frame counter
  = a report sequence. Body: `hs1 w=<written peak dBFS|-> r=<received peak dBFS|-> p=<ok|swf|nf>
  m=<muted 0|1> st=<starved 0|1> c=<card running 0|1>` (the codec is `intercom_vban::HeadsetReport`;
  `w` = `levels.written_peak_dbfs`, `r` = `levels.received_peak_dbfs`, `p` = `headset_path`, `st` =
  `playback_starved`). Sent muted or not, never from the audio thread; no audio, no config key, no
  status field changes. A failing send is one warning (`headset report: sending to the hub fails`)
  and one info when it works again. The hub shows it per camera on the cutters' level page (green /
  red / grey) and warns when the box plays silence while it feeds it. A hub before 1.9.57 does
  not know it: it counts each report in that camera's `decode_rejects` and its `/api/status`
  link warns, so install the 1.9.57 hub before this cambox. An in-program intercom never sends it.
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
- **Sidetone latency** (owner, 6.12.2026: hearing yourself must be fast). Your own voice is mixed
  into the headset inside the box, never via the hub. Its latency is the playback lead
  (`snd_pcm_delay`) right after a write, plus the capture's last 1 ms USB packet. The service holds
  the lead before each write at `playback_lead_frames`, 256 frames (5.3 ms) by default. The card's
  period and each write are 128 frames (2.7 ms; the ring stays 1024), and the mic is read in the
  same 128-frame halves, so after a write the lead is 384 frames (8 ms). With the packet and the
  resampler's 16-frame look-ahead that is about 9.6 ms from mic to headset in the simulation, plus
  about 1 ms in the card's converters: about 10.6 ms in the ear. 1.9.46 wrote whole 256-frame
  blocks: 512 frames after a write, 12.3 ms (cam7 read 519..551 frames, 7.12.2026). 1.9.45 held
  128 frames and the headset dropped out on cam7 (0..50 underruns per 10 s, 7.12.2026), because
  the audio thread woke later than 2.7 ms. The network side still works in 256-frame blocks: the
  return queue, the VBAN packets and the mic send are unchanged. It steers the
  lead with the ratio of the hub's own resampler (`intercom-audio`'s `asrc`; never a dropped or
  repeated frame), and puts silence in front of the first write after a start or an underrun.
  `cargo test -p intercom-cambox --test sidetone_bench -- --nocapture` compares it with a model of
  the in-program intercom, whose lead was whatever its start left (cam7: 11.7 to 17 ms) and moved
  with the clocks. The return path's queue is unchanged; the lead after it is now held too. The
  default margin covers the audio thread waking up to 4.8 ms late (simulated); a later wake loses
  one write (counted in `playback_underruns` and `playback_lead_primes`). A card whose capture
  runs 540 ppm off its playback (cam1's ADC was that far off the hub) is held too; for about half a
  minute after a start its lead is up to 1.7 ms deeper (a fast capture) or shallower (a slow one,
  which then covers a late wake-up of only about 3.1 ms). These are no measurements on a camera:
  `card.playback_queue_frames` shows the real lead.
- **The audio thread is real-time** (intercom#55). It asks for SCHED_FIFO 10 for itself only (the
  threads it starts begin SCHED_OTHER, `SCHED_RESET_ON_FORK`); 10 is under every real-time thread
  of the camera program.
  The return receiver `vban-rx` asks for the same SCHED_FIFO 10 on every run, because it holds the
  lock the audio thread waits for (a refusal is one warning per audio run, starting `vban-rx:
  SCHED_FIFO 10 refused`, and it then runs SCHED_OTHER).
  The unit grants it with `LimitRTPRIO=10`. Without the grant it logs ONE warning (`SCHED_FIFO 10
  refused ... the unit needs LimitRTPRIO=10`) and runs SCHED_OTHER; the service never fails over it.
  `audio_thread_sched` in the status shows what it really runs as. Its memory is not locked: a
  `mlockall` needs `LimitMEMLOCK=infinity` and keeps every thread stack in RAM on the camera.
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
| `sidetone_gain` | number | `68.0` | 0 to 1000 |
| `mic_gain` | number | `12.0` | 0 to 1000 |
| `headphone_gain` | number | `5.5` | 0 to 1000 |
| `limiter_enabled` | true or false | `true` | |
| `limiter_threshold` | number | `0.5` | 0.01 to 1 |
| `playback_lead_frames` | whole number | `256` | 64 to 768 (frames at 48 kHz before each write; see Sidetone latency) |
| `machine_name` | text | none | the machine's rig name for dcontroller (intercom#86), used when `/etc/mediabox/machine.json` is missing; no surrounding spaces |
| `state_file` | absolute path | none | where on/off survives a restart and a reboot (intercom#86); never under `/tmp`, `/var/tmp`, `/dev/shm`, `/run`, `/var/run`, `/var/lock`, `/proc`, never with `..` (a config error, exit 78); its directory must be writable for the service (the unit runs `DynamicUser` + `ProtectSystem=strict`: a drop-in `ReadWritePaths=` on a persistent directory). None or not writable = not switchable |
| `controllers` | list of IP addresses | `[]` | besides the box itself (loopback and `status_bind`'s address), who may `PUT /api/state` |

Names are looked up every 10 s. A failed or hung lookup keeps the last good address.

## Status

`GET /api/status` on `status_bind` (read-only, one snapshot a second). When the port is taken, the
audio runs on and the same port is tried again every 10 s. Every counter starts at 0 with a new
`run_id`. Values that can be missing look like `{"value": null, "reason": "why"}`.

- **dcontroller's rig-service contract v2 (intercom#86):** `app` (`intercom-cambox`), `health`
  (`ok`, `warn`, or `bad` for a `card`, `mute_fault` or `stale_status` reason), `problems` (the
  same lines as `reasons`), `contract` (2), `machine` (`name` from `/etc/mediabox/machine.json`,
  else `machine_name`; `addresses` the box's IPv4 addresses now; absent with neither), `state`
  (`on`/`off`), `switchable` (a writable `state_file`).
- `PUT /api/state` with exactly `{"state":"on"}` or `{"state":"off"}` (from the box or a
  `controllers` address, never through a proxy): 202 with the status and the new `state`, then the
  service exits 75 and systemd starts it again in that state; 400 for another body or when not
  switchable, 403, 409 while a change applies, 500 when the file is not written. An OFF service
  answers only `/api/status` and `PUT /api/state`: no card, no UDP 6980, no button, no packet to
  the hub. Off but its state file no longer writable = `health` `warn` with the file to remove.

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
  press, muted or not), `cutter` (muted remotely from the level page, intercom#80; healthy like
  `user`) or the code of the fault that muted an OPEN mic: `card_error`,
  `audio_restart`, `playback_reopened`, `button_unreadable`, `no_clock_monotonic`, `button_lost`
  (SYN_DROPPED, a late event, a read error), `button_device_changed`, `button_stuck`. A fault on a
  mic that is muted already keeps its cause; the fault shows in `card` or `button`. A fault mute
  lasts until the next press, except `button_stuck` (the button's reader did not run for 3 s): it ends
  when the reader runs again, with the mic as he left it (intercom#119). `status-sample.json` is an example.
- `card.output_level_dbfs` is what was written to the card. It does not prove sound in the headset.
- `card.playback_queue_frames` is the lead after a write (the sidetone's latency in frames, about
  384 by default: the lead plus one 128-frame write). `card.playback_lead_target_frames` is the lead held before each write, the
  config's `playback_lead_frames` (256 by default);
  `playback_lead_primes` counts silence put in front of a write (a start, an underrun);
  `playback_lead_rate_ppm` is the resampler's ratio that holds the lead (positive: the card plays
  slower than the mic is captured; it wanders by a few ppm on the 1 ms steps of the delay reading,
  so it is no clock measurement). `card.short_writes` counts writes the card took only part of;
  the rest is written right after.
- `audio_thread_sched` is the audio thread's scheduling class as `chrt` names it: `SCHED_FIFO 10`
  (granted) or `SCHED_OTHER` (the unit has no `LimitRTPRIO=10`: late wake-ups can underrun the
  lead). `null` with a reason until the audio thread has started.
- `levels` (levels only, never audio): `received_peak_dbfs` is the peak of the hub's return audio
  as it arrived in the last second, before the queue; `written_peak_dbfs` the peak written to the
  card (the mix). `last_10s` is the last finished 10 s window: `seconds`, the `min`/`max` of
  `received_peak_dbfs`, `written_peak_dbfs` and `consumed_frames_per_s` (frames the card took, from
  `snd_pcm_delay`), `underruns`, `short_writes`, `silent_while_fed_seconds`, `starved_seconds`. A
  `null` min/max was not measured in any second of the window.
- `headset_path`: `ok`; `silent_while_fed` when the hub's return audio arrived above -50 dBFS but
  the card was written silence (-90 dBFS or less) for more than 3 s; `no_feed` when no second was
  above -50 dBFS for 12 s. A hub from v1.9.42 sends a -30 dBFS pip every 10 s, so a path that goes
  silent is seen one second after the first pip it does not play (a second whose audio may play in
  the next one never counts alone). A second in which nothing was written (the card is not open)
  counts neither way. `playback_starved` is true while the card took
  fewer than 99 % of a second's 48000 frames (47520; of cam5's 6.12.2026 10 s readings it would
  have caught 47472..47505, not 47547..47898). Neither changes `healthy`.
- **Journal:** one `levels 10 s: received <min>..<max> dBFS, written <min>..<max> dBFS, consumed
  <min>..<max> frames/s, underruns N, short writes N, silent while fed N s, starved N s` line every
  10 s (`-` = not measured). A warning when the path goes `silent while fed` or the playback is
  `starved` (with the frames it took), and one info line when it is back; never a line a second.
