#!/usr/bin/env python3
"""Convert a VB-Audio Matrix settings XML into the strih-snv intercom hub's intercom.toml (issue 1345).

The Windows strih runs VB-Audio Matrix as a static N-1 intercom: a 216-cell routing grid over the
7 cambox VBAN streams, the 2 cutter mics + 2 stereo cans on the MiniFuse (ASIO32), the phones
(VAIO1), the line-3/4 mic (WIN1.IN), the local speakers (WIN1.OUT), an OBS program-monitor sink
(VASIO8) and the attenuated program references (fohabl/lv1). The strih-snv Linux hub replaces that
GUI matrix with a DECLARATIVE `intercom.toml` GENERATED from this XML by THIS converter, so the
routing (incl. the −8/−10 dB program refs + the small asymmetries) is reproduced with fidelity and
lives in git, never a GUI.

Slot → hub participant mapping (derived from the XML's own attributes, not a hard-coded table):

- VBAN slots (doc order = VBANStreamIn index): a slot with an ACTIVE VBANStreamOut (`status=1`) is a
  `cambox` (cam1..cam7, VBAN in+out to `camN.lan`); one without is a `program_ref` (fohabl/lv1/mbc,
  VBAN in only — the stream name minus the `-strih` suffix).
- `AMDevice` type 256 (the MiniFuse ASIO master) → `cutters`; type 4 (WDM out) → `speakers`; type 1
  (WDM in) → `line34`.
- an online `VAIOSlot` (VAIO1) → `phones`.
- an online `VASIOSlot` (VASIO8, the Windows OBS `ASIO zvuk` program capture) → NOTHING: issue 1439
  phase 2 (owner ROZHODNUTE 22.10.2026, "interkom-hub ma byt separatna vec, nema nic preposielat do
  strih obs") -- the strih OBS receives the console's VBAN program itself (the obs-vban source on UDP
  6981), so the hub carries no `program_out` and every point into VASIO8 is dropped (issue 1344's
  `program_out` pipewire sink is gone from this matrix, and from strih-pp's since 24.10.2026; the hub
  still supports one).

Adapters: VBAN legs are live; the `phones` participant is the hub's own WebRTC leg (`webrtc`,
intercom#42 phase 4, with the `[webrtc]` table; it was `janus` since M3a, and the `[janus]` table
went with Janus in 1.9.43: the hub refuses one); the `cutters` (MiniFuse)
open the card directly through ALSA (`alsa`, issue 1438: arecord for the operator talkback mic,
aplay for their own N-1 bus to the cans, on `hw:CARD=M4,DEV=0`, no PipeWire node; issue 1344 had
them on two `pw-cat` children). The remaining interface participants (speakers/line34) stay
`adapter = "none"` until a later local-monitor lane wires them.

Rollback of issue 1438 (by hand on the box, never here): the cutters back on `adapter = "pipewire"`
with `pipewire_source = "alsa_input.usb-ARTURIA_MiniFuse_4-00.pro-input-0"`, `pipewire_target =
"alsa_output.usb-ARTURIA_MiniFuse_4-00.pro-output-0"` and `pipewire_channel_map =
"AUX0,AUX1,AUX2,AUX3"` (the hub keeps the pipewire adapter).

Usage:
    python3 scripts/vbmatrix_to_intercom_toml.py <vbmatrix.xml> > intercom.strih-snv.toml
"""

import json
import sys
import xml.etree.ElementTree as ET

# The hub-wide config emitted into the `[hub]` table. The HTTP panel binds :8790 (the bkshading
# family), the single VBAN receive socket binds the standard :6980, 48 kHz, 256-frame blocks.
HUB = {
    "bind": "0.0.0.0:8790",
    "vban_bind": "0.0.0.0:6980",
    "sample_rate": 48000,
    "block_frames": 256,
    # The machine's rig name for dcontroller's rig-service contract v2 (intercom#86, §2): the hub
    # reports it in /api/status `machine.name`, never the hostname.
    "machine": "strih-snv",
}

# The in-hub WebRTC phone leg (intercom#42 phase 4), emitted as the `[webrtc]` table for the `phones`
# participant (adapter `webrtc`). `turn = "cloudflare"`: the hub's own relayed candidate on Cloudflare's
# TURN (the venue uplink is CGNAT), minted from the box's existing TURN key (the same `--turn-config`
# minter `/api/ice` uses). `udp_bind` is the hub's default fixed port. No `host_ips`: the hub offers the
# box's LAN addresses and leaves out the Dante leg, which it knows from `[dlink] iface`. `max_phones`
# stays the hub's default (16).
PHONES_LEARN_UNTIL = "2026-12-28"
WEBRTC = {
    "udp_bind": "0.0.0.0:6992",
    "turn": "cloudflare",
}

# The Interkom picture (MJPEG) config emitted into the `[video]` table (issue 1345 M3c). The hub
# receives the `STRIH-SNV (interkom)` NDI source in LOW-bandwidth mode, decimates to `fps`, JPEG-encodes
# at `jpeg_quality`, and serves it as `multipart/x-mixed-replace` at `/interkom.mjpeg`. Until issue
# 1347 builds the `STRIH-SNV (interkom)` NDI output, the supervisor points `ndi_source_name` at
# `CAM1 (usb)` (a config edit on the box, no code change / no re-generate).
VIDEO = {
    "ndi_source_name": "STRIH-SNV (interkom)",
    "fps": 10,
    "jpeg_quality": 70,
    "enabled": True,
}

# The hub's own Dante device (intercom#5): dstack's dlink in the hub, emitted as the `[dlink]` table
# and one input-only `dlink` participant. Not in the VB-Matrix: dasio sends the FOH master mix and the
# band click/guide from the FOH PC's Ableton Dante devices. Since the cut-over (3.11.2026) it carries every
# point fohabl had (see DANTE_REPLACES). Ports agreed with camera-box 2.11.2026: OBS's strih-obs keeps
# Dante's defaults on the same address, the hub takes the second set (slot 1). Its flow ports
# come from that slot since dstack v0.6.117 (intercom#28): RX 29864-29895, TX 29896-29927, inside
# 29800-31847, which camera-box's generic Dante-leg filter accepts (camera-box#1519 deploys this hub
# together with that filter); all below Linux's ephemeral 32768-60999.
DLINK = {
    "name": "strih-snv-intercom",
    "iface": "enp7s0.70",
    # fohabl-strih's four channels, in its order (dasio's 30.10 FOH VB-Matrix analysis). No name may
    # equal 1.9.3's "Master"/"Click" up to case: dstack keeps a saved file's names for the old
    # channels and refuses a duplicate (hence "CLICK BEAT 3", the source's own name). The names are
    # dcontroller's since its rename of 20.12.2026 (dcontroller#164, intercom#91).
    "rx": ["PA 0DB L", "PA 0DB R", "CLICK BEAT 3", "GUIDE"],
    "arc_port": 4441,
    "cmc_port": 8801,
    "flows_port": 4456,
    "process_id": 1,
    # No rx_port_base (intercom#28): since dstack v0.6.117 a device's flow ports come from its slot
    # (ARC 4441 = slot 1: RX 29864-29895, TX the next 32), inside the 29800-31847 range the generic
    # Dante-leg filter accepts. The old 30100 was slots 4 and 5's block.
    # The FOH Dante sources send at 96 kHz and a Dante flow needs both ends at one rate (dstack
    # 3.11.2026): the device runs at it, dlink v0.5.20 halves it to the hub's 48 kHz.
    "network_rate": 96000,
    # intercom#92 (owner 16.12.2026): the receive buffer of the Dante latency P = 1 ms network + this.
    # The default (12.04 ms, P 13.04 ms) went red on dcontroller whenever the hub's pump ran late on the
    # busy box (pump behind up to 21.6 ms on CPUs 0-1); the intercom has no low-latency need, so P 26 ms.
    "receive_buffer_ms": 25.0,
    # intercom#92 (owner 18.12.2026): the pump margin W = 4096 samples. Under service load the pump ran
    # 15-32 ms late in 90 % of the seconds that lost blocks (production 17.12.2026); dlink's default
    # 15 ms skipped them. Costs the FOH program and click in the cutters' ears about 28 ms.
    "work_margin_ms": 42.67,
    # The fallback for a lost state file, equal to the live subscriptions of 22.12.2026 (intercom#91):
    # the program from the Yamaha card, click and guide from the band Ableton's own Dante device,
    # both 96 kHz. dcontroller owns the names; a rename of a TX channel follows here.
    "subscribe": [
        ("PA 0DB L", "PA 0DB L", "foh-card-snv"),
        ("PA 0DB R", "PA 0DB R", "foh-card-snv"),
        ("CLICK BEAT 3", "CLICK BEAT 3", "band-snv"),
        ("GUIDE", "GUIDE IEM", "band-snv"),
    ],
}
# The VBAN program reference the Dante device replaces (intercom#5 cut-over, 3.11.2026).
DANTE_REPLACES = "fohabl"
# intercom#69: VBAN program references proven dead on an event day (the 13.12.2026 SNV service,
# hub 1.9.57 up 07:21 onward: rx_packets 0 on both). Their legs and points are not shipped, so
# their permanent "no audio" warn never shows on dcontroller's Map.
DEAD_VBAN_LEGS = ("lv1", "mbc")
DLINK_PARTICIPANT = {
    "name": "foh_dante",
    "role": "program_ref",
    "adapter": "dlink",
    "in_channels": len(DLINK["rx"]),
    "out_channels": 0,
}

# The cutters' level sliders (intercom#34, owner 19.11.2026: the cutter rebalances the cans now
# that FOH sends REPRO at 0 dB). Each `[[level]]` trims every point from its sources into `dst` on
# top of the point's own gain_db (0 dB = this routing as generated); the hub serves them on its
# loopback control page. A source is a participant (every channel) or `name:channel`. Names are
# the API path (a-z 0-9 _ -), labels are what the cutter reads.
# intercom#38 (owner 20.11.2026: "strihac potrebuje lepsi mix kde vie nastavit viacej hlasitosti"):
# one slider per source plus a master (`master`: no sources, it trims the whole dst output on top of
# the per-source sliders). `from` names the #34 group whose saved value a new slider starts at.
LEVELS = (
    [
        {"name": "foh", "label": "FOH", "dst": "cutters", "sources": ["foh_dante:1", "foh_dante:2"], "from": "program"},
        {"name": "click", "label": "Click", "dst": "cutters", "sources": ["foh_dante:3"]},
    ]
    + [
        {"name": f"cam{i}", "label": f"Kamera {i}", "dst": "cutters", "sources": [f"cam{i}"], "from": "kamery"}
        for i in range(1, 8)
    ]
    + [
        {"name": "telefony", "label": "Telefóny", "dst": "cutters", "sources": ["phones"]},
        {"name": "master", "label": "Master", "dst": "cutters", "master": True},
    ]
)

# Participant emit order: camboxes, then the program references, then the interface participants.
_ROLE_ORDER = {
    "cambox": 0,
    "program_ref": 1,
    "cutters": 2,
    "phones": 3,
    "speakers": 4,
    "line34": 5,
}

_STRIH_SUFFIX = "-strih"

# issue 1438: the cutters' card, opened directly through ALSA by the hub (no PipeWire node). Read live
# on strih-snv 23.10.2026 (`/proc/asound/cards`, `/proc/asound/M4/stream0`): the MiniFuse 4 is card ID
# `M4`, device 0; its hw PCM opens with exactly 6 channels on both sides (playback S32_LE or S16_LE,
# capture S32_LE only -- the hub picks the format from the card itself). The card ID, never the card
# index, which moves when USB re-enumerates.
_MINIFUSE_ALSA_CARD = "M4"
_MINIFUSE_ALSA_DEVICE = 0
_MINIFUSE_HW_CHANNELS = 6
# One hub block (256 frames, 5.33 ms) per ALSA period.
_MINIFUSE_ALSA_PERIOD_FRAMES = 256

# issue 1345: the talkback makeup gain, in dB, on every cutters -> phones and cutters -> camN point.
# ONE constant, added to the VB-Matrix point gain. Never hand-edit the generated TOML to tune it.
# Owner ruling 24.9.2026 ("nemal si menit hlasitosti na kamerach"): 0 dB -- the +12 dB tried that
# day put noise into the cameramen's headsets; the talkback level is set on the MiniFuse preamp.
TALKBACK_MAKEUP_DB = 0.0

# issue 1461: every ingress resampler leg's FIXED target depth in ms (the hub rounds it up to whole
# 256-frame blocks and reads it at start only, never adapting it): a cambox 3 blocks (16 ms), a
# program feed 7 blocks (37.33 ms: the FOH sender's largest measured gap 27.6 ms + a block + half
# a burst), the cutters' card capture 8 blocks (42.67 ms: the issue-1345 capture ring's depth, two
# pw-cat bursts; the alsa adapter's arecord delivers 256-frame periods, so it can likely go lower
# once its live jitter is read).
TARGET_MS_CAMBOX = "16.0"
TARGET_MS_PROGRAM = "37.33"
TARGET_MS_CARD = "42.67"

# intercom#69: the node a participant's /api/status link ends on in dcontroller's Map, when it is
# not the participant's name (a site fact dcontroller supplies, never guessed). None on strih-snv
# (owner 7.12.2026: fohabl's VBAN leg is dead, the FOH program reaches the hub over foh_dante,
# whose links already end on the far-end Dante devices).
MAP_NODES: dict[str, str] = {}

_TALKBACK_DST_ROLES = ("cambox", "phones")


def _strip_suffix(name):
    """`fohabl-strih` → `fohabl`; `cam1` → `cam1`."""
    return name[: -len(_STRIH_SUFFIX)] if name.endswith(_STRIH_SUFFIX) else name


def _cam_number(name):
    """The trailing integer of a `camN` name (for the emit order), else a large sentinel."""
    if name.startswith("cam") and name[3:].isdigit():
        return int(name[3:])
    return 10_000


def build_model(xml_text):
    """Parse the VB-Matrix XML into (hub, participants, points).

    `participants` is an ordered list of dicts (name/role/adapter[/host/in_stream/out_stream]/
    in_channels/out_channels); `points` is the routing list in the XML's document order, each a dict
    (src/in_ch/dst/out_ch/gain_db/mute) with slot names resolved to participant names. Raises on any
    unmapped slot or malformed element.
    """
    root = ET.fromstring(xml_text)

    # VBAN streams, keyed by index.
    vban_in = {}  # index -> (name, ip)
    vban_out = {}  # index -> (name, status)
    for e in root.iter("VBANStreamIn"):
        vban_in[int(e.get("index"))] = (e.get("name"), e.get("ip"))
    for e in root.iter("VBANStreamOut"):
        vban_out[int(e.get("index"))] = (e.get("name"), e.get("status"))

    slot_to_part = {}  # slot uniq -> participant name
    participants = {}  # name -> dict (channels filled after the points are read)

    def add(name, role, adapter, order_key, host=None, in_stream=None, out_stream=None):
        p = {
            "name": name,
            "role": role,
            "adapter": adapter,
            "order": (_ROLE_ORDER[role], order_key, name),
        }
        if host is not None:
            p["host"] = host
        if in_stream is not None:
            p["in_stream"] = in_stream
        if out_stream is not None:
            p["out_stream"] = out_stream
        participants[name] = p

    # VBAN slots (doc order = stream index).
    for idx, slot in enumerate(root.iter("VBANSlot"), start=1):
        if idx not in vban_in:
            raise ValueError(f"VBANSlot #{idx} ({slot.get('uniq')}) has no matching VBANStreamIn")
        stream_name, ip = vban_in[idx]
        part = _strip_suffix(stream_name)
        out = vban_out.get(idx)
        active_out = out is not None and out[1] == "1"
        if active_out and stream_name.startswith("cam"):
            add(
                part,
                "cambox",
                "vban",
                _cam_number(part),
                host=ip,
                in_stream=stream_name,
                out_stream=out[0],
            )
        else:
            add(part, "program_ref", "vban", idx, host=ip, in_stream=stream_name)
        slot_to_part[slot.get("uniq")] = part

    # MiniFuse / speakers / line-3-4 (AMDevice) by type.
    for e in root.iter("AMDevice"):
        uniq = e.get("uniq")
        dtype = e.get("type")
        if dtype == "256":
            # The MiniFuse ASIO master carries the operator TALKBACK mic and the cans: the hub opens
            # the card itself through ALSA (issue 1438; its maps are filled in below, from the
            # channels the points use).
            add("cutters", "cutters", "alsa", 0)
            participants["cutters"]["alsa_card"] = _MINIFUSE_ALSA_CARD
            slot_to_part[uniq] = "cutters"
        elif dtype == "4":
            add("speakers", "speakers", "none", 0)
            slot_to_part[uniq] = "speakers"
        elif dtype == "1":
            add("line34", "line34", "none", 0)
            slot_to_part[uniq] = "line34"

    # Phones (the OBS/VDO.Ninja side, VAIO1) — the first online VAIOSlot. Since intercom#42 phase 4
    # the phones are the hub's own WebRTC leg (adapter `webrtc`; Janus from issue 1345 M3a until
    # 1.9.43); the `[webrtc]` table is emitted by render().
    for e in root.iter("VAIOSlot"):
        if e.get("online") == "1":
            add("phones", "phones", "webrtc", 0)
            slot_to_part[e.get("uniq")] = "phones"
            break

    # VASIO8 (the Windows OBS `ASIO zvuk` program capture) -- the first online VASIOSlot -- is NOT
    # carried into the hub (issue 1439 phase 2): the strih OBS takes the console's VBAN program itself,
    # so its points are dropped below (`None` = a known slot with no hub participant).
    for e in root.iter("VASIOSlot"):
        if e.get("online") == "1":
            slot_to_part[e.get("uniq")] = None
            break

    # Points (routing grid), in document order.
    points = []
    for e in root.iter("Point"):
        si, so = e.get("slotin"), e.get("slotout")
        if slot_to_part.get(si, "") is None or slot_to_part.get(so, "") is None:
            continue  # a point into / out of VASIO8 (issue 1439 phase 2)
        if si not in slot_to_part:
            raise ValueError(f"point slotin '{si}' has no participant")
        if so not in slot_to_part:
            raise ValueError(f"point slotout '{so}' has no participant")
        points.append(
            {
                "src": slot_to_part[si],
                "in_ch": int(e.get("in")),
                "dst": slot_to_part[so],
                "out_ch": int(e.get("out")),
                "gain_db": float(e.get("dBGain")),
                # A point is muted ONLY when it explicitly says so (`mute='1'`); an absent/`'0'`
                # attribute means routed (never treat a missing attribute as MUTED — that would
                # silently DROP the point, inverting the converter's fail-loud ethos).
                "mute": e.get("mute") == "1",
            }
        )

    # issue 1345: the talkback makeup gain on every cutters -> phones / camN point (added to the
    # VB-Matrix gain, which is unity for those points on the fixture).
    for pt in points:
        if pt["src"] == "cutters" and participants[pt["dst"]]["role"] in _TALKBACK_DST_ROLES:
            pt["gain_db"] = pt["gain_db"] + TALKBACK_MAKEUP_DB

    # intercom#69: the dead VBAN program references go with their points (lv1 -> cutters at -8 dB),
    # before the channel counts, so no count keeps a channel only a dead leg reached.
    points = [pt for pt in points if pt["src"] not in DEAD_VBAN_LEGS and pt["dst"] not in DEAD_VBAN_LEGS]
    for name in DEAD_VBAN_LEGS:
        participants.pop(name, None)

    # Channel counts = the max channel index each participant is routed on.
    for p in participants.values():
        p["in_channels"] = 0
        p["out_channels"] = 0
    for pt in points:
        s = participants[pt["src"]]
        d = participants[pt["dst"]]
        s["in_channels"] = max(s["in_channels"], pt["in_ch"])
        d["out_channels"] = max(d["out_channels"], pt["out_ch"])

    # intercom#5 cut-over (3.11.2026, FOH turned its VBAN fohabl-strih off): fohabl's points read the
    # Dante device, the same channel/output/gain (its rx order is fohabl-strih's channel order). Done
    # after the channel counts, so foh_dante's counts come from fohabl's points.
    for pt in points:
        if pt["src"] == DANTE_REPLACES:
            pt["src"] = DLINK_PARTICIPANT["name"]
    # intercom#69 (owner 7.12.2026: nothing leaves FOH over VBAN any more): the routed-nowhere VBAN
    # leg is dropped, so its permanent "no audio" warn never shows on dcontroller's Map.
    participants.pop(DANTE_REPLACES, None)

    # issue 1461: the fixed target of every ingress resampler leg.
    for p in participants.values():
        if p["role"] == "cambox":
            p["target_ms"] = TARGET_MS_CAMBOX
        elif p["adapter"] == "vban":
            p["target_ms"] = TARGET_MS_PROGRAM
        elif p["name"] == "cutters" and p["in_channels"] > 0:
            p["target_ms"] = TARGET_MS_CARD

    # issue 1438: the cutters' card leg. The mics are the MiniFuse's first hw inputs, the cans its
    # first hw outputs (issue 1345: the operator hears the N-1 mix in the headphones), on the card's
    # 6 channels each way.
    cutters = participants.get("cutters")
    if cutters is not None and cutters["adapter"] == "alsa":
        cutters["alsa_device"] = _MINIFUSE_ALSA_DEVICE
        cutters["alsa_period_frames"] = _MINIFUSE_ALSA_PERIOD_FRAMES
        if cutters["out_channels"] > 0:
            cutters["alsa_out_channels"] = _MINIFUSE_HW_CHANNELS
            cutters["alsa_channel_map"] = ",".join(
                str(i + 1) for i in range(cutters["out_channels"])
            )
        if cutters["in_channels"] > 0:
            cutters["alsa_in_channels"] = _MINIFUSE_HW_CHANNELS
            cutters["alsa_in_channel_map"] = ",".join(
                str(i + 1) for i in range(cutters["in_channels"])
            )

    ordered = sorted(participants.values(), key=lambda p: p["order"])
    for p in ordered:
        del p["order"]
    return HUB, ordered, points


def _fmt_gain(g):
    """Canonical gain string: `-8.0`, `-10.0`, `-8.25` — always at least one decimal, no trailing 0s."""
    s = f"{g:.4f}".rstrip("0").rstrip(".")
    if "." not in s:
        s += ".0"
    return s


def _check_level(level, points):
    """Fail the generation when a slider source routes nothing into its dst (the hub would refuse
    the TOML at load; the converter says it first, naming the slider). A master (intercom#38) takes
    no sources and needs at least one point into its dst."""
    if level.get("master"):
        if level.get("sources"):
            raise ValueError(f"level {level['name']!r}: a master takes no sources")
        if not any(pt["dst"] == level["dst"] for pt in points):
            raise ValueError(f"level {level['name']!r}: master has no point into {level['dst']!r}")
        return
    for src in level["sources"]:
        name, _, ch = src.partition(":")
        hits = [
            pt
            for pt in points
            if pt["src"] == name and pt["dst"] == level["dst"] and (not ch or pt["in_ch"] == int(ch))
        ]
        if not hits:
            raise ValueError(f"level {level['name']!r}: source {src!r} has no point into {level['dst']!r}")


def render(model):
    """Render (hub, participants, points) into the intercom.toml text (deterministic)."""
    hub, participants, points = model
    out = []
    out.append("# strih-snv intercom hub routing — GENERATED from the VB-Matrix XML (issue 1345 M1).")
    out.append("# DO NOT EDIT BY HAND. Regenerate:")
    out.append(
        "#   python3 scripts/vbmatrix_to_intercom_toml.py "
        "tests/fixtures/vbmatrix-coconut-today.xml > intercom.strih-snv.toml"
    )
    out.append("# The byte-for-byte parity is pinned by tests/python/test_vbmatrix_to_intercom_toml_1345.py.")
    out.append("")
    out.append("[hub]")
    out.append(f'bind = "{hub["bind"]}"')
    out.append(f'vban_bind = "{hub["vban_bind"]}"')
    out.append(f'sample_rate = {hub["sample_rate"]}')
    out.append(f'block_frames = {hub["block_frames"]}')
    out.append(f'machine = "{hub["machine"]}"')
    out.append("")

    # The in-hub WebRTC phone leg (intercom#42 phase 4) with the hub's Cloudflare TURN relay.
    out.append("[webrtc]")
    out.append(f'udp_bind = "{WEBRTC["udp_bind"]}"')
    out.append(f'turn = "{WEBRTC["turn"]}"')
    out.append("")

    out.append("# intercom#115 (owner 23.12.2026): the cutter approves a new cameraman. Until this day (UTC) every")
    out.append("# phone that connects is approved by itself: the event of 27.12.2026 puts the crew on the list.")
    out.append("[phone_access]")
    out.append(f'learn_until = "{PHONES_LEARN_UNTIL}"')
    out.append("")

    # The Interkom picture (issue 1345 M3c) — the NDI low-bandwidth → JPEG → /interkom.mjpeg pipe.
    out.append("[video]")
    out.append(f'ndi_source_name = "{VIDEO["ndi_source_name"]}"')
    out.append(f'fps = {VIDEO["fps"]}')
    out.append(f'jpeg_quality = {VIDEO["jpeg_quality"]}')
    out.append(f'enabled = {"true" if VIDEO["enabled"] else "false"}')
    out.append("")

    # The hub's own Dante device (intercom#5), beside the VBAN legs.
    out.append("[dlink]")
    out.append(f'name = "{DLINK["name"]}"')
    out.append(f'iface = "{DLINK["iface"]}"')
    joined = ", ".join(f'"{c}"' for c in DLINK["rx"])
    out.append(f"rx = [{joined}]")
    for key in ("arc_port", "cmc_port", "flows_port", "process_id", "network_rate"):
        out.append(f"{key} = {DLINK[key]}")
    out.append("# intercom#92 (owner 16.12.2026): P = 1 ms network latency + 25 ms = 26 ms; the default 13.04 ms")
    out.append("# went red whenever the hub's pump ran late on the busy box.")
    out.append(f"receive_buffer_ms = {DLINK['receive_buffer_ms']}")
    out.append("# intercom#92 (owner 18.12.2026): W = 4096 samples; the pump ran 15-32 ms late under service load.")
    out.append(f"work_margin_ms = {DLINK['work_margin_ms']}")
    out.append("")
    for rx, tx_channel, tx_device in DLINK["subscribe"]:
        if rx not in DLINK["rx"]:
            raise ValueError(f"dlink subscribe: rx {rx!r} is not one of {DLINK['rx']}")
        out.append("[[dlink.subscribe]]")
        # json.dumps is a valid TOML basic string (a Dante name may hold '"' or '\\').
        out.append(f"rx = {json.dumps(rx, ensure_ascii=False)}")
        out.append(f"tx_channel = {json.dumps(tx_channel, ensure_ascii=False)}")
        out.append(f"tx_device = {json.dumps(tx_device, ensure_ascii=False)}")
        out.append("")

    for p in list(participants) + [DLINK_PARTICIPANT]:
        out.append("[[participant]]")
        out.append(f'name = "{p["name"]}"')
        out.append(f'role = "{p["role"]}"')
        out.append(f'adapter = "{p["adapter"]}"')
        if "host" in p:
            out.append(f'host = "{p["host"]}"')
        if p["name"] in MAP_NODES:
            out.append(f'map_node = "{MAP_NODES[p["name"]]}"')
        if "in_stream" in p:
            out.append(f'in_stream = "{p["in_stream"]}"')
        if "out_stream" in p:
            out.append(f'out_stream = "{p["out_stream"]}"')
        if "pipewire_target" in p:
            out.append(f'pipewire_target = "{p["pipewire_target"]}"')
        if "pipewire_source" in p:
            out.append(f'pipewire_source = "{p["pipewire_source"]}"')
        if "pipewire_channel_map" in p:
            out.append(f'pipewire_channel_map = "{p["pipewire_channel_map"]}"')
        if "alsa_card" in p:
            out.append(f'alsa_card = "{p["alsa_card"]}"')
        for key in ("alsa_device", "alsa_period_frames", "alsa_out_channels", "alsa_in_channels"):
            if key in p:
                out.append(f"{key} = {p[key]}")
        for key in ("alsa_channel_map", "alsa_in_channel_map"):
            if key in p:
                out.append(f'{key} = "{p[key]}"')
        if "source_streams" in p:
            joined = ", ".join(f'"{s}"' for s in p["source_streams"])
            out.append(f"source_streams = [{joined}]")
        if "target_ms" in p:
            out.append(f'target_ms = {p["target_ms"]}')
        out.append(f'in_channels = {p["in_channels"]}')
        out.append(f'out_channels = {p["out_channels"]}')
        out.append("")

    for pt in points:
        out.append("[[point]]")
        out.append(f'src = "{pt["src"]}"')
        out.append(f'in_ch = {pt["in_ch"]}')
        out.append(f'dst = "{pt["dst"]}"')
        out.append(f'out_ch = {pt["out_ch"]}')
        if pt["gain_db"] != 0.0:
            out.append(f"gain_db = {_fmt_gain(pt['gain_db'])}")
        if pt["mute"]:
            out.append("mute = true")
        out.append("")

    for level in LEVELS:
        _check_level(level, points)
        out.append("[[level]]")
        out.append(f"name = {json.dumps(level['name'])}")
        out.append(f"label = {json.dumps(level['label'], ensure_ascii=False)}")
        out.append(f"dst = {json.dumps(level['dst'])}")
        if level.get("master"):
            out.append("master = true")
        else:
            joined = ", ".join(json.dumps(src) for src in level["sources"])
            out.append(f"sources = [{joined}]")
        if level.get("from"):
            out.append(f"from = {json.dumps(level['from'])}")
        out.append("")

    return "\n".join(out) + "\n"


def convert(xml_text):
    """XML text → intercom.toml text."""
    return render(build_model(xml_text))


def main(argv):
    if len(argv) != 2:
        sys.stderr.write(f"usage: {argv[0]} <vbmatrix.xml>\n")
        return 2
    with open(argv[1], "r", encoding="utf-8") as fh:
        xml_text = fh.read()
    sys.stdout.write(convert(xml_text))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
