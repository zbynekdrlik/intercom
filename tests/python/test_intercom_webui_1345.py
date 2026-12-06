#!/usr/bin/env python3
"""Interkom phone PWA structural tests (issue 1345 M3b; the Leptos page since intercom#48 phase B).

The strih-snv intercom hub serves an installable phone web app (PWA) at `/`. Owner ruling 25.9.2026
(the phone UX rework): opening the link CONNECTS immediately, receive-only, with the microphone OFF
(no connect button). The page shows three live answers: the connection state, a live level meter of
the incoming audio ("Strihač / réžia") and one huge mic toggle with a live meter of my own mic. The
Interkom picture (MJPEG from the hub) fills the width and a tap makes it fullscreen. Audio is a
native RTCPeerConnection to the hub's own WebRTC leg (intercom#42; the vendored janus.js and the
Janus audiobridge path were removed in 1.9.43).

Since intercom#48 phase B the page is the Leptos UI (`ui/`, page `phone`): the markup is
`ui/src/phone/view.rs`, the behaviour `ui/src/phone/*.rs` + `ui/src/phone_logic.rs`, the stylesheet
`ui/phone.css` (the old `web/style.css`), the head `ui/head/phone.html`; `web/app.js` and
`web/index.html` are gone. The PWA's own files (manifest, worker, icons) stay in `web/`.

These stdlib-only structural tests run in the `python-tests` CI job (no browser, no Rust toolchain).
They pin the PWA CONTRACT so the embedded assets can't silently regress:
 - every asset file exists, the old hand-written page is gone;
 - the manifest is an installable standalone app with 192/512 + maskable icons;
 - the service worker is a pure passthrough (NO Cache Storage API — a cached intercom client is a
   broken one) that leaves the picture stream to the browser;
 - the page has NO connect button, an unmistakable connection state, both live meters, a mic
   <select> (in the settings sheet), a mic toggle that DEFAULTS TO MUTED, the one-time
   "Ťukni pre zvuk" layer (hidden by default) and the <img> that shows the /interkom.mjpeg picture;
 - the page opens its session at boot with the mic OFF (a sendrecv transceiver with no track, no
   getUserMedia), asks for the mic only on the first mic ON, reconnects with backoff, talks to the hub
   over PATH-RELATIVE `/api/phone/...` URLs (never a hard-coded host), and NEVER logs to the console
   (browser-console-zero-errors — failures become visible page state);
 - nothing of the removed Janus path is left;
 - NO `localhost` / `127.0.0.1` appears anywhere in the served assets.

A python static test CANNOT catch a runtime bug — the real browser check is the Playwright specs
`tests/e2e/phone.spec.js` / `webrtc.spec.js` (the REAL hub, Chromium fake media).
Runnable directly (`python3 tests/python/test_intercom_webui_1345.py`) or under pytest.
"""
import glob
import json
import os
import re

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.normpath(os.path.join(HERE, "..", ".."))
WEB = os.path.join(REPO, "web")
UI = os.path.join(REPO, "ui")

VIEW = os.path.join(UI, "src", "phone", "view.rs")
PHONE_DIR = os.path.join(UI, "src", "phone")
LOGIC = os.path.join(UI, "src", "phone_logic.rs")
HEAD = os.path.join(UI, "head", "phone.html")
SHELL = os.path.join(UI, "index.html")
STYLE = os.path.join(UI, "phone.css")
MANIFEST = os.path.join(WEB, "manifest.webmanifest")
SW = os.path.join(WEB, "sw.js")
GEN_ICONS = os.path.join(WEB, "gen-icons.py")
ICON_192 = os.path.join(WEB, "icon-192.png")
ICON_512 = os.path.join(WEB, "icon-512.png")
FAVICON = os.path.join(WEB, "favicon.svg")
JANUS = os.path.join(WEB, "janus.js")  # removed in 1.9.43: must stay gone
VENDORED = os.path.join(WEB, "VENDORED.md")  # it listed janus.js only
OLD_APP_JS = os.path.join(WEB, "app.js")  # ported to ui/ in intercom#48 phase B
OLD_INDEX = os.path.join(WEB, "index.html")
OLD_STYLE = os.path.join(WEB, "style.css")

PNG_MAGIC = b"\x89PNG\r\n\x1a\n"


def _read(p):
    with open(p, encoding="utf-8") as f:
        return f.read()


def _phone_sources():
    """The phone page's Rust (every module) and its plain logic."""
    paths = sorted(glob.glob(os.path.join(PHONE_DIR, "*.rs"))) + [LOGIC]
    return {p: _read(p) for p in paths}


def _code():
    return "\n".join(_phone_sources().values())


def _fn_body(src, name):
    """The body of `fn name(` up to the next `fn ` at the same or a lower indent."""
    m = re.search(r"\n(\s*)(pub(\([a-z]+\))? )?(async )?fn %s\b" % re.escape(name), src)
    assert m, "fn %s exists" % name
    indent = m.group(1).replace("\n", "")
    rest = src[m.end():]
    nxt = re.search(r"\n%s(pub(\([a-z]+\))? )?(async )?fn " % re.escape(indent), rest)
    return rest[: nxt.start()] if nxt else rest


def test_all_assets_exist_and_the_old_page_is_gone():
    for p in (VIEW, LOGIC, HEAD, SHELL, STYLE, MANIFEST, SW, GEN_ICONS, ICON_192, ICON_512, FAVICON):
        assert os.path.isfile(p), "missing PWA asset: %s" % p
    for p in (OLD_APP_JS, OLD_INDEX, OLD_STYLE):
        assert not os.path.exists(p), "%s was ported to the Leptos UI (intercom#48)" % p


def test_icons_are_png_and_favicon_is_svg():
    for p in (ICON_192, ICON_512):
        with open(p, "rb") as f:
            assert f.read(8) == PNG_MAGIC, "%s must be a PNG" % p
    assert "<svg" in _read(FAVICON), "favicon must be an SVG"


def test_manifest_is_installable_standalone():
    m = json.loads(_read(MANIFEST))
    assert m["display"] == "standalone"
    assert m["start_url"] == "/"
    assert m["scope"] == "/"
    assert m.get("name"), "manifest needs a name"
    srcs = [i.get("src") for i in m["icons"]]
    assert "/icon-192.png" in srcs, "192 icon listed"
    assert "/icon-512.png" in srcs, "512 icon listed"
    assert any("maskable" in (i.get("purpose") or "") for i in m["icons"]), (
        "a maskable icon entry is present (install-quality icon on Android/Chrome)"
    )


def test_service_worker_is_passthrough_no_cache():
    sw = _read(SW)
    assert "caches" not in sw, "sw.js must NOT use the Cache Storage API (server-truth intercom)"
    assert "fetch(event.request)" in sw, "sw.js must be a pure network passthrough"


def test_service_worker_leaves_the_picture_stream_to_the_browser_1379():
    # The behavioural guard is the WebKit E2E (tests/e2e/picture-sw.spec.js); this static
    # check also catches a removed path or a removed/moved bypass in a Chromium-only or Python-only
    # run: the fetch listener must return BEFORE its respondWith for the bypassed requests.
    sw = _read(SW)
    assert '"/interkom.mjpeg"' in sw, "sw.js must leave the endless MJPEG stream to the browser"
    assert "Worker version:" in sw, "sw.js carries the version line installed phones update on"
    bypass = sw.find("if (leaveToBrowser(event.request)) return;")
    respond = sw.find("event.respondWith(")
    assert 0 <= bypass < respond, "the fetch listener returns for bypassed requests before respondWith"


def test_head_links_manifest_and_serves_pwa_icons():
    head = _read(HEAD)
    assert 'rel="manifest"' in head and "/manifest.webmanifest" in head
    assert "/icon-192.png" in head
    assert 'name="theme-color"' in head
    assert 'href="/phone.css"' in head, "the phone page links its own stylesheet"
    assert "{{HEAD}}" in _read(SHELL), "the shell carries the head placeholder the hub fills"


def test_view_has_no_connect_button_and_an_unmistakable_connection_state():
    view = _read(VIEW)
    logic = _read(LOGIC)
    # Owner ruling 25.9.2026: opening the link = connected. No connect button at all.
    assert 'data-role="connect"' not in view, "the connect button is gone (auto-join)"
    assert "Pripojiť" not in view, "no 'Pripojiť' label on the page"
    assert 'data-role="conn"' in view, "a data-role=conn connection indicator is present"
    assert "conn: RwSignal::new(Conn::Connecting)" in view, "it starts in the connecting state"
    assert '"Pripájam…"' in logic, "its initial Slovak text is 'Pripájam…'"
    assert 'data-role="chips"' not in view, "no technical status chips on the main screen"


def test_view_has_both_live_meters():
    view = _read(VIEW)
    assert 'data-role="meter-in"' in view, "the incoming-audio meter is present"
    assert '"Strihač / réžia"' in view, "the incoming meter is labelled 'Strihač / réžia'"
    assert 'data-role="meter-mic"' in view, "my own mic meter is present"


def test_view_has_hidden_tap_for_sound_layer_and_name_sheet():
    view = _read(VIEW)
    tap = re.search(r'data-role="tap-for-sound"\s+hidden=move \|\| !ui\.tap_layer\.get\(\)', view)
    assert tap, "the one-time 'Ťukni pre zvuk' layer is present, hidden unless the signal says so"
    assert "tap_layer: RwSignal::new(false)" in view, "it is hidden by default"
    assert '"Ťukni pre zvuk"' in view
    assert 'data-role="name-sheet"' in view, "the one-time name sheet is present"
    assert 'data-role="settings"' in view, "the small settings sheet is present"


def test_view_has_mic_select_and_muted_default_toggle():
    view = _read(VIEW)
    assert 'data-role="mic-select"' in view, "a mic <select> is present"
    assert "<select" in view
    assert 'data-role="mic-toggle"' in view, "a mic toggle is present"
    # The mic toggle DEFAULTS TO MUTED (off): muted unless the state is On.
    assert "mic: RwSignal::new(Mic::Off)" in view, "the mic toggle must default to MUTED"
    assert "data-muted=move || tf(ui.mic.get() != Mic::On)" in view
    assert "aria-pressed=move || tf(ui.mic.get() == Mic::On)" in view


def test_view_has_interkom_mjpeg_picture():
    view = _read(VIEW)
    assert 'id="interkom"' in view, "the Interkom <img> is present"
    assert "/interkom.mjpeg" in _code(), "the picture must target /interkom.mjpeg (M3c contract)"
    assert '.id("remote-audio")' in view and '.attr("playsinline", "")' in view, (
        "a playsinline autoplay <audio> sink"
    )


def test_session_starts_with_the_mic_off():
    code = _code()
    # ONE sendrecv audio transceiver with an EMPTY sender: the phone sends nothing until mic ON.
    assert "RtcRtpTransceiverDirection::Sendrecv" in code
    assert 'add_transceiver_with_str_and_init("audio", &init)' in code, (
        "the session offers one sendrecv audio transceiver"
    )
    boot = _fn_body(_read(os.path.join(PHONE_DIR, "mod.rs")), "boot")
    assert "set_mic_ui(crate::phone_logic::Mic::Off)" in boot, "the mic starts OFF"
    assert "t.set_enabled(false)" in code, "mic OFF silences the track (no renegotiation)"


def test_page_talks_to_the_hub_path_relative():
    code = _code()
    # PATH-RELATIVE: the signalling goes to the page's own origin, never a hard-coded host.
    assert '"/api/phone/offer"' in code, "the offer is POSTed to /api/phone/offer"
    assert '"/api/phone/{}"' in code and '"/api/phone/{}/display"' in code, (
        "rename / leave use /api/phone/<id>"
    )
    assert '"/api/ice"' in code, "the TURN servers come from /api/ice"
    assert not re.search(r"(https?|wss?)://\d+\.\d+\.\d+\.\d+", code), "no hard-coded hub host"


def test_page_never_logs_to_the_console():
    code = _code()
    for banned in ("console::", "console_log", "log!(", "web_sys::console", "println!", "eprintln!"):
        assert banned not in code, "the phone page must never log (%r): failures are page state" % banned
    assert "set_conn(" in code, "the page surfaces the connection state on the page"


def test_no_localhost_in_served_assets():
    for p in (HEAD, SHELL, STYLE, MANIFEST, SW) + tuple(_phone_sources()):
        body = _read(p)
        assert "localhost" not in body, "%s must not reference localhost" % p
        assert "127.0.0.1" not in body, "%s must not reference 127.0.0.1" % p


def test_the_janus_path_is_gone():
    # intercom#42: Janus was removed in 1.9.43; the page only talks to the hub's own WebRTC leg.
    assert not os.path.exists(JANUS), "web/janus.js is removed"
    assert not os.path.exists(VENDORED), "web/VENDORED.md (janus.js only) is removed"
    for p in (HEAD, SHELL):
        assert "janus" not in _read(p).lower(), "%s loads nothing of Janus" % p
    code = _code().lower()
    for gone in ("audiobridge", '"/janus"', "fetchtransport", "fetch_transport"):
        assert gone not in code, "the phone page still has %r" % gone


# --- Phone UX rework (owner ruling 25.9.2026) ---------------------------------------------------
def test_page_auto_joins_receive_only_at_boot():
    boot = _fn_body(_read(os.path.join(PHONE_DIR, "mod.rs")), "boot")
    assert "self.start_session()" in boot, "the page starts its session at boot"
    # The first offer carries no mic: the sender starts empty, so no getUserMedia at load.
    assert "if let Some((track, on)) = self.mic_for_offer()" in _code(), (
        "only an already granted mic goes into the first offer"
    )


def test_page_asks_for_the_mic_only_in_the_mic_path():
    sources = _phone_sources()
    calls = [(p, m.start()) for p, src in sources.items() for m in re.finditer(r'"getUserMedia"', src)]
    calls = [c for c in calls if "has_fn" not in sources[c[0]][c[1] - 40: c[1]]]
    assert len(calls) == 1, "exactly one getUserMedia call site, found %d" % len(calls)
    audio = _read(os.path.join(PHONE_DIR, "audio.rs"))
    assert 'js::call(&media, "getUserMedia"' in _fn_body(audio, "acquire_mic"), (
        "the only getUserMedia call lives in acquire_mic()"
    )
    boot = _fn_body(_read(os.path.join(PHONE_DIR, "mod.rs")), "boot")
    assert "getUserMedia" not in boot and "acquire_mic" not in boot, "boot never asks for the mic"


def test_page_drives_live_level_meters_from_webaudio():
    audio = _read(os.path.join(PHONE_DIR, "audio.rs"))
    assert "create_analyser()" in audio, "the meters use a WebAudio AnalyserNode"
    assert "request_animation_frame(" in audio, "the meters are redrawn live"


def test_page_reconnects_with_backoff_and_shows_it():
    code = _code()
    logic = _read(LOGIC)
    assert "schedule_reconnect(" in code, "a lost session schedules a reconnect"
    assert "Odpojené – skúšam znova" in logic, "the reconnect state is shown in Slovak"
    assert "Pripojené" in logic, "the connected state is shown in Slovak"
    assert re.search(r"RECONNECT_MAX_MS: f64 = 4000\.0", logic), "the backoff has a 4 s cap"


def test_picture_tap_goes_fullscreen_with_a_css_fallback():
    code = _code()
    css = _read(STYLE)
    head = _read(HEAD)
    assert '"requestFullscreen"' in code, "a tap on the picture uses the Fullscreen API"
    assert ".is-max" in css, "a CSS maximised overlay is the fallback (iPhone has no element fullscreen)"
    assert "class:is-max" in _read(VIEW)
    assert "user-scalable=no" not in head and "maximum-scale=1" not in head, "pinch-zoom stays allowed"


def test_page_remembers_the_name_and_keeps_listening_when_the_mic_is_denied():
    code = _code()
    assert '"interkom.display"' in code, "the display name is remembered in localStorage"
    # A denied mic never tears the session down: the page keeps listening and says so.
    assert "set_mic_ui(Mic::Denied)" in code, "a denied mic shows a clear denied state"


if __name__ == "__main__":
    import traceback

    fns = [v for k, v in sorted(globals().items()) if k.startswith("test_") and callable(v)]
    failed = 0
    for fn in fns:
        try:
            fn()
            print("ok   %s" % fn.__name__)
        except Exception:
            failed += 1
            print("FAIL %s" % fn.__name__)
            traceback.print_exc()
    raise SystemExit(1 if failed else 0)
