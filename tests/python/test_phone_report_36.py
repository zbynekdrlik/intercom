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
    # The old hub's last line (its status line): the open sessions end here, not at the restart.
    line("09:54:59.500000", "intercom-hub: status participants=11 underruns=0 overruns=0", "hub"),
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
    other = pr.parse_line("2026-12-06T09:00:00Z  INFO intercom_hub::http: something else")
    assert other and other.kind == "other"  # only its time counts (the last sign of life)
    sysd = pr.parse_line("2026-12-06T10:00:01+01:00 strih-snv systemd[1]: Stopping intercom-hub.service")
    assert sysd and sysd.kind == "other" and sysd.at == datetime(2026, 12, 6, 9, 0, 1, tzinfo=timezone.utc)
    assert pr.parse_line("no time here") is None


def test_connected_time_per_display_name_across_sessions():
    r = rows()
    connected, _, ss = r["Jozef 7"]
    # 09:00-09:19:58 (the page was gone 62 s before its reconnect, 2 s while the hub still held
    # it), 09:21-09:54:59.5 (the old hub's last line) and 09:55:20-10:00 (the window end).
    assert len(ss) == 3
    assert connected == 1198 + 2039.5 + 280
    assert r["alex"][0] == 1495 + 1180
    assert r["Cam 1"][0] == 3179.5 + 270


def test_a_grace_heal_and_a_page_reconnect_with_its_reason():
    _, outages, _ = rows()["Jozef 7"]
    healed, locked, restart = outages
    assert (restart.side, restart.length_s) == ("hub", 20.5)
    assert (healed.length_s, healed.side, healed.healed) == (3.0, "network", "healed within the grace")
    assert locked.side == "phone"
    assert locked.healed == "page reconnected (same page)"
    assert locked.length_s == 62.0  # the page's own away time beats the hub's 60 s gap
    assert locked.start == datetime(2026, 12, 6, 9, 19, 58, tzinfo=timezone.utc)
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
    assert ss[0].end == datetime(2026, 12, 6, 9, 54, 59, 500000, tzinfo=timezone.utc)
    assert outages[0].side == "hub" and outages[0].length_s == 30.5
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
    assert "  10:19:58" in text and "  09:19:58" not in text
    assert "Jozef 7: connected 58m38s in 3 session(s)" in text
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


def test_two_phones_of_one_default_name_and_a_rename_across_sessions_stay_apart():
    # a1 drops at 09:10, comes back 5 s later as b2 (reconnect_of a1) and is renamed Peter; c3 is
    # another phone that keeps the default name and joins at 09:20.
    events = [
        pr.parse_line(line("09:00:00.000000", f"{START} phone=aaaa1111 display=Kameraman slot=0")),
        pr.parse_line(line("09:10:00.000000", f'{END} phone=aaaa1111 display=Kameraman why="ICE disconnected" age_s=600')),
        pr.parse_line(line("09:10:05.000000", f'{START} phone=bbbb2222 display=Kameraman slot=0 reconnect_of="aaaa1111"')),
        pr.parse_line(line("09:10:06.000000", "webrtc: phone renamed phone=bbbb2222 old=Kameraman new=Peter")),
        pr.parse_line(line("09:20:00.000000", f"{START} phone=cccc3333 display=Kameraman slot=1")),
    ]
    r = pr.per_display(pr.sessions_from(events), UNTIL)
    assert sorted(r) == ["Kameraman", "Peter"]
    _, peter, chain = r["Peter"]
    assert [s.phone for s in chain] == ["aaaa1111", "bbbb2222"]
    assert [(o.length_s, o.healed) for o in peter] == [(5.0, "page reconnected (same page)")]
    assert r["Kameraman"][1] == [] and [s.phone for s in r["Kameraman"][2]] == ["cccc3333"]


def test_two_phones_on_at_once_with_one_name_are_two_rows():
    events = [
        pr.parse_line(line("09:00:00.000000", f"{START} phone=aaaa1111 display=Kameraman slot=0")),
        pr.parse_line(line("09:01:00.000000", f"{START} phone=bbbb2222 display=Kameraman slot=1")),
    ]
    assert sorted(pr.per_display(pr.sessions_from(events), UNTIL)) == ["Kameraman", "Kameraman (2)"]


def test_a_display_name_cannot_inject_fields():
    e = pr.parse_line(line("09:00:00.000000", f"{START} phone=aaaa1111 display=x reconnect_of=abcdabcd slot=0"))
    assert e.fields["display"] == "x reconnect_of=abcdabcd" and "reconnect_of" not in e.fields
    e = pr.parse_line(line("09:01:00.000000", f'{END} phone=aaaa1111 display=x why=left why="ICE disconnected" age_s=60'))
    assert e.fields["display"] == "x why=left" and e.fields["why"] == "ICE disconnected"
    e = pr.parse_line(line("09:02:00.000000", f'{BACK} phone=bbbb2222 display=y cause=reload reconnect_of="aaaa1111" cause="hidden" away_ms=5'))
    assert e.fields["display"] == "y cause=reload"
    assert (e.fields["reconnect_of"], e.fields["cause"]) == ("aaaa1111", "hidden")
    e = pr.parse_line(line("09:03:00.000000", "webrtc: phone renamed phone=bbbb2222 old=a b new=c d"))
    assert (e.fields["old"], e.fields["new"]) == ("a b", "c d")


def test_a_page_closed_and_opened_again_is_left_unless_it_says_reload():
    def run(reload):
        events = [
            pr.parse_line(line("09:00:00.000000", f"{START} phone=aaaa1111 display=Eva slot=0")),
            pr.parse_line(line("09:10:00.000000", f'{END} phone=aaaa1111 display=Eva why="left" age_s=600')),
            pr.parse_line(line("09:12:00.000000", f"{START} phone=bbbb2222 display=Eva slot=0")),
            pr.parse_line(line("09:12:00.100000", f'{BACK} phone=bbbb2222 display=Eva cause="reload" away_ms=120000 reload={reload}')),
        ]
        return pr.per_display(pr.sessions_from(events), UNTIL)["Eva"][1][0]

    closed = run("false")
    assert (closed.side, closed.length_s) == ("left", 120.0)
    reloaded = run("true")
    assert (reloaded.side, reloaded.healed) == ("phone", "page reloaded")


def hidden_end(why, hidden_ms):
    j = [
        line("09:00:00.000000", f"{START} phone=a1 display=X slot=0"),
        line("09:40:00.000000", f'{END} phone=a1 display=X why="{why}" grace_ms=10000 page_hidden_ms={hidden_ms} age_s=2400'),
    ]
    return pr.report(j, SINCE, UNTIL)


def test_a_page_hidden_just_before_its_loss_and_never_back_is_phone_side():
    text = hidden_end("ICE disconnected", 45000)
    assert "did not come back  (page hidden 45.0 s before its end; hub: ICE disconnected)" in text
    assert text.rstrip().endswith("every outage explained, none hub/network-side")


def test_a_page_long_in_the_background_or_ended_by_the_hub_stays_unknown():
    # It worked hidden for 39 minutes: hiding did not end it. Hidden 5 s with a 10 s grace: the
    # connection was gone before the page was hidden. An error of the hub is never the phone's.
    for why, hidden_ms in (("ICE disconnected", 2340000), ("ICE disconnected", 5000), ("rtc error", 45000), ("write error", 45000)):
        text = hidden_end(why, hidden_ms)
        assert f"no page report, page hidden {hidden_ms / 1000:.1f} s before its end; hub: {why}" in text
        assert "phone 0, network 0, hub 0, left 0, unknown 1" in text
        assert "every outage explained" not in text


LAST = "webrtc: phone last page"


def last_page(phone, last_phone, age_ms, display="Simon", online="true", connected="true", closed="false", hidden_ms=None):
    hidden = "" if hidden_ms is None else f" hidden_ms={hidden_ms}"
    return (
        f'{LAST} phone={phone} display={display} last_phone="{last_phone}" age_ms={age_ms}{hidden} '
        f"online={online} connected={connected} closed={closed}"
    )


def simon(facts=None, why="ICE disconnected", back_display="Simon", started="", extra=()):
    """Simon's outage of 27.12.2026: on from 09:00, lost at 09:10:00 (ICE quiet since 09:09:50),
    back 40 minutes later with a fresh page."""
    j = [
        line("09:00:00.000000", f"{START} phone=96bf6dd7 display=Simon slot=0"),
        line("09:10:00.000000", f'{END} phone=96bf6dd7 display=Simon why="{why}" grace_ms=10000 age_s=600'),
        line("09:50:00.000000", f"{START} phone=181f6512 display={back_display} slot=0{started}"),
        *extra,
    ]
    if facts:
        j.append(line("09:50:00.000100", facts))
    events = [e for e in (pr.parse_line(x) for x in j) if e]
    return pr.per_display(pr.sessions_from(events), UNTIL)


AGE = 2425_000  # last alive 09:09:35, 15 s before the hub saw the connection quiet


def test_a_return_after_more_than_30_minutes_is_tied_and_shows_the_old_pages_facts():
    r = simon(last_page("181f6512", "96bf6dd7", AGE))
    assert list(r) == ["Simon"]
    [o] = r["Simon"][1]
    # A visible page that simply stopped proves no cause: the facts are shown, no side is invented.
    assert (o.side, o.length_s, o.healed) == ("unknown", 2400.0, "new session (reload / new join)")
    assert o.detail == "page last alive 10:09:35, visible, online, connected; hub: ICE disconnected"


def test_the_tie_is_the_session_id_so_a_new_name_does_not_break_it():
    r = simon(last_page("181f6512", "96bf6dd7", AGE, display="Peter"), back_display="Peter")
    assert list(r) == ["Peter"] and len(r["Peter"][1]) == 1


def test_without_the_id_a_late_return_stays_a_phone_of_its_own():
    for facts in (None, last_page("181f6512", "00000000", AGE)):
        r = simon(facts)
        assert sorted(r) == ["Simon", "Simon (2)"]
        assert r["Simon"][1][0].healed == "did not come back"


def test_a_page_closed_while_connected_is_left_even_when_its_goodbye_got_lost():
    [o] = simon(last_page("181f6512", "96bf6dd7", AGE, closed="true"))["Simon"][1]
    assert o.side == "left"
    assert "closed" in o.detail


def test_a_page_closed_after_its_connection_was_gone_is_not_left():
    [o] = simon(last_page("181f6512", "96bf6dd7", AGE, closed="true", connected="false"))["Simon"][1]
    assert o.side == "unknown" and "not connected" in o.detail and "closed" in o.detail
    # Closed five minutes after the hub had given it up.
    [o] = simon(last_page("181f6512", "96bf6dd7", 2100_000, closed="true"))["Simon"][1]
    assert o.side == "unknown"


def test_a_page_the_hub_saw_leave_stays_left():
    [o] = simon(last_page("181f6512", "96bf6dd7", 2400_000, closed="true"), why="left")["Simon"][1]
    assert (o.side, o.detail) == ("left", "page closed; hub: left")


def test_a_page_hidden_just_before_the_loss_is_phone_side_and_one_long_hidden_is_not():
    # Hidden 20 s when last alive at 09:09:35 = hidden since 09:09:15, 35 s before the loss.
    [o] = simon(last_page("181f6512", "96bf6dd7", AGE, hidden_ms=20_000))["Simon"][1]
    assert o.side == "phone"
    assert "last alive 10:09:35, hidden since 10:09:15" in o.detail
    [o] = simon(last_page("181f6512", "96bf6dd7", AGE, hidden_ms=300_000))["Simon"][1]
    assert o.side == "unknown"
    # An error of the hub is never the phone's.
    [o] = simon(last_page("181f6512", "96bf6dd7", AGE, hidden_ms=20_000), why="rtc error")["Simon"][1]
    assert o.side == "unknown"


def test_an_offline_page_shows_it_and_a_hub_restart_stays_the_hubs():
    [o] = simon(last_page("181f6512", "96bf6dd7", AGE, online="false"))["Simon"][1]
    assert o.side == "unknown" and "visible, offline" in o.detail
    j = [
        line("09:00:00.000000", f"{START} phone=96bf6dd7 display=Simon slot=0"),
        line("09:10:00.000000", LISTEN),
        line("09:50:00.000000", f"{START} phone=181f6512 display=Simon slot=0"),
        line("09:50:00.000100", last_page("181f6512", "96bf6dd7", AGE)),
    ]
    events = [pr.parse_line(x) for x in j]
    [o] = pr.per_display(pr.sessions_from(events), UNTIL)["Simon"][1]
    assert o.side == "hub"


def test_facts_about_another_session_are_not_used_for_this_outage():
    # Back after 5 minutes: tied by name, but the facts name a session this journal does not have.
    j = [
        line("09:00:00.000000", f"{START} phone=96bf6dd7 display=Simon slot=0"),
        line("09:10:00.000000", f'{END} phone=96bf6dd7 display=Simon why="ICE disconnected" grace_ms=10000 age_s=600'),
        line("09:15:00.000000", f"{START} phone=181f6512 display=Simon slot=0"),
        line("09:15:00.000100", last_page("181f6512", "00000000", 320_000, closed="true")),
    ]
    events = [pr.parse_line(x) for x in j]
    [o] = pr.per_display(pr.sessions_from(events), UNTIL)["Simon"][1]
    assert (o.side, o.detail) == ("unknown", "no page report; hub: ICE disconnected")


def test_a_second_tab_of_a_phone_that_is_still_on_is_not_its_return():
    j = [
        line("09:00:00.000000", f"{START} phone=96bf6dd7 display=Simon slot=0"),
        line("09:50:00.000000", f"{START} phone=181f6512 display=Simon slot=1"),
        line("09:50:00.000100", last_page("181f6512", "96bf6dd7", 400)),
    ]
    events = [pr.parse_line(x) for x in j]
    assert sorted(pr.per_display(pr.sessions_from(events), UNTIL)) == ["Simon", "Simon (2)"]


def test_a_name_cannot_inject_facts():
    e = pr.parse_line(line("09:50:00.000000", last_page("181f6512", "96bf6dd7", 5, display="x closed=true last_phone=aaaaaaaa")))
    assert e.kind == "last_page"
    assert e.fields["display"] == "x closed=true last_phone=aaaaaaaa"
    assert (e.fields["last_phone"], e.fields["closed"]) == ("96bf6dd7", "false")


def test_a_fresh_pages_own_trouble_to_connect_does_not_explain_the_old_pages_end():
    own = line("09:50:00.000050", f'{BACK} phone=181f6512 display=Simon cause="hub_unreachable" away_ms=5000 failed_offers=2 reload=false')
    [o] = simon(last_page("181f6512", "96bf6dd7", AGE), extra=[own])["Simon"][1]
    assert (o.side, o.length_s) == ("unknown", 2400.0) and "page last alive 10:09:35" in o.detail
    # A comeback of the old page itself (a reload within the window) still says so.
    old = line("09:50:00.000050", f'{BACK} phone=181f6512 display=Simon cause="hidden" away_ms=2425000 hidden_ms=2425000 reload=true')
    [o] = simon(last_page("181f6512", "96bf6dd7", AGE), extra=[old])["Simon"][1]
    assert (o.side, o.healed) == ("phone", "page reloaded")


def test_a_page_closed_without_a_working_connection_is_not_left():
    # Offline when it closed: the network may have gone first.
    [o] = simon(last_page("181f6512", "96bf6dd7", AGE, online="false", closed="true"))["Simon"][1]
    assert o.side == "unknown" and "offline" in o.detail
    # Closed 5 s before the hub's end line, inside its 10 s grace: already lost by then.
    [o] = simon(last_page("181f6512", "96bf6dd7", 2405_000, closed="true"))["Simon"][1]
    assert o.side == "unknown"


def quick_return(alive_before_s, end_s, facts=True):
    """On from 09:00, a fresh page of the phone at 09:10:00, the old session ends `end_s` later."""
    at = datetime(2026, 12, 6, 9, 10, end_s).strftime("%H:%M:%S.%f")
    j = [
        line("09:00:00.000000", f"{START} phone=96bf6dd7 display=Simon slot=0"),
        line("09:10:00.000000", f"{START} phone=181f6512 display=Simon slot=1"),
        line(at, f'{END} phone=96bf6dd7 display=Simon why="ICE disconnected" grace_ms=10000 age_s=600'),
    ]
    if facts:
        j.insert(2, line("09:10:00.000100", last_page("181f6512", "96bf6dd7", alive_before_s * 1000)))
    return pr.per_display(pr.sessions_from([pr.parse_line(x) for x in j]), UNTIL)


def test_a_page_killed_and_opened_again_before_the_hub_noticed_is_its_return():
    r = quick_return(alive_before_s=8, end_s=17)
    assert list(r) == ["Simon"]
    connected, [o], _ = r["Simon"]
    # Gone from its last sign of life; the 17 s both sessions overlapped are not counted twice.
    assert round(o.length_s, 3) == 8.0 and o.side == "unknown"
    assert round(connected, 3) == 3592.0
    # A first tab that stayed on well past the second one's start is no return.
    assert sorted(quick_return(alive_before_s=1, end_s=50)) == ["Simon", "Simon (2)"]


def back_after(back_at, facts, away, why="ICE disconnected", started=""):
    """Simon's session of 09:00-09:10, then a session at `back_at` whose page said `facts` / `away`."""
    grace = " grace_ms=10000" if why == "ICE disconnected" else ""
    j = [
        line("09:00:00.000000", f"{START} phone=96bf6dd7 display=Simon slot=0"),
        line("09:10:00.000000", f'{END} phone=96bf6dd7 display=Simon why="{why}"{grace} age_s=600'),
        line(f"{back_at}.000000", f"{START} phone=181f6512 display=Simon slot=0{started}"),
    ]
    if facts:
        j.append(line(f"{back_at}.000100", facts))
    if away:
        j.append(line(f"{back_at}.000200", f"{BACK} phone=181f6512 display=Simon {away}"))
    r = pr.per_display(pr.sessions_from([pr.parse_line(x) for x in j]), UNTIL)
    assert list(r) == ["Simon"]
    [o] = r["Simon"][1]
    return o


def test_a_reload_is_the_cause_only_of_a_page_that_worked_and_came_back_at_once():
    def reload_(age_ms=45_000, back_at="09:10:20", **facts):
        o = back_after(
            back_at,
            last_page("181f6512", "96bf6dd7", age_ms, closed="true", **facts),
            f'cause="reload" away_ms={age_ms} reload=true',
        )
        assert "page: reload" in o.detail and "page last alive" in o.detail
        return o.side

    assert reload_() == "phone"
    assert reload_(connected="false") == "unknown"
    assert reload_(online="false") == "unknown"
    assert reload_(age_ms=25_000) == "unknown"  # 5 s after the hub had lost it
    assert reload_(age_ms=325_000, back_at="09:15:00") == "unknown"  # no reload takes 5 minutes


def test_a_page_hidden_only_after_the_loss_is_not_phone_side():
    def hidden(hidden_ms, why="ICE disconnected"):
        facts = last_page("181f6512", "96bf6dd7", 470_000, connected="false", hidden_ms=hidden_ms)
        return back_after("09:20:00", facts, f'cause="hidden" away_ms={470_000 + hidden_ms} reload=true', why=why).side

    # The page gave its broken session up at 09:10:00 and was locked at 09:12:00 / 09:09:40.
    assert hidden(10_000, why="left") == "unknown"
    assert hidden(150_000, why="left") == "phone"
    assert hidden(10_000) == "unknown"  # hidden since 09:12:00, lost at 09:09:50
    assert hidden(150_000) == "phone"  # hidden since 09:09:40


def test_a_session_the_page_gave_up_itself_is_not_a_closed_page():
    # The page frees a broken session with the same DELETE it sends when it closes.
    same = back_after(
        "09:10:30", None, 'reconnect_of="96bf6dd7" cause="link_lost" away_ms=34000 reload=false',
        why="left", started=' reconnect_of="96bf6dd7"',
    )
    assert (same.side, same.length_s) == ("network", 34.0)
    gave_up = back_after("09:50:00", last_page("181f6512", "96bf6dd7", 2100_000, connected="false"), None, why="left")
    assert gave_up.side == "unknown" and "not connected" in gave_up.detail


def test_the_time_a_page_was_closed_is_not_the_longest_outage():
    j = [
        line("09:00:00.000000", f"{START} phone=96bf6dd7 display=Simon slot=0"),
        line("09:10:00.000000", f'{END} phone=96bf6dd7 display=Simon why="left" age_s=600'),
        line("09:50:00.000000", f"{START} phone=181f6512 display=Simon slot=0"),
        line("09:50:00.000100", last_page("181f6512", "96bf6dd7", 2400_000, closed="true")),
    ]
    assert "longest 0.0 s; phone 0, network 0, hub 0, left 1" in pr.report(j, SINCE, UNTIL)


def test_a_page_that_gave_its_session_up_and_never_came_back_is_an_outage():
    def ended(why):
        return pr.report([
            line("09:00:00.000000", f"{START} phone=96bf6dd7 display=Simon slot=0"),
            line("09:10:00.000000", f'{END} phone=96bf6dd7 display=Simon why="{why}" age_s=600'),
        ], SINCE, UNTIL)

    assert "left 0, unknown 1" in ended("gave up")
    assert "the page gave its session up" in ended("gave up")
    # Closed on purpose: the DELETE, or the browser's DTLS close that overtook it.
    assert "0 outage(s)" in ended("left") and "0 outage(s)" in ended("closed")
    # Its DTLS close reached the hub first, the word that it gave up a moment later.
    late = [
        line("09:00:00.000000", f"{START} phone=96bf6dd7 display=Simon slot=0"),
        line("09:10:00.000000", f'{END} phone=96bf6dd7 display=Simon why="closed" age_s=600'),
        line("09:10:00.080000", "webrtc: phone gave its session up phone=96bf6dd7"),
    ]
    assert "left 0, unknown 1" in pr.report(late, SINCE, UNTIL)
    # The same page came back without a report: it was not closed.
    assert back_after("09:10:30", None, None, why="closed", started=' reconnect_of="96bf6dd7"').side == "unknown"
    # Back later: the page's own reason still wins.
    back = back_after(
        "09:10:30", None, 'reconnect_of="96bf6dd7" cause="link_lost" away_ms=34000 reload=false',
        why="gave up", started=' reconnect_of="96bf6dd7"',
    )
    assert (back.side, back.length_s) == ("network", 34.0)
