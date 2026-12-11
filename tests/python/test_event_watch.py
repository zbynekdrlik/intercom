"""The event watcher (owner 22.11.2026): what counts as an anomaly between two hub snapshots."""

import importlib.util
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "event_watch", Path(__file__).resolve().parents[2] / "scripts" / "event_watch.py"
)
ew = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ew)


def snap(**kw):
    base = {"lost_ticks": 0, "participants": [{"name": "cam1", "underruns": 0, "overruns": 0}]}
    base.update(kw)
    return base


def test_a_quiet_hub_is_no_anomaly():
    assert ew.anomalies(snap(), snap()) == []


def test_lost_ticks_and_an_underrun_burst_are_anomalies():
    cur = snap(lost_ticks=3, participants=[{"name": "cam1", "underruns": 50, "overruns": 0}])
    found = ew.anomalies(snap(), cur)
    assert any("lost_ticks" in f for f in found) and any("underruns +50" in f for f in found)


def test_a_few_underruns_are_not():
    cur = snap(participants=[{"name": "cam1", "underruns": 5, "overruns": 0}])
    assert ew.anomalies(snap(), cur) == []


def test_the_webrtc_relay_and_a_phone_ice_failure():
    # (The Janus leg's joined / rejoin_count checks went with Janus in 1.9.43.)
    prev = snap(participants=[{"name": "phones"}],
                webrtc={"turn": {"state": "allocated", "failures": 0}, "phones": []})
    cur = snap(participants=[{"name": "phones"}],
               webrtc={"turn": {"state": "backoff", "failures": 1, "last_error": "x"},
                       "phones": [{"display": "Kamera 2", "ice_state": "failed"}]})
    found = " | ".join(ew.anomalies(prev, cur))
    for want in ("allocated -> backoff", "failures 0 -> 1", "Kamera 2 ice failed"):
        assert want in found


def test_the_fetch_names_its_own_user_agent(monkeypatch):
    # Cloudflare 403s urllib's default User-Agent: every poll then looked like a dead hub.
    seen = {}

    class Resp:
        def __enter__(self):
            return self

        def __exit__(self, *a):
            return False

        def read(self):
            return b'{"lost_ticks": 0}'

    def fake_urlopen(req, timeout):
        seen["ua"] = req.get_header("User-agent")
        return Resp()

    monkeypatch.setattr(ew.urllib.request, "urlopen", fake_urlopen)
    assert ew.fetch("https://x") == {"lost_ticks": 0}
    assert seen["ua"] and "Python-urllib" not in seen["ua"]


def status(*links):
    return {"links": [{"id": i, "problems": p} for i, p in links]}


def test_a_camera_whose_headset_turns_red_is_an_anomaly_53():
    red = "headset silent while fed: the box played silence for 16 s while the hub sent it audio"
    prev = snap(_status=status(("cam5", []), ("cam2", ["no audio from cam2 for 9 s"])))
    cur = snap(_status=status(("cam5", [red]), ("cam2", ["no audio from cam2 for 9 s"])))
    found = ew.anomalies(prev, cur)
    assert found == [f"cam5 {red}"]
    # Still red at the next poll: no new anomaly; a hub without /api/status: none.
    assert ew.anomalies(cur, cur) == []
    assert ew.anomalies(snap(), snap(_status=None)) == []
    # Stopped reports warn no link: the detail names them, the watch still sees them.
    quiet = {"links": [{"id": "cam3", "problems": [], "detail": "10.77.9.63 rx 0/s · headset ok"}]}
    stopped = {"links": [{"id": "cam3", "problems": [],
                          "detail": "10.77.9.63 rx 0/s · headset reports_stopped"}]}
    assert ew.anomalies(snap(_status=quiet), snap(_status=stopped)) == ["cam3 headset reports stopped"]
    assert ew.anomalies(snap(_status=stopped), snap(_status=stopped)) == []
