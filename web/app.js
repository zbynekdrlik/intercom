"use strict";
// Interkom phone PWA (issue 1345) — the phone UX rework (owner ruling 25.9.2026).
//
// Opening the link CONNECTS immediately: the page joins the Janus audiobridge room receive-only
// with the microphone OFF. There is no connect button. The screen answers three questions with
// LIVE data, never a static label:
//   1. Am I connected?          -> the connection bar (Pripojené / Pripájam… / Odpojené – skúšam
//                                  znova), with auto-reconnect and a capped backoff;
//   2. Does the cutter's voice arrive?  -> a WebAudio AnalyserNode meter on the received room audio;
//   3. Do they hear me?          -> one huge mic toggle with a live meter of my own mic.
// The mic permission is asked only on the FIRST mic ON; the session is then re-negotiated with
// send. The picture fills the width and a tap toggles fullscreen. The name is asked once and
// remembered; the mic device lives in a small settings sheet.
//
// Design: issue 1345 comment "Design (main, 25.9.2026) — redesign the phone interkom UX".
// This file NEVER logs to the console: every failure becomes visible page state
// (browser-console-zero-errors). The codec is whatever Janus negotiates — nothing here assumes one.
//
// intercom#42 (owner decision B, 20.11.2026): the transport seam. Before every session the page
// reads `GET /api/phone`: `{"transport":"janus"}` (or no answer) = the Janus audiobridge session
// below, exactly as before; `{"transport":"webrtc"}` = the hub ITSELF is the WebRTC endpoint, and
// the page uses a native RTCPeerConnection (no janus.js): ONE sendrecv offer with an empty audio
// sender, sent after ICE gathering (3 s at most) as `POST /api/phone/offer`; mic ON =
// `replaceTrack`, OFF = `track.enabled = false`, never a renegotiation; the name goes to
// `POST /api/phone/<id>/display`; leaving is `DELETE /api/phone/<id>`. The UX, the reconnect
// backoff, the generation counter and the media watchdog are shared by both transports.

// ---- Config (all overridable for a dev host via the query string) ------------------------
const ROOM = numParam("room", 1000); // the Janus audiobridge room the intercom mixes into.
const HUB_POLL_MS = 3000; // /api/state poll (picture availability + the settings info lines).
const PICTURE_RETRY_MS = 5000; // retry the MJPEG picture while the hub is up but the picture is not.
// iPhone native player (issue 1379): how often the picture is mirrored into its video — slow while
// idle (only keeps the video primed for the tap), full rate while the native player shows it.
const NATIVE_IDLE_MS = 500;
const NATIVE_LIVE_MS = 40;
const RECONNECT_BASE_MS = 1000; // first retry delay; doubles per failed attempt …
// … up to this cap. issue 36: 4 s, not 15 s — the measured outages (19.11.2026) lasted 9-17 s, and a
// 15 s step kept the phone silent long after the network was back.
const RECONNECT_MAX_MS = 4000;
const CONNECT_TIMEOUT_MS = 15000; // a session that never gets media up is rebuilt.
const ICE_GRACE_MS = 5000; // a "disconnected" ICE state gets this long to recover by itself.
const ANSWER_TIMEOUT_MS = 10000; // an offer Janus has not answered by then rebuilds the session.
// issue 36: the room audio is checked every MEDIA_CHECK_MS; no new inbound packet for MEDIA_STALL_MS
// while "connected" rebuilds the session. A tunnel that stalls without closing the socket gives no
// WebSocket or ICE event for a long time, and Janus's audiobridge sends 50 packets/s, silence too.
const MEDIA_CHECK_MS = 1000;
const MEDIA_STALL_MS = 4000;
// intercom#36, the event of 22.11.2026: an iPhone locked or switched away is dropped by the hub
// after 15 s, yet back on the page WebKit still says "connected" for ~30 s, and a browser without an
// inbound audio stats entry leaves the watchdog blind. So after the page was away (hidden) or
// frozen (a gap in its own timer ticks) for RESUME_CHECK_MS, the audio is checked AT ONCE: no new
// packet within RESUME_PROBE_MS (or no way to tell) rebuilds the session.
const RESUME_CHECK_MS = 5000;
const RESUME_PROBE_MS = 1200;
// issue 1453: the hub's TURN servers are fetched before each session; a slow hub never holds the
// join longer than this (then the session starts with janus.js's default ICE servers). Longer than
// the hub's own 5 s bound on a Cloudflare mint (hub/src/turn.rs TURN_MINT_TIMEOUT), so a
// page that meets a cold cache still gets the relay.
const ICE_FETCH_TIMEOUT_MS = 6000;
// intercom#42: the native session posts its offer once ICE gathering completed, or after this long
// with whatever candidates it has (a phone that cannot reach a STUN/TURN server still connects on
// the LAN).
const ICE_GATHER_MAX_MS = 3000;
// The transport answer is a tiny local read; a slow hub never holds the session longer than this.
const TRANSPORT_FETCH_TIMEOUT_MS = 3000;
const METER_FLOOR_DB = -60; // the meters' left edge.
const VOICE_DB = -45; // above this the meter counts as "voice present".
const VOICE_HOLD_MS = 600; // keep "hovorí" this long after the level drops.
const METER_RELEASE_DB_PER_S = 30; // fall-back speed of the displayed level.
const NAME_KEY = "interkom.display";
const MIC_KEY = "interkom.micDevice";

function qs(name) {
  return new URLSearchParams(location.search).get(name);
}
function numParam(name, fallback) {
  const v = qs(name);
  const n = v == null ? NaN : Number(v);
  return Number.isFinite(n) ? n : fallback;
}

// The Janus WebSocket endpoint. PATH-RELATIVE by default: the TLS front proxies `/janus` on the
// SAME host to the Janus WS, so a phone never needs to know Janus's port. `?janus=<url>` overrides
// it for a dev host.
function janusWsUrl() {
  const override = qs("janus");
  if (override) return override;
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  return `${proto}//${location.host}/janus`;
}

// The ICE servers the hub minted (issue 1453: Cloudflare TURN, so a phone on mobile data gets a
// media relay). `/api/ice` always answers 200; `turn` other than "on", an empty list, a non-200, a
// network error or a timeout all mean "no TURN": resolve null and the session uses janus.js's own
// default. Never rejects, never logs. An EMPTY list must never reach janus.js: it reads
// `iceServers || default`, and [] would drop even the default STUN server.
function usableIceServers(body) {
  if (!body || body.turn !== "on" || !Array.isArray(body.iceServers)) return null;
  const servers = body.iceServers.filter((s) => s && (typeof s.urls === "string" || Array.isArray(s.urls)));
  return servers.length > 0 ? servers : null;
}
async function fetchIceServers() {
  const ctl = typeof AbortController === "function" ? new AbortController() : null;
  const timer = ctl ? setTimeout(() => ctl.abort(), ICE_FETCH_TIMEOUT_MS) : null;
  try {
    const r = await fetch("/api/ice", { cache: "no-store", signal: ctl ? ctl.signal : undefined });
    if (!r.ok) return null;
    return usableIceServers(await r.json());
  } catch (e) {
    return null; // hub down, aborted, or not JSON: the default ICE servers.
  } finally {
    if (timer) clearTimeout(timer);
  }
}

// The phones' transport (intercom#42): "janus" (the audiobridge, the default and the answer of a
// hub without the in-hub leg) or "webrtc" (the hub itself). Read before every session; a failed
// read keeps the last known one. Never rejects, never logs.
let transport = "janus";
async function fetchTransport() {
  const ctl = typeof AbortController === "function" ? new AbortController() : null;
  const timer = ctl ? setTimeout(() => ctl.abort(), TRANSPORT_FETCH_TIMEOUT_MS) : null;
  try {
    const r = await fetch("/api/phone", { cache: "no-store", signal: ctl ? ctl.signal : undefined });
    if (r.ok) {
      const body = await r.json();
      if (body && (body.transport === "webrtc" || body.transport === "janus")) transport = body.transport;
    }
  } catch (e) {
    // hub down or not JSON: keep the last known transport.
  } finally {
    if (timer) clearTimeout(timer);
  }
  return transport;
}

// ---- DOM handles -------------------------------------------------------------------------
const el = (sel) => document.querySelector(sel);
const role = (r) => el(`[data-role="${r}"]`);
const connEl = role("conn");
const connText = role("conn-text");
const connDetail = role("conn-detail");
const pictureWrap = role("picture-wrap");
const pictureImg = role("picture");
const picturePlaceholder = role("picture-placeholder");
const pictureNative = role("picture-native");
const meterInEl = role("meter-in");
const meterInState = role("meter-in-state");
const incomingCard = meterInEl.closest(".incoming");
const micToggle = role("mic-toggle");
const micLabel = role("mic-label");
const micHint = role("mic-hint");
const meterMicEl = role("meter-mic");
const nameValue = role("name-value");
const nameShow = role("name-show");
const nameSheet = role("name-sheet");
const nameForm = role("name-form");
const nameInput = role("name");
const settingsSheet = role("settings");
const settingsOpen = role("settings-open");
const settingsClose = role("settings-close");
const nameChange = role("name-change");
const micSelect = role("mic-select");
const infoHub = role("info-hub");
const infoRoom = role("info-room");
const tapLayer = role("tap-for-sound");
const lostLayer = role("conn-lost");
const remoteAudio = role("remote-audio");
const versionEl = role("version");

// ---- Per-device storage (a convenience: private mode just forgets) ------------------------
function load(key) {
  try {
    return localStorage.getItem(key) || "";
  } catch (e) {
    return "";
  }
}
function store(key, value) {
  try {
    localStorage.setItem(key, value);
  } catch (e) {
    // localStorage unavailable (private mode) — the value just won't persist on this device.
  }
}

// ---- 1. The connection indicator ---------------------------------------------------------
const CONN_TEXT = {
  connecting: "Pripájam…",
  connected: "Pripojené",
  reconnecting: "Odpojené – skúšam znova",
};
function setConn(state, detail) {
  const was = connEl.dataset.state;
  connEl.dataset.state = state;
  connText.textContent = CONN_TEXT[state];
  connDetail.textContent = detail || "";
  renderMicHint();
  onConnChange(was, state);
}

// ---- intercom#36 (owner 6.12.2026): keep the phone awake, say "playing", warn on a loss --------
// A cameraman must know at once that the intercom is gone. While the page runs: a connected session
// holds a screen wake lock (the phone never auto-locks and iOS never suspends the page for it), the
// Media Session says the intercom is playing media, and losing a session that WAS connected plays
// a loud two-tone alarm and shows a full-screen red "Odpojené" layer until it is back.
let wakeLock = null;
let wakeLockPending = false;
let lostLayerTimer = null;
// Longer than the ICE grace (ICE_GRACE_MS, 5 s) plus a normal native rebuild (transport, ICE
// gathering up to 3 s with the TURN servers, the offer, ICE + DTLS): a loss the page heals by itself
// in that time never flashes red or sounds; only one that lasts does (review of PR #61).
const LOST_LAYER_DELAY_MS = 8000;
function wantWakeLock() {
  return connEl.dataset.state === "connected" && document.visibilityState === "visible";
}
function acquireWakeLock() {
  if (wakeLock || wakeLockPending || !wantWakeLock()) return;
  if (!navigator.wakeLock || typeof navigator.wakeLock.request !== "function") return;
  wakeLockPending = true;
  navigator.wakeLock
    .request("screen")
    .then((lock) => {
      wakeLockPending = false;
      if (!wantWakeLock()) {
        // the session dropped (or the page went away) while the request was out
        lock.release().catch(() => {});
        return;
      }
      wakeLock = lock;
      document.body.dataset.wakeLock = "on";
      lock.addEventListener("release", () => {
        // the browser releases it when the page is hidden; a return asks again
        if (wakeLock === lock) wakeLock = null;
        document.body.dataset.wakeLock = "off";
      });
    })
    .catch(() => {
      // refused (battery saver, no permission): the page keeps working, just not awake
      wakeLockPending = false;
      document.body.dataset.wakeLock = "refused";
    });
}
function releaseWakeLock() {
  const lock = wakeLock;
  wakeLock = null;
  if (lock) lock.release().catch(() => {});
  document.body.dataset.wakeLock = "off";
}
let mediaSessionWired = false;
function setMediaSession(playing) {
  const ms = navigator.mediaSession;
  if (!ms) return;
  try {
    if (playing && typeof window.MediaMetadata === "function") {
      // set on every connect, so a rename reaches the lock screen too
      ms.metadata = new window.MediaMetadata({ title: "Interkom", artist: displayName() || "Kameraman" });
    }
    if (!mediaSessionWired && typeof ms.setActionHandler === "function") {
      mediaSessionWired = true;
      // The lock screen's pause would silence the intercom while the session still looks fine:
      // pause and stop just keep playing.
      for (const action of ["pause", "stop"]) {
        try {
          ms.setActionHandler(action, () => {
            if (remoteAudio.srcObject) playRemote();
          });
        } catch (e) {
          // an action this browser does not know
        }
      }
    }
    ms.playbackState = playing ? "playing" : "paused";
  } catch (e) {
    // an old browser without a writable Media Session: nothing to tell
  }
  document.body.dataset.mediaSession = playing ? "playing" : "paused";
}
function playLostAlarm() {
  const ctx = audioCtx;
  if (!ctx || ctx.state !== "running") return;
  const now = ctx.currentTime;
  [
    [880, 0],
    [660, 0.22],
    [880, 0.44],
    [660, 0.66],
  ].forEach(([freq, at]) => {
    const osc = ctx.createOscillator();
    const gain = ctx.createGain();
    osc.frequency.value = freq;
    gain.gain.setValueAtTime(0, now + at);
    gain.gain.linearRampToValueAtTime(0.5, now + at + 0.01);
    gain.gain.setValueAtTime(0.5, now + at + 0.17);
    gain.gain.linearRampToValueAtTime(0, now + at + 0.2);
    osc.connect(gain).connect(ctx.destination);
    osc.start(now + at);
    osc.stop(now + at + 0.21);
  });
  document.body.dataset.lostAlarms = String(Number(document.body.dataset.lostAlarms || 0) + 1);
}
function onConnChange(was, state) {
  if (state === "connected") {
    clearTimeout(lostLayerTimer);
    lostLayerTimer = null;
    lostLayer.hidden = true;
    acquireWakeLock();
    setMediaSession(true);
    return;
  }
  setMediaSession(false);
  releaseWakeLock(); // held only while connected: a dead page never keeps the phone awake
  if (was === "connected" && !lostLayerTimer) {
    lostLayerTimer = setTimeout(() => {
      lostLayerTimer = null;
      if (connEl.dataset.state === "connected") return;
      lostLayer.hidden = false;
      playLostAlarm();
    }, LOST_LAYER_DELAY_MS);
  }
}

// ---- Janus session (auto-join, reconnect with backoff) -----------------------------------
// A minimal webRTC "adapter" shim so we do NOT have to vendor webrtc-adapter too: janus.js only
// reads `browserDetails.{browser,version}` for its per-browser branches.
function detectBrowser() {
  const ua = navigator.userAgent;
  let browser = "chrome";
  let version = 0;
  if (/firefox\//i.test(ua)) {
    browser = "firefox";
    version = parseInt((ua.match(/firefox\/(\d+)/i) || [])[1] || "0", 10);
  } else if (/edg\//i.test(ua)) {
    version = parseInt((ua.match(/edg\/(\d+)/i) || [])[1] || "0", 10);
  } else if (/chrome\//i.test(ua)) {
    version = parseInt((ua.match(/chrome\/(\d+)/i) || [])[1] || "0", 10);
  } else if (/safari\//i.test(ua)) {
    browser = "safari";
    version = parseInt((ua.match(/version\/(\d+)/i) || [])[1] || "605", 10);
  }
  return { browser, version };
}
// Every Janus WebSocket goes through this wrapper so a torn-down session's socket can be closed
// even when janus.js never got its session id (its destroy() then returns without touching the
// socket, and a late connect would create a session nobody uses). Janus drops the sessions of a
// closed transport.
const NativeWebSocket = window.WebSocket;
const liveSockets = new Set();
function TrackedWebSocket(url, protocols) {
  const ws = new NativeWebSocket(url, protocols);
  liveSockets.add(ws);
  ws.addEventListener("close", () => liveSockets.delete(ws));
  ws.addEventListener("open", () => {
    // Abandoned while still connecting: close it once open (after janus.js's own "create" went
    // out — closing a CONNECTING socket makes the browser log an error).
    if (ws.abandoned) setTimeout(() => ws.close(), 0);
  });
  return ws;
}
function abandonSockets() {
  for (const ws of liveSockets) {
    ws.abandoned = true;
    if (ws.readyState === 1) ws.close();
  }
  liveSockets.clear();
}
function janusDeps() {
  return Janus.useDefaultDependencies({
    adapter: { browserDetails: detectBrowser() },
    WebSocket: TrackedWebSocket,
  });
}

let janusReady = false; // Janus.init has run
let gen = 0; // session generation: a callback from an older session is ignored
let janus = null; // the Janus session
let bridge = null; // the audiobridge plugin handle
let joined = false;
let mediaUp = false; // the PeerConnection is up (webrtcState true)
let sentTrack = null; // the mic track the current PeerConnection carries (null = receive-only)
let negotiating = false; // an offer is out and its answer has not been applied yet
let micPushPending = false; // a mic change waits for that answer
let answerTimer = null;
let reconnectAttempt = 0;
let reconnectTimer = null;
let reconnectAt = 0;
let watchdogTimer = null;
let iceTimer = null;
// The native (in-hub WebRTC) session, intercom#42: its PeerConnection and the id the hub gave it.
let nativePc = null;
// A session exists (starting or up) from startSession until teardownSession: reconnectNow and the
// resume check never start a second one in the window before janus / nativePc are set.
let sessionLive = false;
let phoneId = null;
// The id of this page's last native session that really CONNECTED: the next offer names it as
// `replaces`, so the hub counts a reconnect as an established phone, never as one of the
// anonymous offers it caps (intercom#42 review). Set only on connect (review round 4): a session
// that never connects leaves the previous claim in place, which is exactly the one the hub keeps.
let lastPhoneId = null;

// The live PeerConnection of either transport (the media watchdog and the mic read it).
function currentPc() {
  if (nativePc) return nativePc;
  return (bridge && bridge.webrtcStuff && bridge.webrtcStuff.pc) || null;
}

// Start (or restart) the session. Called at boot, by the reconnect timer, and on "come back".
function startSession() {
  sessionLive = true;
  clearTimeout(reconnectTimer);
  reconnectTimer = null;
  reconnectAt = 0;
  const my = ++gen;
  joined = false;
  mediaUp = false;
  sentTrack = null;
  negotiating = false;
  micPushPending = false;
  clearTimeout(answerTimer);
  if (reconnectAttempt > 0) setConn("reconnecting", "skúšam…");
  else setConn("connecting");
  clearTimeout(watchdogTimer);
  watchdogTimer = setTimeout(() => {
    if (my === gen && !mediaUp) scheduleReconnect();
  }, CONNECT_TIMEOUT_MS);
  const begin = (iceServers) => {
    if (my !== gen) return;
    janus = new Janus({
      server: janusWsUrl(),
      ...(iceServers ? { iceServers } : {}),
      dependencies: janusDeps(),
      success: () => {
        if (my === gen) attachBridge(my);
      },
      error: () => {
        if (my === gen) scheduleReconnect();
      },
      destroyed: () => {
        if (my === gen) scheduleReconnect();
      },
    });
  };
  // The TURN servers first (issue 1453), bounded by ICE_FETCH_TIMEOUT_MS; any failure joins anyway.
  const go = () => fetchIceServers().then(begin);
  const startJanus = () => {
    if (janusReady) {
      go();
    } else {
      // debug:false -> Janus.log/warn/error are all no-ops, so janus.js never writes to the console.
      Janus.init({
        debug: false,
        dependencies: janusDeps(),
        callback: () => {
          janusReady = true;
          go();
        },
      });
    }
  };
  // intercom#42: which transport this hub speaks, read before every session.
  fetchTransport().then((t) => {
    if (my !== gen) return;
    if (t === "webrtc") {
      fetchIceServers().then((iceServers) => {
        if (my === gen) startNative(my, iceServers);
      });
    } else {
      startJanus();
    }
  });
}

// ---- The native session: the hub itself is the WebRTC endpoint (intercom#42) ----------------
function waitIceGathering(pc) {
  return new Promise((resolve) => {
    if (pc.iceGatheringState === "complete") {
      resolve();
      return;
    }
    const timer = setTimeout(resolve, ICE_GATHER_MAX_MS);
    pc.addEventListener("icegatheringstatechange", () => {
      if (pc.iceGatheringState === "complete") {
        clearTimeout(timer);
        resolve();
      }
    });
  });
}

// The PeerConnection's config. `?relay=1` (test-only, honoured only when set exactly) forces
// iceTransportPolicy "relay": the forced-relay E2E (intercom#42 phase 3) proves a phone with
// nothing but its TURN relay, a phone on mobile data behind the venue's CGNAT, reaches the hub.
function nativePcConfig(iceServers) {
  const cfg = iceServers ? { iceServers } : {};
  if (qs("relay") === "1") cfg.iceTransportPolicy = "relay";
  return cfg;
}

async function startNative(my, iceServers) {
  let pc;
  try {
    pc = new RTCPeerConnection(nativePcConfig(iceServers));
  } catch (e) {
    scheduleReconnect();
    return;
  }
  nativePc = pc;
  // ONE sendrecv audio transceiver from the start: the mic is put on its sender later (or right
  // away when it was already granted: a reconnect keeps the mic state, no second prompt).
  const tr = pc.addTransceiver("audio", { direction: "sendrecv" });
  if (micTrack) {
    micTrack.enabled = micOn;
    tr.sender.replaceTrack(micTrack).catch(() => {});
    sentTrack = micTrack;
  }
  pc.addEventListener("track", (e) => {
    if (my === gen && e.track.kind === "audio") attachRemote(e.track);
  });
  pc.addEventListener("connectionstatechange", () => {
    if (my !== gen) return;
    const state = pc.connectionState;
    if (state === "connected") {
      if (phoneId) lastPhoneId = phoneId;
      clearTimeout(iceTimer);
      mediaUp = true;
      onConnected();
    } else if (state === "failed" || state === "closed") {
      scheduleReconnect();
    } else if (state === "disconnected") {
      setConn("connecting", "sieť sa zasekla…");
      clearTimeout(iceTimer);
      iceTimer = setTimeout(() => {
        if (my === gen) scheduleReconnect();
      }, ICE_GRACE_MS);
    }
  });
  try {
    await pc.setLocalDescription(await pc.createOffer());
    await waitIceGathering(pc);
    if (my !== gen) return;
    const ctl = typeof AbortController === "function" ? new AbortController() : null;
    const timer = ctl ? setTimeout(() => ctl.abort(), ANSWER_TIMEOUT_MS) : null;
    let r;
    try {
      r = await fetch("/api/phone/offer", {
        method: "POST",
        cache: "no-store",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          sdp: pc.localDescription.sdp,
          display: displayName(),
          ...(lastPhoneId ? { replaces: lastPhoneId } : {}),
        }),
        signal: ctl ? ctl.signal : undefined,
      });
    } finally {
      if (timer) clearTimeout(timer);
    }
    if (my !== gen) return;
    if (!r.ok) throw new Error(`offer ${r.status}`);
    const body = await r.json();
    if (my !== gen) {
      leaveHub(body.id); // this session was torn down while the answer was on its way
      return;
    }
    phoneId = body.id;
    joined = true;
    await pc.setRemoteDescription({ type: "answer", sdp: body.sdp });
  } catch (e) {
    if (my === gen) scheduleReconnect();
  }
}

// Tell the hub a phone left (its slot frees at once; a hub that does not hear it frees the slot
// when ICE goes quiet). Best effort, never awaited.
function leaveHub(id) {
  if (!id) return;
  fetch(`/api/phone/${encodeURIComponent(id)}`, { method: "DELETE", keepalive: true }).catch(() => {});
}

// Drop the current session silently: bump the generation first so none of its callbacks act.
function teardownSession() {
  sessionLive = false;
  gen += 1;
  clearTimeout(watchdogTimer);
  clearTimeout(iceTimer);
  const old = janus;
  janus = null;
  bridge = null;
  if (nativePc) {
    try {
      nativePc.close();
    } catch (e) {
      // already closed
    }
    nativePc = null;
  }
  leaveHub(phoneId);
  phoneId = null;
  joined = false;
  mediaUp = false;
  sentTrack = null;
  negotiating = false;
  micPushPending = false;
  clearTimeout(answerTimer);
  if (old) {
    try {
      old.destroy({ cleanupHandles: true, notifyDestroyed: false });
    } catch (e) {
      // a destroy on a dead socket may throw — the session is gone either way.
    }
  }
  abandonSockets();
  setMeterTrack(meterIn, null); // the old room track is dead: "čakám…", never a stale "ticho"
}

function scheduleReconnect() {
  teardownSession();
  // Up to -30 % jitter on the capped delay (review rounds 4-5): after a hub restart a whole crew
  // does not come back in step, also at the 4 s cap, and no delay ever exceeds the cap.
  const capped = Math.min(RECONNECT_MAX_MS, RECONNECT_BASE_MS * 2 ** reconnectAttempt);
  const delay = Math.round(capped * (0.7 + 0.3 * Math.random()));
  reconnectAttempt += 1;
  reconnectAt = Date.now() + delay;
  renderReconnectCountdown();
  clearTimeout(reconnectTimer);
  reconnectTimer = setTimeout(startSession, delay);
}
function renderReconnectCountdown() {
  if (!reconnectAt) return;
  const s = Math.max(1, Math.ceil((reconnectAt - Date.now()) / 1000));
  setConn("reconnecting", `ďalší pokus o ${s} s`);
}
// A reason to try right now (network back, page visible again) short-circuits the backoff.
function reconnectNow() {
  if (connEl.dataset.state === "connected") return;
  if (!reconnectTimer && sessionLive) return; // an attempt is already in flight
  teardownSession();
  startSession();
}

function onConnected() {
  clearTimeout(watchdogTimer);
  clearTimeout(iceTimer);
  // The backoff resets only once the room audio really flows (checkMedia): a session that comes up
  // without media must not reconnect every few seconds forever at the shortest delay.
  mediaSeen = { packets: -1, at: Date.now() };
  setConn("connected");
}

// ---- The media watchdog (issue 36) ---------------------------------------------------------
let mediaSeen = { packets: -1, at: 0 };
function inboundAudioPackets(report) {
  let packets = null;
  report.forEach((r) => {
    // `mediaType` is what older WebKit reports instead of `kind`.
    if (r.type === "inbound-rtp" && (r.kind || r.mediaType) === "audio") packets = (packets || 0) + (r.packetsReceived || 0);
  });
  return packets;
}
function checkMedia() {
  const pc = currentPc();
  if (!pc || !mediaUp || connEl.dataset.state !== "connected") return;
  const my = gen;
  pc.getStats()
    .then((report) => {
      if (my !== gen || !mediaUp) return;
      const now = Date.now();
      const packets = inboundAudioPackets(report);
      // No inbound audio entry at all: this browser does not report it, so the check stays out
      // (ICE, the connect timeout and the WebSocket still cover a session without media).
      if (packets === null) return;
      if (packets !== mediaSeen.packets) {
        if (packets > 0) reconnectAttempt = 0; // the room audio flows: the backoff starts over
        mediaSeen = { packets, at: now };
      } else if (now - mediaSeen.at > MEDIA_STALL_MS) {
        setConn("reconnecting", "zvuk sa zastavil…");
        scheduleReconnect();
      }
    })
    .catch(() => {
      // a closed PeerConnection: its own state callbacks rebuild the session.
    });
}
setInterval(checkMedia, MEDIA_CHECK_MS);

function attachBridge(my) {
  janus.attach({
    plugin: "janus.plugin.audiobridge",
    success: (handle) => {
      if (my !== gen) return;
      bridge = handle;
      // Join MUTED, with the remembered name. The name can change later via `configure`.
      bridge.send({
        message: { request: "join", room: ROOM, display: displayName(), muted: true },
      });
    },
    error: () => {
      if (my === gen) scheduleReconnect();
    },
    onmessage: (msg, jsep) => {
      if (my === gen) onBridgeMessage(my, msg, jsep);
    },
    onremotetrack: (track, mid, on) => {
      if (my === gen && on && track.kind === "audio") attachRemote(track);
    },
    webrtcState: (on) => {
      if (my !== gen) return;
      if (on) {
        mediaUp = true;
        onConnected();
      } else {
        scheduleReconnect();
      }
    },
    iceState: (state) => {
      if (my !== gen) return;
      if (state === "failed" || state === "closed") {
        scheduleReconnect();
      } else if (state === "disconnected") {
        setConn("connecting", "sieť sa zasekla…");
        clearTimeout(iceTimer);
        iceTimer = setTimeout(() => {
          if (my === gen) scheduleReconnect();
        }, ICE_GRACE_MS);
      } else if (state === "connected" || state === "completed") {
        clearTimeout(iceTimer);
        if (mediaUp) onConnected();
      }
    },
    oncleanup: () => {
      if (my === gen && joined) scheduleReconnect();
    },
  });
}

function onBridgeMessage(my, msg, jsep) {
  const event = msg && msg.audiobridge;
  if (event === "joined" && !joined) {
    // Our own join reply (later "joined" events announce OTHER participants).
    joined = true;
    negotiate(my);
  } else if (event === "event" && msg.error && (!joined || negotiating)) {
    // A failed join (e.g. the room does not exist yet) or a rejected offer: rebuild, visibly. A
    // rejected mic renegotiation must never leave "Počujú ťa" on screen with nobody hearing us —
    // the rebuilt session offers WITH the mic from the start.
    scheduleReconnect();
  }
  if (jsep && bridge) {
    bridge.handleRemoteJsep({
      jsep,
      success: () => {
        if (my !== gen) return;
        negotiating = false;
        clearTimeout(answerTimer);
        if (micPushPending) {
          micPushPending = false;
          pushMicToSession(micOn);
        }
      },
      error: () => {
        if (my === gen) scheduleReconnect();
      },
    });
  }
}

// The session's first offer: receive-only unless the mic was already granted (a reconnect with
// the mic ON keeps sending it — no second permission prompt).
// An offer is out: mark it, and give Janus ANSWER_TIMEOUT_MS to answer before rebuilding.
function beginNegotiation(my) {
  negotiating = true;
  clearTimeout(answerTimer);
  answerTimer = setTimeout(() => {
    if (my === gen && negotiating) scheduleReconnect();
  }, ANSWER_TIMEOUT_MS);
}

function negotiate(my) {
  beginNegotiation(my);
  const mic = micTrack;
  const spec = mic
    ? { tracks: [{ type: "audio", capture: mic, recv: true, dontStop: true }] }
    : { tracks: [{ type: "audio", recv: true }] }; // receive-only: no getUserMedia at all
  bridge.createOffer({
    ...spec,
    success: (offer) => {
      if (my !== gen) return;
      sentTrack = mic;
      bridge.send({ message: { request: "configure", muted: !(micOn && mic) }, jsep: offer });
    },
    error: () => {
      if (my === gen) scheduleReconnect();
    },
  });
}

// ---- 2 + 3. Live level meters (WebAudio AnalyserNode) -----------------------------------
let audioCtx = null;
const meterIn = { el: meterInEl, track: null, source: null, analyser: null, buf: null, shown: -120, voiceUntil: 0 };
const meterMic = { el: meterMicEl, track: null, source: null, analyser: null, buf: null, shown: -120, voiceUntil: 0 };
let meterLoopRunning = false;
let meterLast = 0;

// The AudioContext is created only once the page may play sound (autoplay allowed, or a user
// gesture) — creating it earlier makes Chrome log an autoplay warning.
function ensureAudioCtx() {
  if (audioCtx) return audioCtx;
  const Ctx = window.AudioContext || window.webkitAudioContext;
  if (!Ctx) return null;
  audioCtx = new Ctx();
  wireMeter(meterIn);
  wireMeter(meterMic);
  return audioCtx;
}
function setMeterTrack(m, track) {
  m.track = track;
  wireMeter(m);
}
function wireMeter(m) {
  if (m.source) {
    try {
      m.source.disconnect();
    } catch (e) {
      // already disconnected
    }
  }
  m.source = null;
  m.analyser = null;
  if (!m.track || !audioCtx || m.track.readyState === "ended") {
    paintMeter(m, -120);
    return;
  }
  const source = audioCtx.createMediaStreamSource(new MediaStream([m.track]));
  const analyser = audioCtx.createAnalyser();
  analyser.fftSize = 1024;
  analyser.smoothingTimeConstant = 0;
  source.connect(analyser); // analysed only — never routed to the speakers (no double playback)
  m.source = source;
  m.analyser = analyser;
  m.buf = new Float32Array(analyser.fftSize);
  if (!meterLoopRunning) {
    meterLoopRunning = true;
    meterLast = 0;
    requestAnimationFrame(meterFrame);
  }
}
function measureDb(m) {
  m.analyser.getFloatTimeDomainData(m.buf);
  let sum = 0;
  for (let i = 0; i < m.buf.length; i += 1) sum += m.buf[i] * m.buf[i];
  const rms = Math.sqrt(sum / m.buf.length);
  return rms > 0 ? Math.max(-120, 20 * Math.log10(rms)) : -120;
}
function paintMeter(m, db) {
  m.shown = db;
  const pct = Math.min(1, Math.max(0, (db - METER_FLOOR_DB) / -METER_FLOOR_DB)) * 100;
  m.el.style.setProperty("--level", `${pct.toFixed(1)}%`);
  m.el.dataset.db = String(Math.round(db));
  const now = performance.now();
  if (db > VOICE_DB) m.voiceUntil = now + VOICE_HOLD_MS;
  const voice = now < m.voiceUntil;
  m.el.dataset.active = voice ? "true" : "false";
  if (m === meterIn) {
    incomingCard.dataset.voice = voice ? "true" : "false";
    if (!audioCtx || !m.analyser) meterInState.textContent = m.track ? "ťukni pre zvuk" : "čakám…";
    else meterInState.textContent = voice ? "hovorí" : "ticho";
  }
}
function meterFrame(now) {
  const dt = meterLast ? Math.min(0.25, (now - meterLast) / 1000) : 0;
  meterLast = now;
  let any = false;
  for (const m of [meterIn, meterMic]) {
    if (!m.analyser) continue;
    any = true;
    const db = measureDb(m);
    // Fast attack, steady release: a short word stays readable on the bar.
    paintMeter(m, db >= m.shown ? db : Math.max(db, m.shown - METER_RELEASE_DB_PER_S * dt));
  }
  if (any) requestAnimationFrame(meterFrame);
  else meterLoopRunning = false;
}

// ---- Incoming audio + the autoplay unlock ------------------------------------------------
let audioUnlocked = false;
function attachRemote(track) {
  remoteAudio.srcObject = new MediaStream([track]);
  setMeterTrack(meterIn, track);
  playRemote();
}
function playRemote() {
  let p;
  try {
    p = remoteAudio.play();
  } catch (e) {
    p = null;
  }
  if (p && typeof p.then === "function") {
    p.then(onAudioUnlocked, () => {
      // Autoplay blocked: the connection is up, the sound waits for the first touch.
      if (!audioUnlocked) tapLayer.hidden = false;
      paintMeter(meterIn, -120);
    });
  } else {
    onAudioUnlocked();
  }
}
// play() succeeding means the page may make sound; Chrome and Safari apply the same rule to an
// AudioContext. Where the browser can say so explicitly, ask it first.
function audioContextAllowed() {
  if (navigator.userActivation && navigator.userActivation.hasBeenActive) return true;
  if (typeof navigator.getAutoplayPolicy === "function") {
    try {
      return navigator.getAutoplayPolicy("audiocontext") === "allowed";
    } catch (e) {
      // an older signature — fall through
    }
  }
  return true;
}
function onAudioUnlocked() {
  audioUnlocked = true;
  tapLayer.hidden = true;
  const ctx = audioContextAllowed() ? ensureAudioCtx() : null;
  if (ctx && ctx.state === "suspended") ctx.resume().catch(() => {});
}
// Any real user gesture (click / touchend / key) may start sound: play the room audio if it is
// paused, and create or resume the AudioContext for the meters.
function unlockAudio() {
  const ctx = ensureAudioCtx();
  if (ctx && ctx.state === "suspended") ctx.resume().catch(() => {});
  if (remoteAudio.srcObject && remoteAudio.paused) playRemote();
  else if (remoteAudio.srcObject) onAudioUnlocked();
}
function onUserGesture(e) {
  if (e.type === "keydown" && e.key === "Escape") return; // Escape does not activate the page
  unlockAudio();
}
for (const type of ["click", "touchend", "keydown"]) {
  document.addEventListener(type, onUserGesture, { capture: true, passive: true });
}
tapLayer.addEventListener("click", () => {
  tapLayer.hidden = true;
});
// The red layer's tap is the cameraman's "try now": skip the backoff (the layer hides on connect).
lostLayer.addEventListener("click", () => {
  reconnectNow();
});

// ---- 3. My microphone (asked for only on the first ON) ---------------------------------------
let micTrack = null; // the granted mic track; kept (enabled/disabled) so re-enabling never re-asks
let micOn = false;

const MIC_UI = {
  off: ["Mikrofón vypnutý", "Ťukni pre zapnutie"],
  pending: ["Povoľ mikrofón…", "Prehliadač sa pýta na povolenie"],
  on: ["MIKROFÓN ZAPNUTÝ", "Počujú ťa — ťukni pre vypnutie"],
  denied: ["Mikrofón nie je povolený", "Povoľ ho v nastaveniach prehliadača a ťukni znova"],
};
const MIC_ON_OFFLINE_HINT = "Zapnutý — čakám na spojenie";
function setMicUi(state) {
  micToggle.dataset.state = state;
  micToggle.dataset.muted = state === "on" ? "false" : "true";
  micToggle.setAttribute("aria-pressed", state === "on" ? "true" : "false");
  micLabel.textContent = MIC_UI[state][0];
  meterMicEl.hidden = state !== "on";
  renderMicHint();
}
// "Počujú ťa" only while the session is really up; ON but offline says so.
function renderMicHint() {
  const state = micToggle.dataset.state || "off";
  if (state === "on" && connEl.dataset.state !== "connected") micHint.textContent = MIC_ON_OFFLINE_HINT;
  else micHint.textContent = MIC_UI[state][1];
}

function micConstraints(deviceId) {
  const audio = { echoCancellation: true, noiseSuppression: true, autoGainControl: true };
  if (deviceId) audio.deviceId = { exact: deviceId };
  return { audio };
}
// The ONE place this page asks for the microphone.
async function acquireMic(deviceId) {
  if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
    throw new Error("microphone unavailable in this context");
  }
  let stream;
  try {
    stream = await navigator.mediaDevices.getUserMedia(micConstraints(deviceId));
  } catch (e) {
    // A remembered device may be gone: fall back to the default mic once.
    if (!deviceId || (e && e.name !== "OverconstrainedError" && e.name !== "NotFoundError")) throw e;
    micSelect.value = "";
    store(MIC_KEY, "");
    return acquireMic("");
  }
  const track = stream.getAudioTracks()[0];
  track.dontStop = true; // janus.js must never stop it on a session teardown — it is ours
  track.addEventListener("ended", () => onMicEnded(track));
  const old = micTrack;
  micTrack = track;
  if (old && old !== track) old.stop();
  refreshMics();
  return track;
}
function onMicEnded(track) {
  if (track !== micTrack) return;
  micTrack = null;
  setMeterTrack(meterMic, null);
  if (micOn) {
    micOn = false;
    setMicUi("off");
    sendMute(true);
  }
}

function sendMute(muted) {
  // The native session has no mute message: the disabled track sends silence (intercom#42).
  if (bridge && joined) bridge.send({ message: { request: "configure", muted } });
}

// The audio transceiver of the live PeerConnection (the receive-only offer created it).
function audioTransceiver() {
  const pc = currentPc();
  if (!pc) return null;
  return pc.getTransceivers().find((t) => t.receiver && t.receiver.track && t.receiver.track.kind === "audio") || null;
}

// Put the current mic into the live session WITHOUT rebuilding it. The track goes straight onto
// the audio transceiver's sender: janus.js 1.1.2's own replace path (createOffer replace:true /
// replaceTracks) dereferences its null local stream after a receive-only offer and throws. On the
// FIRST ON the transceiver turns recvonly -> sendrecv and janus.js only creates the renegotiation
// offer (tracks: [] = "nothing to capture"); a later device change is a plain sender swap with no
// renegotiation. While an offer is out, the change waits for its answer.
function pushMicToSession(unmute) {
  if (nativePc) {
    pushMicNative();
    return;
  }
  if (!bridge || !joined || !micTrack) return;
  if (negotiating) {
    micPushPending = true;
    return;
  }
  const tr = audioTransceiver();
  if (!tr) {
    scheduleReconnect(); // no PeerConnection to put the mic on — the rebuilt session offers WITH it
    return;
  }
  const my = gen;
  const track = micTrack;
  if (!sentTrack) {
    beginNegotiation(my);
    tr.sender.replaceTrack(track).then(
      () => {
        if (my !== gen) return;
        if (tr.setDirection) tr.setDirection("sendrecv");
        else tr.direction = "sendrecv";
        bridge.createOffer({
          tracks: [],
          success: (offer) => {
            if (my !== gen) return;
            sentTrack = track;
            bridge.send({ message: { request: "configure", muted: !micOn }, jsep: offer });
          },
          error: () => {
            if (my === gen) scheduleReconnect();
          },
        });
      },
      () => {
        if (my === gen) scheduleReconnect();
      }
    );
    return;
  }
  if (sentTrack !== track) {
    tr.sender.replaceTrack(track).then(
      () => {
        if (my === gen) sentTrack = track;
      },
      () => {
        if (my === gen) scheduleReconnect();
      }
    );
  }
  if (unmute) sendMute(false);
}

// The native session's mic (intercom#42): its first offer was already sendrecv, so a new or
// changed mic is a plain sender swap, never a renegotiation; on/off is `track.enabled`.
function pushMicNative() {
  const pc = nativePc;
  if (!pc || !micTrack || sentTrack === micTrack) return;
  const tr = pc.getTransceivers().find((t) => t.receiver && t.receiver.track && t.receiver.track.kind === "audio");
  if (!tr) return;
  const my = gen;
  const track = micTrack;
  tr.sender.replaceTrack(track).then(
    () => {
      if (my === gen) sentTrack = track;
    },
    () => {
      if (my === gen) scheduleReconnect();
    }
  );
}

async function turnMicOn() {
  if (!micTrack) {
    setMicUi("pending");
    try {
      await acquireMic(micSelect.value || load(MIC_KEY));
    } catch (e) {
      setMicUi("denied"); // the page keeps listening; the next tap asks again
      return;
    }
  }
  micOn = true;
  micTrack.enabled = true;
  setMicUi("on");
  setMeterTrack(meterMic, micTrack);
  pushMicToSession(true);
}
function turnMicOff() {
  micOn = false;
  if (micTrack) micTrack.enabled = false; // belt and braces: silence even before Janus mutes
  setMicUi("off");
  setMeterTrack(meterMic, null);
  sendMute(true);
}
micToggle.addEventListener("click", () => {
  if (micToggle.dataset.state === "pending") return;
  if (micOn) turnMicOff();
  else turnMicOn();
});

// ---- Settings: the mic device --------------------------------------------------------------
async function refreshMics() {
  if (!navigator.mediaDevices || !navigator.mediaDevices.enumerateDevices) return;
  try {
    const devs = await navigator.mediaDevices.enumerateDevices();
    const mics = devs.filter((d) => d.kind === "audioinput" && d.deviceId && d.deviceId !== "default");
    const current = micSelect.value || load(MIC_KEY);
    while (micSelect.options.length > 1) micSelect.remove(1);
    let i = 1;
    for (const m of mics) {
      const opt = document.createElement("option");
      opt.value = m.deviceId;
      opt.textContent = m.label || `Mikrofón ${i}`;
      micSelect.appendChild(opt);
      i += 1;
    }
    if (current && mics.some((m) => m.deviceId === current)) micSelect.value = current;
  } catch (e) {
    // enumerateDevices can reject on a locked-down origin — the default option stays.
  }
}
micSelect.addEventListener("change", async () => {
  store(MIC_KEY, micSelect.value);
  if (!micTrack) return; // used on the next mic ON
  try {
    await acquireMic(micSelect.value);
  } catch (e) {
    setMicUi("denied");
    micOn = false;
    sendMute(true);
    return;
  }
  micTrack.enabled = micOn;
  if (micOn) setMeterTrack(meterMic, micTrack);
  pushMicToSession(micOn);
});

function openSettings() {
  refreshMics();
  settingsSheet.hidden = false;
}
settingsOpen.addEventListener("click", openSettings);
settingsClose.addEventListener("click", () => {
  settingsSheet.hidden = true;
});
settingsSheet.addEventListener("click", (e) => {
  if (e.target === settingsSheet) settingsSheet.hidden = true;
});

// ---- The name (asked once, remembered) ---------------------------------------------------
function displayName() {
  return load(NAME_KEY).trim() || "Kameraman";
}
function showName() {
  nameValue.textContent = displayName();
}
function openNameSheet() {
  settingsSheet.hidden = true;
  nameInput.value = load(NAME_KEY);
  nameSheet.hidden = false;
  nameInput.focus();
}
nameForm.addEventListener("submit", (e) => {
  e.preventDefault();
  const name = nameInput.value.trim();
  if (!name) {
    nameInput.focus();
    return;
  }
  store(NAME_KEY, name);
  nameSheet.hidden = true;
  showName();
  if (bridge && joined) bridge.send({ message: { request: "configure", display: name } });
  if (nativePc && phoneId) {
    fetch(`/api/phone/${encodeURIComponent(phoneId)}/display`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ display: name }),
    }).catch(() => {});
  }
});
nameShow.addEventListener("click", openNameSheet);
nameChange.addEventListener("click", openNameSheet);

// ---- The picture: full width, tap = fullscreen ---------------------------------------------
let hubReachable = false;
function showPicture(on) {
  pictureImg.hidden = !on;
  picturePlaceholder.hidden = on;
}
function tryPicture() {
  // Only ATTEMPT the picture once the hub is reachable — a bare <img src> to a missing route
  // would log a 404 to the console. While the hub is down we stay on the placeholder, silently.
  if (!hubReachable || !pictureImg.hidden) return;
  pictureImg.src = `/interkom.mjpeg?t=${Date.now()}`;
}
pictureImg.addEventListener("load", () => showPicture(true));
pictureImg.addEventListener("error", () => {
  // The stream ended (the hub closes a stale stream after 5 s) or is not there yet: placeholder,
  // and the retry timer tries again.
  showPicture(false);
});
setInterval(() => {
  if (hubReachable && pictureImg.hidden) tryPicture();
}, PICTURE_RETRY_MS);

function fullscreenElement() {
  return document.fullscreenElement || document.webkitFullscreenElement || null;
}
function syncFullscreen() {
  const on = fullscreenElement() === pictureWrap || pictureWrap.classList.contains("is-max");
  pictureWrap.dataset.fullscreen = on ? "true" : "false";
}
// ---- iPhone: the native video player (issue 1379) ----------------------------------------------
// iPhone Safari has no element Fullscreen API; only a <video> can go truly fullscreen, in the
// native player (webkitEnterFullscreen). The picture is an MJPEG <img>, so there it is mirrored
// into a canvas whose captureStream() feeds a muted playsinline video. The video is armed as soon
// as the picture loads: webkitEnterFullscreen must run inside the tap and needs the video's
// metadata already there. Browsers with the Fullscreen API never arm it.
let nativeCanvas = null;
let nativeCtx = null;
let nativeTimer = 0;
let nativeLive = false;
function nativePlayerSupported() {
  return (
    !(pictureWrap.requestFullscreen || pictureWrap.webkitRequestFullscreen) &&
    typeof pictureNative.webkitEnterFullscreen === "function" &&
    typeof HTMLCanvasElement.prototype.captureStream === "function"
  );
}
function drawNative() {
  if (!nativeCtx || pictureImg.hidden || !pictureImg.naturalWidth) return;
  try {
    nativeCtx.drawImage(pictureImg, 0, 0, nativeCanvas.width, nativeCanvas.height);
  } catch (e) {
    // a frame the image cannot hand out right now — the next tick draws again
  }
}
function scheduleNative() {
  clearInterval(nativeTimer);
  nativeTimer = setInterval(drawNative, nativeLive ? NATIVE_LIVE_MS : NATIVE_IDLE_MS);
}
function armNativePlayer() {
  if (!nativePlayerSupported()) return;
  const w = pictureImg.naturalWidth;
  const h = pictureImg.naturalHeight;
  if (!w || !h) return;
  if (!nativeCanvas) {
    nativeCanvas = document.createElement("canvas");
    nativeCtx = nativeCanvas.getContext("2d");
  }
  if (nativeCanvas.width !== w || nativeCanvas.height !== h) {
    nativeCanvas.width = w;
    nativeCanvas.height = h;
  }
  drawNative();
  if (!pictureNative.srcObject) {
    pictureNative.srcObject = nativeCanvas.captureStream();
    const p = pictureNative.play();
    if (p && typeof p.catch === "function") p.catch(() => {});
  }
  scheduleNative();
}
function enterNativePlayer() {
  if (!nativePlayerSupported() || !pictureNative.srcObject || pictureNative.readyState < 1) {
    return false;
  }
  try {
    pictureNative.webkitEnterFullscreen();
  } catch (e) {
    return false;
  }
  return true;
}
pictureImg.addEventListener("load", armNativePlayer);
pictureNative.addEventListener("webkitbeginfullscreen", () => {
  nativeLive = true;
  scheduleNative();
});
pictureNative.addEventListener("webkitendfullscreen", () => {
  nativeLive = false;
  scheduleNative();
  // the native player can pause the video on exit; keep it primed for the next tap
  const p = pictureNative.play();
  if (p && typeof p.catch === "function") p.catch(() => {});
});

function maximise(on) {
  pictureWrap.classList.toggle("is-max", on);
  syncFullscreen();
}
function lockLandscape() {
  const o = screen.orientation;
  if (o && typeof o.lock === "function") o.lock("landscape").catch(() => {});
}
function enterFullscreen() {
  const req = pictureWrap.requestFullscreen || pictureWrap.webkitRequestFullscreen;
  if (!req) {
    // iPhone Safari: no element fullscreen — the native video player (issue 1379), else a CSS
    // maximised overlay while that player is not ready yet.
    if (!enterNativePlayer()) maximise(true);
    return;
  }
  let p;
  try {
    p = req.call(pictureWrap);
  } catch (e) {
    maximise(true);
    return;
  }
  if (p && typeof p.then === "function") p.then(lockLandscape, () => maximise(true));
  else lockLandscape();
}
function exitFullscreen() {
  if (pictureWrap.classList.contains("is-max")) {
    maximise(false);
    return;
  }
  const exit = document.exitFullscreen || document.webkitExitFullscreen;
  if (!exit) return;
  try {
    const p = exit.call(document);
    if (p && typeof p.catch === "function") p.catch(() => {});
  } catch (e) {
    // not in fullscreen any more
  }
}
function toggleFullscreen() {
  if (pictureWrap.dataset.fullscreen === "true") exitFullscreen();
  else if (!pictureImg.hidden) enterFullscreen(); // nothing to enlarge while there is no picture
}
pictureWrap.addEventListener("click", toggleFullscreen);
pictureWrap.addEventListener("keydown", (e) => {
  if (e.key === "Enter" || e.key === " ") {
    e.preventDefault();
    toggleFullscreen();
  }
});
document.addEventListener("fullscreenchange", syncFullscreen);
document.addEventListener("webkitfullscreenchange", syncFullscreen);

// ---- Hub info (fetch poll — never a WS, so an unreachable hub logs nothing) ---------------------
async function pollHub() {
  try {
    const r = await fetch("/api/state", { cache: "no-store" });
    if (!r.ok) throw new Error(`http ${r.status}`);
    const st = await r.json();
    hubReachable = true;
    const n = Array.isArray(st.participants) ? st.participants.length : "?";
    infoHub.textContent = "beží";
    infoRoom.textContent = `${n} účastníkov`;
    tryPicture();
  } catch (e) {
    hubReachable = false;
    infoHub.textContent = "nedostupný";
    infoRoom.textContent = "—";
  }
}
async function refreshVersion() {
  try {
    const r = await fetch("/api/version", { cache: "no-store" });
    if (!r.ok) return;
    const v = await r.json();
    if (v && v.version) versionEl.textContent = `v${v.version}`;
  } catch (e) {
    // the {{VERSION}} the hub injected into the DOM stays as-is; not fatal.
  }
}

// ---- Coming back (network restored, screen on again) ---------------------------------------
// Back after a while: a "connected" session is only kept once its audio is seen to flow again.
let probing = false;
function confirmMediaOrRebuild() {
  const pc = currentPc();
  if (!pc || !mediaUp || connEl.dataset.state !== "connected") {
    reconnectNow();
    return;
  }
  if (probing) return; // one probe at a time (a return and a freeze tick together)
  probing = true;
  const my = gen;
  const done = () => {
    probing = false;
  };
  const rebuild = () => {
    if (my !== gen) return;
    setConn("reconnecting", "obnovujem spojenie…");
    teardownSession();
    startSession();
  };
  const sample = () => pc.getStats().then(inboundAudioPackets, () => null);
  sample().then((first) => {
    if (my !== gen) return done();
    if (first === null) {
      done();
      rebuild(); // this browser cannot tell: never trust a session that may be dead
      return;
    }
    setTimeout(() => {
      sample().then((second) => {
        done();
        if (my !== gen) return;
        if (second === null || second <= first) rebuild();
      });
    }, RESUME_PROBE_MS);
  });
}
window.addEventListener("online", reconnectNow);
let hiddenAt = 0;
let lastTick = Date.now();
document.addEventListener("visibilitychange", () => {
  // The freeze tick only catches a freeze WITHOUT a visibility event (review of PR #50).
  lastTick = Date.now();
  if (document.visibilityState !== "visible") {
    hiddenAt = Date.now();
    return;
  }
  if (audioCtx && audioCtx.state === "suspended") audioCtx.resume().catch(() => {});
  acquireWakeLock(); // the browser dropped it when the page was hidden
  const away = hiddenAt ? Date.now() - hiddenAt : 0;
  hiddenAt = 0;
  if (away >= RESUME_CHECK_MS) confirmMediaOrRebuild();
  else reconnectNow();
});
// A frozen page (iOS can freeze one without a visibility event) shows as a gap in its own ticks.
setInterval(() => {
  const now = Date.now();
  const gap = now - lastTick;
  lastTick = now;
  if (gap >= RESUME_CHECK_MS && document.visibilityState === "visible") confirmMediaOrRebuild();
}, 1000);
setInterval(renderReconnectCountdown, 500);
// Closing or leaving the page frees the phone's slot on the hub at once (intercom#42).
// A page that goes into the back/forward cache (`persisted`) keeps its PeerConnection: no leave.
window.addEventListener("pagehide", (e) => {
  if (e.persisted) return;
  if (nativePc && phoneId) {
    leaveHub(phoneId);
    phoneId = null;
  }
});

// ---- PWA service worker (installable; pure passthrough, no cache — server-truth) ------------
if ("serviceWorker" in navigator) {
  navigator.serviceWorker.register("/sw.js").catch(() => {});
}

// ---- Boot ----------------------------------------------------------------------------------
setMicUi("off");
showName();
paintMeter(meterIn, -120);
if (!load(NAME_KEY)) openNameSheet(); // asked once; the connection does not wait for it
startSession(); // auto-join, receive-only, mic OFF
refreshVersion();
pollHub();
setInterval(pollHub, HUB_POLL_MS);
