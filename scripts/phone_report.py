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
the session for the grace`, `ICE recovered`, `phone session ended` (`why`; `page_hidden_ms` since
1.9.75: how long its page had been hidden), `phone renamed`, `phone back` (the page's own report of
why it was gone, 1.9.48), `phone last page` (a fresh page's facts about how the old one ended, 2.0.9)
and `phone leg listening` (a hub
start: every open session ended at the old hub's last line). Sessions are chained per PHONE: a
reconnect follows the id it names, a fresh page the id its old page had; any other fresh join (a
restarted hub, an older page) follows the session of the same name that ended last. Per phone it prints the connected time, every outage (start,
length, cause side, how it healed) and a summary line; then one summary line for the whole event.

Cause sides: `phone` (the page was hidden / the screen locked, froze, or was reloaded), `network`
(offline or a connection change, or the media path broke while the page stayed visible), `hub` (the
page could not reach the hub, or the hub restarted), `left` (the page was closed), `unknown` (an
older page, no report, or a page that just stopped: its last sign of life is then shown as it is).

Stdlib only.
"""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass, field
from datetime import datetime, timedelta
from zoneinfo import ZoneInfo

LOCAL = ZoneInfo("Europe/Bratislava")

# `2026-12-06T09:24:03.443016Z  INFO intercom_hub::webrtc_leg: webrtc: ...` (the tracing line,
# with or without journalctl's own prefix in front of it).
LINE = re.compile(
    r"(?P<ts>\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z)\s+(?P<level>[A-Z]+)\s+(?P<target>[\w:]+): (?P<msg>.*)$"
)
ANSI = re.compile(r"\x1b\[[0-9;]*m")
FIELD = re.compile(r"(?:^| )([a-z_]+)=")
# journalctl -o short-iso's own timestamp (any unit line, e.g. systemd's "Stopping ...").
JOURNAL_TS = re.compile(r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:[+-]\d\d:?\d\d|Z)) ")

MESSAGES = {
    "started": "webrtc: phone session started (ICE + DTLS up)",
    "ended": "webrtc: phone session ended",
    "grace": "webrtc: ICE disconnected, keeping the session for the grace",
    "recovered": "webrtc: ICE recovered",
    "renamed": "webrtc: phone renamed",
    "back": "webrtc: phone back",
    "last_page": "webrtc: phone last page",
    "gave_up": "webrtc: phone gave its session up",
    "listening": "webrtc: phone leg listening",
}
# The field the hub logs right after the free-text `display` of each line (tracing keeps the
# order). The display is unquoted and anyone may name a phone, so it ends at the LAST occurrence
# of that key: a name such as `x why=left` or `x reconnect_of=abc` cannot inject a field.
AFTER_DISPLAY = {
    "started": "slot",
    "ended": "why",
    "grace": "grace_ms",
    "recovered": "after_ms",
    "back": "cause",
    "last_page": "last_phone",
}
RECONNECT_OF_TAIL = re.compile(r' reconnect_of="?([0-9a-f]{8})"?$')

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
# The hub's own reason (hub/src/webrtc_leg.rs) when a phone just went quiet.
ICE_DISCONNECTED = "ICE disconnected"
# The page tore a broken session down itself (since 2.0.10; before, the hub said `left` for it).
GAVE_UP = "gave up"
# How a page ends its session: `left` = its DELETE, `closed` = the browser's own DTLS close, which may
# overtake the DELETE. A page that gave up says so in a line of its own (`gave_up`) even then.
ENDED_BY_PAGE = ("left", "closed")
HEALED = "healed within the grace"
# A fresh join that names no earlier session (an older page, a restarted hub) continues the phone
# whose session of the same name ended last, within this long.
RELINK_S = 30 * 60


# A page killed and opened again is back before the hub ends the old session (about 25 s: the ICE
# timeout and the grace). An old session that ends later than this after the page's last sign of life
# was still on: another tab of that phone.
QUICK_RETURN_S = 35

# A reload is back within this long; a longer gap has another reason (the hub, the network).
RELOAD_S = 60

# A page hidden at most this long before the hub lost its phone explains the loss (a locked phone
# goes quiet within seconds to a minute); one that worked hidden for longer was lost otherwise.
HIDDEN_LOSS_S = 60


@dataclass
class Event:
    at: datetime
    kind: str
    fields: dict[str, str]


@dataclass
class LastPage:
    """A fresh page's facts about the page before it (hub/src/phone_away.rs `LastPage`)."""

    phone: str  # the session that page had
    alive: datetime  # its last sign of life
    hidden_since: datetime | None
    online: bool
    connected: bool
    closed: bool

    @classmethod
    def from_event(cls, e: Event) -> LastPage:
        f = e.fields
        alive = e.at - timedelta(milliseconds=int(f.get("age_ms", "0") or 0))
        hidden = timedelta(milliseconds=int(f["hidden_ms"])) if "hidden_ms" in f else None
        return cls(
            phone=f.get("last_phone", ""),
            alive=alive,
            hidden_since=None if hidden is None else alive - hidden,
            online=f.get("online") == "true",
            connected=f.get("connected") == "true",
            closed=f.get("closed") == "true",
        )

    def text(self) -> str:
        bits = [
            f"page last alive {local(self.alive)}",
            f"hidden since {local(self.hidden_since)}" if self.hidden_since else "visible",
            "online" if self.online else "offline",
            "connected" if self.connected else "not connected",
        ]
        return ", ".join(bits + ["closed"] * self.closed)


@dataclass
class Session:
    phone: str
    display: str
    start: datetime
    reconnect_of: str | None = None
    end: datetime | None = None
    why: str | None = None
    hidden_ms: int | None = None  # its page was hidden this long when the session ended
    grace_ms: int = 0  # the ICE grace that ran out before that end
    back: dict[str, str] | None = None
    last_page: LastPage | None = None
    healed: list[tuple[datetime, float]] = field(default_factory=list)
    linked: bool = False  # a later session of the same phone continues this one


@dataclass
class Outage:
    start: datetime
    length_s: float
    side: str
    detail: str
    healed: str


def unquote(v: str) -> str:
    v = v.strip()
    return v[1:-1] if len(v) >= 2 and v[0] == '"' and v[-1] == '"' else v


def parse_fields(rest: str) -> dict[str, str]:
    """`k=v k2="v 2"`; an unquoted value runs to the next ` key=` (the last one of a key wins)."""
    out: dict[str, str] = {}
    marks = list(FIELD.finditer(rest))
    for i, m in enumerate(marks):
        end = marks[i + 1].start() if i + 1 < len(marks) else len(rest)
        out[m.group(1)] = unquote(rest[m.end() : end])
    return out


def parse_message(kind: str, rest: str) -> dict[str, str]:
    """A known line's fields, its free-text display (and a rename's names) cut safely."""
    if kind == "renamed":
        # `phone=<id> old=<name> new=<name>`: the first ` old=`, the last ` new=`.
        at_old, at_new = rest.find(" old="), rest.rfind(" new=")
        if at_old < 0 or at_new < at_old:
            return parse_fields(rest)
        f = parse_fields(rest[:at_old])
        f["old"] = unquote(rest[at_old + 5 : at_new])
        f["new"] = unquote(rest[at_new + 5 :])
        return f
    after = AFTER_DISPLAY.get(kind)
    at_display = rest.find(" display=")
    if not after or at_display < 0:
        return parse_fields(rest)
    at_after = rest.rfind(f" {after}=")
    if at_after < at_display:
        return parse_fields(rest)
    f = parse_fields(rest[:at_display])
    display = rest[at_display + 9 : at_after]
    if kind == "back":
        # `display=<name> reconnect_of="<id>" cause=...`: the optional id sits before the cut.
        m = RECONNECT_OF_TAIL.search(display)
        if m:
            f["reconnect_of"] = m.group(1)
            display = display[: m.start()]
    f.update(parse_fields(rest[at_after:]))
    f["display"] = unquote(display)
    return f


def parse_line(line: str) -> Event | None:
    """A known `webrtc:` line; `other` for any other hub or journal line (its time is the old
    hub's last sign of life before a restart); `None` for text without a time."""
    text = ANSI.sub("", line.rstrip("\n"))
    m = LINE.search(text)
    if not m:
        j = JOURNAL_TS.match(text)
        if not j:
            return None
        return Event(datetime.fromisoformat(j.group(1)), "other", {})
    at = datetime.fromisoformat(m.group("ts").replace("Z", "+00:00"))
    msg = m.group("msg")
    for kind, prefix in MESSAGES.items():
        if msg.startswith(prefix):
            return Event(at, kind, parse_message(kind, msg[len(prefix) :]))
    return Event(at, "other", {})


def parse_when(text: str) -> datetime:
    t = datetime.fromisoformat(text)
    return t if t.tzinfo else t.replace(tzinfo=LOCAL)


def sessions_from(events: list[Event]) -> list[Session]:
    """Build every session from the journal lines (in time order). A hub start ends every open
    session at the old hub's last line (its last sign of life), never at the new hub's start."""
    open_by_phone: dict[str, Session] = {}
    done: list[Session] = []
    pending_grace: dict[str, datetime] = {}
    last_at: datetime | None = None
    for e in sorted(events, key=lambda e: e.at):
        f = e.fields
        ph = f.get("phone", "")
        if e.kind == "listening":
            for s in open_by_phone.values():
                s.end = max(s.start, last_at) if last_at else e.at
                s.why = HUB_RESTART
                done.append(s)
            open_by_phone.clear()
        elif e.kind == "started":
            open_by_phone[ph] = Session(ph, f.get("display", "?"), e.at, f.get("reconnect_of"))
        elif e.kind == "back" and ph in open_by_phone:
            open_by_phone[ph].back = f
        elif e.kind == "last_page" and ph in open_by_phone:
            open_by_phone[ph].last_page = LastPage.from_event(e)
        elif e.kind == "renamed" and ph in open_by_phone:
            open_by_phone[ph].display = f.get("new", open_by_phone[ph].display)
        elif e.kind == "grace":
            pending_grace[ph] = e.at
        elif e.kind == "recovered" and ph in open_by_phone:
            ms = float(f.get("after_ms", "0") or 0)
            since = pending_grace.pop(ph, e.at - timedelta(milliseconds=ms))
            open_by_phone[ph].healed.append((since, ms / 1000))
        elif e.kind == "ended" and ph in open_by_phone:
            s = open_by_phone.pop(ph)
            s.end, s.why = e.at, f.get("why", "?")
            s.hidden_ms = int(f["page_hidden_ms"]) if "page_hidden_ms" in f else None
            s.grace_ms = int(f.get("grace_ms", "0") or 0)
            if "display" in f:
                s.display = f["display"]
            done.append(s)
        elif e.kind == "gave_up":
            for s in done:
                if s.phone == ph and s.why == "closed":
                    s.why = GAVE_UP  # its DTLS close reached the hub before its word
        if e.kind != "listening":
            last_at = e.at
    done.extend(open_by_phone.values())
    return sorted(done, key=lambda s: s.start)


def is_return(old: Session | None, s: Session) -> bool:
    """Whether the fresh page's session `s` continues `old`, the session its old page had."""
    if old is None or old.linked or old.end is None or s.last_page is None:
        return False
    if old.end <= s.start:
        return True
    silent_s = (old.end - s.last_page.alive).total_seconds()
    return old.why == ICE_DISCONNECTED and silent_s <= QUICK_RETURN_S


def page_words(prev: Session, nxt: Session | None) -> tuple[dict[str, str] | None, LastPage | None]:
    """What `nxt`'s page said about `prev`'s end: its away report and its old page's facts. A fresh
    page's own trouble to connect (`reload=false`) says nothing about how the old page ended."""
    if nxt is None:
        return None, None
    last = nxt.last_page if nxt.last_page and nxt.last_page.phone == prev.phone else None
    back = nxt.back
    if last and back and back.get("reload") != "true":
        back = None
    return back, last


def link(sessions: list[Session]) -> list[list[Session]]:
    """Chain the sessions per phone: a reconnect follows the session it names (`reconnect_of`);
    a fresh page follows the session its old page had, however long ago and under any name;
    any other fresh join follows the session of the same name that ended last within RELINK_S and
    that nothing continues yet. Two phones of one name stay apart while both are on."""
    by_id: dict[str, Session] = {}
    chains: list[list[Session]] = []
    chain_of: dict[int, int] = {}
    for s in sorted(sessions, key=lambda s: s.start):
        prev = None
        named = by_id.get(s.reconnect_of or "")
        old = by_id.get(s.last_page.phone) if s.last_page else None
        if named is not None and not named.linked:
            prev = named
        elif is_return(old, s):
            prev = old
        else:
            ended = [
                c[-1]
                for c in chains
                if c[-1].display == s.display
                and c[-1].end is not None
                and not c[-1].linked
                and c[-1].end <= s.start
                and (s.start - c[-1].end).total_seconds() <= RELINK_S
            ]
            if ended:
                prev = max(ended, key=lambda x: x.end)
        if prev is not None:
            prev.linked = True
            idx = chain_of[id(prev)]
            chains[idx].append(s)
        else:
            idx = len(chains)
            chains.append([s])
        chain_of[id(s)] = idx
        by_id[s.phone] = s
    return chains


def loss_of(prev: Session) -> datetime | None:
    """When the hub missed the phone (its grace began); `None` when the session ended otherwise."""
    if prev.why != ICE_DISCONNECTED or prev.end is None:
        return None
    return prev.end - timedelta(milliseconds=prev.grace_ms)


def worked_until_the_loss(prev: Session, last: LastPage) -> bool:
    """The old page was connected and online at its last sign of life, before any loss."""
    loss = loss_of(prev)
    return last.connected and last.online and (loss is None or last.alive <= loss)


def came_after_the_loss(cause: str, away_s: float, prev: Session, last: LastPage) -> bool:
    """Whether the old page's facts show that `cause` followed the outage and did not start it."""
    if cause == "reload":
        return away_s > RELOAD_S or not worked_until_the_loss(prev, last)
    loss = loss_of(prev) or prev.end
    return cause == "hidden" and loss is not None and (last.hidden_since or last.alive) > loss


def side_of(prev: Session, nxt: Session | None) -> tuple[str, str]:
    """The outage between `prev`'s end and `nxt`'s start: its side and a short detail."""
    if prev.why == HUB_RESTART:
        return "hub", "the hub restarted"
    back, last = page_words(prev, nxt)
    # Up to 2.0.9 the hub logged `left` for every DELETE: a page that closes sends one, and so does
    # a page that gives up a broken session (`gave up` since). The page's own word (its reconnect, a
    # reload) tells them apart.
    same_page = nxt is not None and nxt.reconnect_of == prev.phone
    if back and (prev.why not in ENDED_BY_PAGE or same_page or back.get("reload") == "true"):
        cause = back.get("cause", "?")
        bits = [f"page: {cause}"]
        for k in ("hidden_ms", "frozen_ms", "offline_ms"):
            if back.get(k, "0") not in ("0", ""):
                bits.append(f"{k[:-3]} {int(back[k]) / 1000:.1f} s")
        if back.get("trigger"):
            bits.append(f"trigger {back['trigger']}")
        if back.get("net_type"):
            bits.append(back["net_type"])
        side = SIDE_OF_CAUSE.get(cause, "unknown")
        if last:
            bits.append(last.text())
            if came_after_the_loss(cause, float(back.get("away_ms", "0") or 0) / 1000, prev, last):
                side = "unknown"
        return side, ", ".join(bits)
    if prev.why in ENDED_BY_PAGE and not same_page:
        if last and not (last.closed and last.connected):
            return "unknown", last.text()
        return "left", "page closed"
    bits = ["the page gave its session up"] if prev.why == GAVE_UP else []
    if last:
        bits.append(last.text())
    hidden_ms = prev.hidden_ms
    if hidden_ms is not None:
        bits.append(f"page hidden {hidden_ms / 1000:.1f} s before its end")
    elif last and last.hidden_since and prev.end:
        hidden_ms = (prev.end - last.hidden_since).total_seconds() * 1000
    if prev.why == ICE_DISCONNECTED:
        # Closed on purpose while all worked, before the hub missed it: only the goodbye got lost.
        if last and last.closed and worked_until_the_loss(prev, last):
            return "left", ", ".join(bits)
        # Negative: hidden after the loss. Not for `gave up`: the hub does not know when that loss began.
        if hidden_ms is not None and 0 <= hidden_ms - prev.grace_ms <= HIDDEN_LOSS_S * 1000:
            return "phone", ", ".join(bits)
    return "unknown", ", ".join(bits if last else ["no page report", *bits])


def why_line(detail: str, why: str | None) -> str:
    """The outage's detail plus the hub's end reason (once)."""
    return detail if why == HUB_RESTART else f"{detail}; hub: {why}"


def clip(t: datetime, lo: datetime | None, hi: datetime | None) -> datetime:
    if lo and t < lo:
        return lo
    if hi and t > hi:
        return hi
    return t


def chain_rows(chain: list[Session], until: datetime | None) -> tuple[float, list[Outage]]:
    """One phone's connected time and outages. An outage starts when the PAGE was gone (its own
    away time, which may begin while the hub still held the session: that stretch is then not
    connected time), else at the hub's end of the session."""
    connected = 0.0
    outages: list[Outage] = []
    for i, s in enumerate(chain):
        end = s.end or until or s.start
        connected += max(0.0, (end - s.start).total_seconds())
        for at, length_s in s.healed:
            outages.append(Outage(at, length_s, "network", "ICE gap", HEALED))
        if s.end is None:
            continue
        nxt = chain[i + 1] if i + 1 < len(chain) else None
        side, detail = side_of(s, nxt)
        if nxt is None:
            if s.why in ENDED_BY_PAGE:
                continue  # the page was closed at the end: no dropout
            gone = (until - s.end).total_seconds() if until else 0.0
            outages.append(Outage(s.end, max(0.0, gone), side, why_line(detail, s.why), "did not come back"))
            continue
        gone_at = s.end
        back, last = page_words(s, nxt)
        if back and side != "left":
            page_away = float(back.get("away_ms", "0") or 0) / 1000
            gone_at = nxt.start - timedelta(seconds=page_away)
        elif last and nxt.start < s.end:
            gone_at = last.alive  # back before the hub ended the old session
        gone_at = max(s.start, min(s.end, gone_at))
        connected -= (s.end - gone_at).total_seconds()  # the hub held it, the phone was gone
        length_s = max(0.0, (nxt.start - gone_at).total_seconds())
        if back and back.get("reload") == "true":
            how = "page reloaded"
        elif nxt.reconnect_of and nxt.reconnect_of == s.phone:
            how = "page reconnected (same page)"
        else:
            how = "new session (reload / new join)"
        outages.append(Outage(gone_at, length_s, side, why_line(detail, s.why), how))
    outages.sort(key=lambda o: o.start)
    return connected, outages


def per_display(sessions: list[Session], until: datetime | None):
    """{name: (connected_s, [Outage], sessions)} per phone (a chain of sessions, named by its last
    display; a second phone of the same name gets ` (2)`)."""
    out = {}
    for chain in link(sessions):
        base = chain[-1].display
        name, n = base, 2
        while name in out:
            name, n = f"{base} ({n})", n + 1
        connected, outages = chain_rows(chain, until)
        out[name] = (connected, outages, chain)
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
    events = [e for e in (parse_line(line) for line in lines) if e]
    sessions = sessions_from(events)
    known = [e for e in events if e.kind != "other"]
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
    last = until or max((e.at for e in known), default=None)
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
            total_healed += o.healed == HEALED
            out.append(f"  {local(o.start)}  {length(o.length_s):>9}  {o.side:<7}  {o.healed}  ({o.detail})")
        longest = max((o.length_s for o in outages if o.side != "left"), default=0.0)
        healed = sum(o.healed == HEALED for o in outages)
        out.append(
            f"  = {len(outages)} outage(s), {healed} healed within the grace, longest {length(longest)}; "
            + ", ".join(f"{k} {sides[k]}" for k in SIDES)
        )
    out.append("")
    clean = total_outages and totals["network"] + totals["hub"] + totals["unknown"] == 0
    out.append(
        f"SUMMARY: {len(rows)} phone(s), {total_outages} outage(s) ({total_healed} healed within the grace); "
        + ", ".join(f"{k} {totals[k]}" for k in SIDES)
        + ("; every outage explained, none hub/network-side" if clean else "")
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
