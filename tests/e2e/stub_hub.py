#!/usr/bin/env python3
"""Stub intercom hub for the phone-PWA Playwright E2E (issue 1345, the 25.9.2026 phone UX rework).

Serves the REAL embedded client exactly the way the hub does: since intercom#48 phase B the page is
the Leptos UI Trunk built into `ui/dist` (`cd ui && trunk build --release`; CI hands the rust job's
build to this job), its shell at `/` filled like `hub/src/ui_assets.rs` `ui_shell("phone")` (the
phone's head `ui/head/phone.html`, `data-page="phone"`, the version), every dist file at its route;
the PWA's own files (manifest, worker, icons, favicon) from `web/`. Plus stub answers for the hub
API the page reads:

- `/api/version` -> {"version": "<--version>"}
- `/api/state`   -> a minimal hub state with two participants
- `/api/ice`     -> the hub's TURN servers (issue 1453), by the mode `/__test/ice/<mode>` sets:
  `off` (the default, like a box without a TURN key: 200 turn=off, empty list), `on` (200 turn=on
  with a stun + a turn url on an unused loopback port), `hang` (answers only after
  `ICE_HANG_S`, longer than the page's fetch bound) and `garbage` (200 with a non-JSON body).

No WebRTC leg: the page's offer never reaches this stub (the specs on it hold it in the page,
quiet-phone.js); the audio runs against the REAL hub in the `webrtc` project (intercom#42; the
Janus double and the vendored janus.js this stub served went with Janus in 1.9.43).

Standard library only. `--port` picks the port; `/__health` is the Playwright readiness URL.
"""
import argparse
import json
import os
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
WEB = os.path.normpath(os.path.join(HERE, "..", "..", "web"))
UI = os.path.normpath(os.path.join(HERE, "..", "..", "ui"))
DIST = os.path.join(UI, "dist")
# The dist files' types (hub/build_ui.rs `content_type`).
DIST_TYPES = {
    ".js": "text/javascript; charset=utf-8",
    ".wasm": "application/wasm",
    ".css": "text/css; charset=utf-8",
}

STATIC = {
    "/manifest.webmanifest": ("manifest.webmanifest", "application/manifest+json"),
    "/sw.js": ("sw.js", "text/javascript; charset=utf-8"),
    "/icon-192.png": ("icon-192.png", "image/png"),
    "/icon-512.png": ("icon-512.png", "image/png"),
    "/favicon.svg": ("favicon.svg", "image/svg+xml"),
}


ICE_HANG_S = 12
ICE_MODES = ("off", "on", "hang", "garbage")
# The `on` answer: an unused loopback port, so Chromium's TURN allocation fails fast and offline.
ICE_ON = {
    "turn": "on",
    "iceServers": [{
        "urls": ["stun:127.0.0.1:3479", "turn:127.0.0.1:3479?transport=udp"],
        "username": "stub-user",
        "credential": "stub-credential",
    }],
}


def phone_shell(version):
    """The Leptos shell for the phone page, as `ui_assets::ui_shell("phone")` fills it."""
    with open(os.path.join(DIST, "index.html"), encoding="utf-8") as f:
        shell = f.read()
    with open(os.path.join(UI, "head", "phone.html"), encoding="utf-8") as f:
        head = f.read().rstrip()
    return (
        shell.replace("<!--{{HEAD}}-->", head)
        .replace("{{PAGE}}", "phone")
        .replace("{{VERSION}}", version)
    )


def dist_file(path):
    """A file of ui/dist at its route (`/intercom-ui.js`), or None."""
    name = path.lstrip("/")
    ext = os.path.splitext(name)[1]
    if "/" in name or name == "index.html" or ext not in DIST_TYPES:
        return None
    full = os.path.join(DIST, name)
    if not os.path.isfile(full):
        return None
    with open(full, "rb") as f:
        return DIST_TYPES[ext], f.read()


def make_handler(version):
    if not os.path.isfile(os.path.join(DIST, "index.html")):
        raise SystemExit("stub_hub: %s is missing: cd ui && trunk build --release" % DIST)
    serve = {"ice": "off", "ice_hits": 0}

    class Handler(BaseHTTPRequestHandler):
        # HTTP/1.1 like the hub (axum): every fixed response carries Content-Length.
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt, *args):  # keep the Playwright output clean
            pass

        def _send(self, code, ctype, body):
            self.send_response(code)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            if self.path == "/sw.js":
                self.send_header("Service-Worker-Allowed", "/")
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self):
            self.rfile.read(int(self.headers.get("Content-Length") or 0))
            if self.path == "/api/phone/access":  # intercom#115: this stub lets every phone in
                return self._send(200, "application/json", b'{"state": "approved"}')
            return self._send(404, "text/plain", b"not found")

        def do_GET(self):
            path = self.path.split("?", 1)[0]
            if path == "/__health":
                return self._send(200, "text/plain", b"ok")
            if path.startswith("/__test/ice/") and path.rsplit("/", 1)[1] in ICE_MODES:
                serve["ice"] = path.rsplit("/", 1)[1]
                serve["ice_hits"] = 0
                return self._send(200, "text/plain", b"ok")
            if path == "/__test/ice-hits":
                return self._send(200, "application/json", json.dumps(serve["ice_hits"]).encode())
            if path == "/api/ice":
                serve["ice_hits"] += 1
                mode = serve["ice"]
                if mode == "on":
                    return self._send(200, "application/json", json.dumps(ICE_ON).encode())
                if mode == "garbage":
                    return self._send(200, "application/json", b"<html>not json")
                if mode == "hang":
                    time.sleep(ICE_HANG_S)
                off = {"turn": "off", "reason": "no TURN key file at /etc/intercom-hub/turn.toml", "iceServers": []}
                try:
                    return self._send(200, "application/json", json.dumps(off).encode())
                except OSError:
                    self.close_connection = True  # the page gave up waiting (hang mode)
                    return None
            if path == "/":
                html = phone_shell(version)
                return self._send(200, "text/html; charset=utf-8", html.encode("utf-8"))
            if path == "/api/version":
                return self._send(200, "application/json", json.dumps({"version": version}).encode())
            if path == "/api/state":
                state = {"participants": [{"name": "cam1"}, {"name": "phones"}]}
                return self._send(200, "application/json", json.dumps(state).encode())
            found = dist_file(path)
            if found:
                return self._send(200, found[0], found[1])
            if path in STATIC:
                name, ctype = STATIC[path]
                with open(os.path.join(WEB, name), "rb") as f:
                    return self._send(200, ctype, f.read())
            return self._send(404, "text/plain", b"not found")

    return Handler


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--port", type=int, default=8792)
    ap.add_argument("--bind", default="127.0.0.1")
    ap.add_argument("--version", default="1.7.0-dev.999")
    args = ap.parse_args()
    server = ThreadingHTTPServer((args.bind, args.port), make_handler(args.version))
    server.serve_forever()


if __name__ == "__main__":
    main()
