"""The per-event phone report (intercom#36, owner 7.12.2026): sessions, outages and their causes
from the hub's own journal lines (scripts/phone_report.py)."""

import importlib.util
import sys
from datetime import datetime, timezone
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "phone_report", Path(__file__).resolve().parents[2] / "scripts" / "phone_report.py"
)
pr = importlib.util.module_from_spec(SPEC)
sys.modules["phone_report"] = pr  # dataclasses look their module up by name
SPEC.loader.exec_module(pr)

PREFIX = "2026-12-06T10:00:00+01:00 strih-snv intercom-hub[40624]: "


def line(ts: str, msg: str, target: str = "webrtc_leg") -> str:
    """A journal line as `journalctl -o short-iso` prints the hub's tracing line (UTC inside)."""
    return f"{PREFIX}2026-12-06T{ts}Z  INFO intercom_hub::{target}: {msg}\n"


START = "webrtc: phone session started (ICE + DTLS up)"
END = "webrtc: phone session ended"
BACK = "webrtc: phone back"
LISTEN = "webrtc: phone leg listening (ICE-lite; with turn the hub's own relayed candidate joins the host ones) bind=0.0.0.0:6992"


def back(phone, old, cause, away_ms, **kw):
    extra = " ".join(f"{k}={v}" for k, v in kw.items())
    return (
        f'{BACK} phone={phone} display=Jozef 7 reconnect_of="{old}" cause="{cause}" '
        f"away_ms={away_ms} {extra}".rstrip()
    )


# A synthetic event 09:00-10:00 UTC (10:00-11:00 local).
JOURNAL = [
    line("08:59:00.000000", LISTEN),
    # Jozef 7: on from 09:00, a radio gap healed in the grace, then the screen locked: the hub
    # dropped it, the page came back by itself 62 s later and said why.
    line("09:00:00.000000", f"{START} phone=aaaa1111 display=Jozef 7 slot=0"),
    line("09:10:00.000000", "webrtc: ICE disconnected, keeping the session for the grace phone=aaaa1111 display=Jozef 7 grace_ms=10000"),
    line("09:10:03.000000", "webrtc: ICE recovered phone=aaaa1111 display=Jozef 7 after_ms=3000"),
    line("09:20:00.000000", f'{END} phone=aaaa1111 display=Jozef 7 why="ICE disconnected" grace_ms=10000 age_s=1200 rx_packets=0 tx_packets=1 rx_lost_frames=0'),
    line("09:21:00.000000", f'{START} phone=bbbb2222 display=Jozef 7 slot=0 reconnect_of="aaaa1111"'),
    line("09:21:00.100000", back("bbbb2222", "aaaa1111", "hidden", 62000, hidden_ms=61000, trigger='"pc_failed"', reload="false")),
    # alex: a fresh join after a reload (no reconnect_of), the page says reload; then the page
    # was closed at the end (no dropout).
    line("09:05:00.000000", f"{START} phone=cccc3333 display=alex slot=1"),
    line("09:30:00.000000", f'{END} phone=cccc3333 display=alex why="ICE disconnected" grace_ms=10000 age_s=1500 rx_packets=0 tx_packets=1 rx_lost_frames=0'),
    line("09:30:20.000000", f"{START} phone=dddd4444 display=alex slot=1"),
    line("09:30:20.100000", f'{BACK} phone=dddd4444 display=alex cause="reload" away_ms=25000 reload=true'),
    line("09:50:00.000000", f'{END} phone=dddd4444 display=alex why="left" age_s=1180 rx_packets=0 tx_packets=1 rx_lost_frames=0'),
    # Cam 1 from 09:02; then the hub restarts at 09:55, which ends every open session (Cam 1 and
    # Jozef 7): both come back as fresh joins (a restarted hub knows no claim).
    line("09:02:00.000000", f"{START} phone=eeee5555 display=Cam 1 slot=2"),
    line("09:55:00.000000", LISTEN),
    line("09:55:20.000000", f"{START} phone=gggg7777 display=Jozef 7 slot=0"),
    line("09:55:30.000000", f"{START} phone=ffff6666 display=Cam 1 slot=1"),
    # Outside the window (after 10:00 UTC): ignored.
    line("10:30:00.000000", f"{START} phone=9999aaaa display=Late slot=3"),
]

SINCE = datetime(2026, 12, 6, 9, 0, tzinfo=timezone.utc)
UNTIL = datetime(2026, 12, 6, 10, 0, tzinfo=timezone.utc)


def rows():
    events = [e for e in (pr.parse_line(l) for l in JOURNAL) if e]
    sessions = [s for s in pr.sessions_from(events) if s.start <= UNTIL]
    return pr.per_display(sessions, UNTIL)


def test_fields_parse_an_unquoted_display_with_spaces_and_quoted_values():
    f = pr.parse_fields(' phone=af21055c display=Jozef 7 why="ICE disconnected" age_s=2547')
    assert f == {"phone": "af21055c", "display": "Jozef 7", "why": "ICE disconnected", "age_s": "2547"}


def test_a_line_without_the_journal_prefix_and_with_colours_parses_too():
    e = pr.parse_line(f"\x1b[2m2026-12-06T09:00:00.5Z\x1b[0m  INFO intercom_hub::webrtc_leg: {START} phone=ab display=x slot=0")
    assert e and e.kind == "started" and e.fields["display"] == "x"
    assert pr.parse_line("2026-12-06T09:00:00Z  INFO intercom_hub::http: something else") is None


def test_connected_time_per_display_name_across_sessions():
    r = rows()
    connected, _, ss = r["Jozef 7"]
    # 09:00-09:20, 09:21-09:55 (the hub restart) and 09:55:20-10:00 (the window end).
    assert len(ss) == 3
    assert connected == 20 * 60 + 34 * 60 + (4 * 60 + 40)
    assert r["alex"][0] == 25 * 60 + (19 * 60 + 40)
    assert r["Cam 1"][0] == 53 * 60 + (4 * 60 + 30)


def test_a_grace_heal_and_a_page_reconnect_with_its_reason():
    _, outages, _ = rows()["Jozef 7"]
    healed, locked, restart = outages
    assert (restart.side, restart.length_s) == ("hub", 20.0)
    assert (healed.length_s, healed.side, healed.healed) == (3.0, "network", "healed within the grace")
    assert locked.side == "phone"
    assert locked.healed == "page reconnected (same page)"
    assert locked.length_s == 62.0  # the page's own away time beats the hub's 60 s gap
    assert "page: hidden" in locked.detail and "hidden 61.0 s" in locked.detail
    assert "trigger pc_failed" in locked.detail and "hub: ICE disconnected" in locked.detail


def test_a_reload_is_phone_side_and_a_close_at_the_end_is_no_outage():
    _, outages, _ = rows()["alex"]
    assert len(outages) == 1
    o = outages[0]
    assert (o.side, o.healed, o.length_s) == ("phone", "page reloaded", 25.0)


def test_a_hub_restart_ends_the_open_sessions_on_the_hub_side():
    _, outages, ss = rows()["Cam 1"]
    assert ss[0].why == pr.HUB_RESTART
    assert outages[0].side == "hub" and outages[0].length_s == 30.0
    assert outages[0].healed == "new session (reload / new join)"


def test_an_old_page_without_a_report_is_unknown_and_a_phone_that_never_returns_runs_to_the_window_end():
    events = [
        pr.parse_line(line("09:00:00.000000", f"{START} phone=a1 display=X slot=0")),
        pr.parse_line(line("09:10:00.000000", f'{END} phone=a1 display=X why="ICE disconnected" age_s=600')),
    ]
    _, outages, _ = pr.per_display(pr.sessions_from(events), UNTIL)["X"]
    assert [(o.side, o.healed, o.length_s) for o in outages] == [("unknown", "did not come back", 3000.0)]


def test_renames_follow_the_session():
    events = [
        pr.parse_line(line("09:00:00.000000", f"{START} phone=a1 display=Kameraman slot=0")),
        pr.parse_line(line("09:00:05.000000", "webrtc: phone renamed phone=a1 old=Kameraman new=Peter")),
        pr.parse_line(line("09:30:00.000000", f'{END} phone=a1 display=Peter why="left" age_s=1795')),
    ]
    r = pr.per_display(pr.sessions_from(events), UNTIL)
    assert list(r) == ["Peter"] and r["Peter"][1] == []


def test_the_whole_report_text_and_the_window():
    text = pr.report(JOURNAL, SINCE, UNTIL)
    assert text.startswith("Phone report 06.12.2026 10:00 – 06.12.2026 11:00\n")
    assert "Late" not in text
    # Local time (Europe/Bratislava, UTC+1 in December).
    assert "  10:21:00" not in text and "  10:20:00" in text
    assert "Jozef 7: connected 58m40s in 3 session(s)" in text
    assert "(the hub restarted)" in text
    assert text.rstrip().splitlines()[-1] == (
        "SUMMARY: 3 phone(s), 5 outage(s) (1 healed within the grace); "
        "phone 2, network 1, hub 2, left 0, unknown 0"
    )


def test_the_acceptance_line_when_every_outage_is_phone_side():
    j = [
        line("09:00:00.000000", f"{START} phone=aaaa1111 display=Jozef 7 slot=0"),
        line("09:20:00.000000", f'{END} phone=aaaa1111 display=Jozef 7 why="ICE disconnected" age_s=1200'),
        line("09:21:00.000000", f'{START} phone=bbbb2222 display=Jozef 7 slot=0 reconnect_of="aaaa1111"'),
        line("09:21:00.100000", back("bbbb2222", "aaaa1111", "hidden", 62000)),
    ]
    assert pr.report(j, SINCE, UNTIL).rstrip().endswith("every outage explained, none hub/network-side")


def test_the_cli_reads_a_file_and_takes_local_window_times(tmp_path, capsys):
    f = tmp_path / "journal.txt"
    f.write_text("".join(JOURNAL))
    assert pr.main(["--since", "2026-12-06T10:00", "--until", "2026-12-06T11:00", str(f)]) == 0
    out = capsys.readouterr().out
    assert "SUMMARY: 3 phone(s)" in out
