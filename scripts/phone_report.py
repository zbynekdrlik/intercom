#!/usr/bin/env python3
"""Per-event phone report from the hub's own journal (intercom#36, owner 7.12.2026: long-term
stability is measured on real events, not a one-off test).

Usage (the supervisor, read-only on the box):

    journalctl -u intercom-hub -o short-iso --since "2026-12-06 07:00" --until "2026-12-06 12:00" \\
        | python3 scripts/phone_report.py --since 2026-12-06T07:00+01:00 --until 2026-12-06T12:00+01:00

The window may also be left out (the whole input). Times in the window flags without an offset are
Europe/Bratislava local; the report prints local times.

It reads the `webrtc:` lines of `hub/src/webrtc_leg.rs` (keyed by `phone` = the session's short id
and `display`): `phone session started` (+ `reconnect_of` since 1.9.48), `ICE disconnected, keeping
the session for the grace`, `ICE recovered`, `phone session ended` (`why`), `phone renamed`,
`phone back` (the page's own report of why it was gone, 1.9.48) and `phone leg listening` (a hub
start: every open session ended with it). Per display name it prints the connected time, every
outage (start, length, cause class, how it healed) and a summary line; then one summary line for
the whole event.

Cause classes: `phone` (the page was hidden / the screen locked, froze, or was reloaded), `network`
(offline or a connection change, or the media path broke while the page stayed visible), `hub` (the
page could not reach the hub, or the hub restarted), `left` (the page was closed), `unknown` (an
older page or no report).

Stdlib only.
"""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass, field
from datetime import datetime, timedelta, timezone
from zoneinfo import ZoneInfo

LOCAL = ZoneInfo("Europe/Bratislava")

# `2026-12-06T09:24:03.443016Z  INFO intercom_hub::webrtc_leg: webrtc: ...` (the tracing line,
# with or without journalctl's own prefix in front of it).
LINE = re.compile(
    r"(?P<ts>\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z)\s+(?P<level>[A-Z]+)\s+(?P<target>[\w:]+): (?P<msg>.*)$"
)
ANSI = re.compile(r"\x1b\[[0-9;]*m")
FIELD = re.compile(r"(?:^| )([a-z_]+)=")

MESSAGES = {
    "started": "webrtc: phone session started (ICE + DTLS up)",
    "ended": "webrtc: phone session ended",
    "grace": "webrtc: ICE disconnected, keeping the session for the grace",
    "recovered": "webrtc: ICE recovered",
    "renamed": "webrtc: phone renamed",
    "back": "webrtc: phone back",
    "listening": "webrtc: phone leg listening",
}

# The page's causes (hub/src/phone_away.rs CAUSES) -> the side.
SIDE_OF_CAUSE = {
    "hidden": "phone",
    "frozen": "phone",
    "reload": "phone",
    "network": "network",
    "link_lost": "network",
    "hub_unreachable": "hub",
}
SIDES = ("phone", "network", "hub", "left", "unknown")
HUB_RESTART = "hub restart"


@dataclass
class Event:
    at: datetime
    kind: str
    fields: dict[str, str]


@dataclass
class Session:
    phone: str
    display: str
    start: datetime
    reconnect_of: str | None = None
    end: datetime | None = None
    why: str | None = None
    back: dict[str, str] | None = None
    healed: list[tuple[datetime, float]] = field(default_factory=list)


@dataclass
class Outage:
    start: datetime
    length_s: float
    side: str
    detail: str
    healed: str


def parse_fields(rest: str) -> dict[str, str]:
    """`k=v k2="v 2"` after the message; an unquoted value runs to the next ` key=`."""
    out: dict[str, str] = {}
    marks = list(FIELD.finditer(rest))
    for i, m in enumerate(marks):
        end = marks[i + 1].start() if i + 1 < len(marks) else len(rest)
        v = rest[m.end() : end].strip()
        if len(v) >= 2 and v[0] == '"' and v[-1] == '"':
            v = v[1:-1]
        out[m.group(1)] = v
    return out


def parse_line(line: str) -> Event | None:
    m = LINE.search(ANSI.sub("", line.rstrip("\n")))
    if not m:
        return None
    msg = m.group("msg")
    for kind, text in MESSAGES.items():
        if msg.startswith(text):
            at = datetime.fromisoformat(m.group("ts").replace("Z", "+00:00"))
            return Event(at, kind, parse_fields(msg[len(text) :]))
    return None


def parse_when(text: str) -> datetime:
    t = datetime.fromisoformat(text)
    return t if t.tzinfo else t.replace(tzinfo=LOCAL)


def sessions_from(events: list[Event]) -> list[Session]:
    """Build every session from the journal lines (in time order)."""
    open_by_phone: dict[str, Session] = {}
    done: list[Session] = []
    pending_grace: dict[str, datetime] = {}
    for e in sorted(events, key=lambda e: e.at):
        f = e.fields
        ph = f.get("phone", "")
        if e.kind == "listening":
            for s in open_by_phone.values():
                s.end, s.why = e.at, HUB_RESTART
                done.append(s)
            open_by_phone.clear()
        elif e.kind == "started":
            open_by_phone[ph] = Session(ph, f.get("display", "?"), e.at, f.get("reconnect_of"))
        elif e.kind == "back" and ph in open_by_phone:
            open_by_phone[ph].back = f
        elif e.kind == "renamed" and ph in open_by_phone:
            open_by_phone[ph].display = f.get("new", open_by_phone[ph].display)
        elif e.kind == "grace":
            pending_grace[ph] = e.at
        elif e.kind == "recovered" and ph in open_by_phone:
            ms = float(f.get("after_ms", "0") or 0)
            open_by_phone[ph].healed.append((pending_grace.pop(ph, e.at - timedelta(milliseconds=ms)), ms / 1000))
        elif e.kind == "ended" and ph in open_by_phone:
            s = open_by_phone.pop(ph)
            s.end, s.why = e.at, f.get("why", "?")
            if "display" in f:
                s.display = f["display"]
            done.append(s)
    done.extend(open_by_phone.values())
    return sorted(done, key=lambda s: s.start)


def side_of(prev: Session, nxt: Session | None) -> tuple[str, str]:
    """The outage between `prev`'s end and `nxt`'s start: its side and a short detail."""
    if prev.why == HUB_RESTART:
        return "hub", "the hub restarted"
    back = nxt.back if nxt else None
    if back:
        cause = back.get("cause", "?")
        bits = [f"page: {cause}"]
        for k in ("hidden_ms", "frozen_ms", "offline_ms"):
            if back.get(k, "0") not in ("0", ""):
                bits.append(f"{k[:-3]} {int(back[k]) / 1000:.1f} s")
        if back.get("trigger"):
            bits.append(f"trigger {back['trigger']}")
        if back.get("net_type"):
            bits.append(back["net_type"])
        return SIDE_OF_CAUSE.get(cause, "unknown"), ", ".join(bits)
    if prev.why == "left":
        return "left", "page closed"
    return "unknown", "no page report"


def why_line(detail: str, why: str | None) -> str:
    """The outage's detail plus the hub's end reason (once)."""
    return detail if why == HUB_RESTART else f"{detail}; hub: {why}"


def clip(t: datetime, lo: datetime | None, hi: datetime | None) -> datetime:
    if lo and t < lo:
        return lo
    if hi and t > hi:
        return hi
    return t


def per_display(sessions: list[Session], until: datetime | None):
    """{display: (connected_s, [Outage], sessions)} for the sessions given (already windowed)."""
    by: dict[str, list[Session]] = {}
    for s in sessions:
        by.setdefault(s.display, []).append(s)
    out = {}
    for name, ss in by.items():
        ss.sort(key=lambda s: s.start)
        connected = 0.0
        outages: list[Outage] = []
        for i, s in enumerate(ss):
            end = s.end or until or s.start
            connected += max(0.0, (end - s.start).total_seconds())
            for at, length in s.healed:
                outages.append(Outage(at, length, "network", "ICE gap", "healed within the grace"))
            if s.end is None:
                continue
            nxt = ss[i + 1] if i + 1 < len(ss) else None
            side, detail = side_of(s, nxt)
            if nxt is None:
                if s.why == "left":
                    continue  # the page was closed at the end: no dropout
                gone = (until - s.end).total_seconds() if until else 0.0
                outages.append(Outage(s.end, gone, side, why_line(detail, s.why), "did not come back"))
                continue
            gap = max(0.0, (nxt.start - s.end).total_seconds())
            page_away = float(nxt.back.get("away_ms", "0") or 0) / 1000 if nxt.back else 0.0
            if s.why == "replaced by its reconnect" and nxt.back:
                # The page noticed first and replaced the live session: its own away time is the outage.
                length = page_away
            else:
                length = max(gap, page_away)
            how = (
                "page reconnected (same page)"
                if nxt.reconnect_of and nxt.reconnect_of == s.phone
                else "new session (reload / new join)"
            )
            if nxt.back and nxt.back.get("reload") == "true":
                how = "page reloaded"
            outages.append(Outage(s.end, length, side, why_line(detail, s.why), how))
        outages.sort(key=lambda o: o.start)
        out[name] = (connected, outages, ss)
    return out


def hms(seconds: float) -> str:
    s = int(round(seconds))
    h, s = divmod(s, 3600)
    m, s = divmod(s, 60)
    return f"{h}h{m:02d}m{s:02d}s" if h else f"{m}m{s:02d}s"


def length(seconds: float) -> str:
    return f"{seconds:.1f} s" if seconds < 60 else hms(seconds)


def local(t: datetime) -> str:
    return t.astimezone(LOCAL).strftime("%H:%M:%S")


def report(lines, since: datetime | None, until: datetime | None) -> str:
    events = [e for e in (parse_line(l) for l in lines) if e]
    sessions = sessions_from(events)
    windowed = []
    for s in sessions:
        if until and s.start > until:
            continue
        if since and s.end and s.end < since:
            continue
        windowed.append(s)
    if until:
        for s in windowed:
            if s.end and s.end > until:
                s.end, s.why = None, None
    for s in windowed:
        s.start = clip(s.start, since, until)
    last = until or max((e.at for e in events), default=None)
    rows = per_display(windowed, last)
    out = []
    head = "Phone report"
    if since or until:
        head += f" {since.astimezone(LOCAL).strftime('%d.%m.%Y %H:%M') if since else '…'}"
        head += f" – {until.astimezone(LOCAL).strftime('%d.%m.%Y %H:%M') if until else '…'}"
    out.append(head)
    totals = {k: 0 for k in SIDES}
    total_outages = 0
    total_healed = 0
    for name in sorted(rows, key=str.lower):
        connected, outages, ss = rows[name]
        out.append("")
        out.append(f"{name}: connected {hms(connected)} in {len(ss)} session(s)")
        sides = {k: 0 for k in SIDES}
        for o in outages:
            sides[o.side] += 1
            totals[o.side] += 1
            total_outages += 1
            total_healed += o.healed == "healed within the grace"
            out.append(f"  {local(o.start)}  {length(o.length_s):>9}  {o.side:<7}  {o.healed}  ({o.detail})")
        longest = max((o.length_s for o in outages), default=0.0)
        healed = sum(o.healed == "healed within the grace" for o in outages)
        out.append(
            f"  = {len(outages)} outage(s), {healed} healed within the grace, longest {length(longest)}; "
            + ", ".join(f"{k} {sides[k]}" for k in SIDES)
        )
    out.append("")
    out.append(
        f"SUMMARY: {len(rows)} phone(s), {total_outages} outage(s) ({total_healed} healed within the grace); "
        + ", ".join(f"{k} {totals[k]}" for k in SIDES)
        + ("; every outage explained, none hub/network-side" if total_outages and totals["network"] + totals["hub"] + totals["unknown"] == 0 else "")
    )
    return "\n".join(out) + "\n"


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--since", type=parse_when, help="window start (ISO, local when no offset)")
    ap.add_argument("--until", type=parse_when, help="window end (ISO, local when no offset)")
    ap.add_argument("journal", nargs="?", help="journal text file (default: stdin)")
    a = ap.parse_args(argv)
    if a.journal:
        with open(a.journal, encoding="utf-8", errors="replace") as f:
            text = f.readlines()
    else:
        text = sys.stdin.readlines()
    sys.stdout.write(report(text, a.since, a.until))
    return 0


if __name__ == "__main__":
    sys.exit(main())
