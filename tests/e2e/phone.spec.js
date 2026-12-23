// @ts-check
// Real-browser E2E for the interkom phone PWA (issue 1345, owner ruling 25.9.2026 — the phone UX
// rework), on the page's one transport since 1.9.43: a native RTCPeerConnection to the REAL
// intercom-hub's own WebRTC leg (intercom#42; webrtc.toml, started and stopped here through
// webrtc-hub.js, in the `webrtc` project). Until 1.9.43 these ran on the stub hub against a Janus
// double; every behaviour that does not depend on the transport is pinned here again, now with the
// hub's own view (`/api/state` `webrtc.phones`, `sessions_started`) as the backend effect. A VBAN
// tone sent into the hub is the cutter's voice; Chromium's fake microphone is the cameraman. Every
// test asserts a completely clean browser console (a hub outage allows only the browser's own
// "connection refused" lines, the webrtc.spec.js rule).
const fs = require("fs");
const path = require("path");
const { test, expect } = require("@playwright/test");
const hubCtl = require("./webrtc-hub");
const { startTone } = require("./vban-tone");

const SCREENSHOT_DIR = process.env.INTERKOM_E2E_SCREENSHOT_DIR || "";

let hub = null;

test.beforeAll(async () => {
  hubCtl.renderConfig();
  hub = await hubCtl.startHub();
});

test.afterAll(async () => {
  if (hub) await hub.stop();
});

// Before app.js runs in every test:
// - neutralise the service-worker registration (a claimed page would route fetches through the
//   SW; Playwright's own `serviceWorkers: "block"` logs a console warning, which the zero-console
//   gate would catch);
// - count the page's own getUserMedia calls (the microphone permission prompts);
// - serve one still frame for the picture: this hub has no [video], and its 503 would be a console
//   line (the moving picture and the service worker are picture-sw*.spec.js).
test.beforeEach(async ({ page }) => {
  const still = fs.readFileSync(path.join(__dirname, "fixtures", "picture-0.jpg"));
  await page.route("**/interkom.mjpeg*", (route) => route.fulfill({ status: 200, contentType: "image/jpeg", body: still }));
  await page.addInitScript(() => {
    if (navigator.serviceWorker) {
      Object.defineProperty(navigator.serviceWorker, "register", {
        value: () => new Promise(() => {}),
        configurable: true,
      });
    }
    window.__gumCalls = 0;
    const md = navigator.mediaDevices;
    if (md && md.getUserMedia) {
      const real = md.getUserMedia.bind(md);
      md.getUserMedia = (c) => {
        window.__gumCalls += 1;
        return real(c);
      };
    }
  });
});

// Each test's phone LEAVES the hub before the next test, by navigating away (pagehide -> DELETE):
// otherwise the session holds its slot until its ICE goes quiet (~25 s), long enough to fill
// webrtc.toml's 4 slots and get the next test's offers refused (503). Closing the tab is no
// substitute: Playwright's close skips the unload handlers, and with `runBeforeUnload` Chromium 145
// (Playwright 1.58) lost the DELETE in 6 of 24 runs (intercom#111).
test.afterEach(async ({ page }) => {
  await page.goto("about:blank");
  await expect
    .poll(async () => (await hubState()).webrtc.phones.length, { message: "the phone left the hub", timeout: 10000 })
    .toBe(0);
});

function watchConsole(page) {
  const seen = [];
  page.on("console", (msg) => seen.push(`${msg.type()}: ${msg.text()}`));
  page.on("pageerror", (err) => seen.push(`pageerror: ${err.message}`));
  return seen;
}

// While the hub is DOWN the browser logs its own network line for each refused request (network
// class, never a JS error); outside [from, to) nothing at all.
function expectCleanOutsideOutage(seen, from, to) {
  expect([...seen.slice(0, from), ...seen.slice(to)], "browser console must stay clean outside the outage").toEqual([]);
  for (const line of seen.slice(from, to)) {
    expect(line, "only the browser's own network lines while the hub is down").toMatch(
      /^error: Failed to load resource: net::ERR_CONNECTION_REFUSED$/
    );
  }
}

async function presetName(page, name) {
  await page.addInitScript((n) => {
    try {
      localStorage.setItem("interkom.display", n);
    } catch (e) {
      // private mode — the test would then see the name sheet and fail loudly, which is right.
    }
  }, name);
}

async function hubState() {
  const r = await fetch(`${hubCtl.BASE_URL}/api/state`);
  return r.json();
}

// The hub's view of one phone (by its display name), or undefined.
async function hubPhone(display) {
  const st = await hubState();
  return st.webrtc.phones.find((p) => p.display === display);
}

async function sessionsStarted() {
  return (await hubState()).webrtc.sessions_started;
}

// Sample a meter's live level (data-db, dBFS) every 100 ms.
async function meterSamples(page, role, ms) {
  const out = [];
  const loc = page.locator(`[data-role="${role}"]`);
  const end = Date.now() + ms;
  while (Date.now() < end) {
    out.push(Number(await loc.getAttribute("data-db")));
    await page.waitForTimeout(100);
  }
  return out;
}

function expectMoving(samples, label) {
  const max = Math.max(...samples);
  const min = Math.min(...samples);
  expect(max, `${label}: the meter must show a real signal (max ${max} dB)`).toBeGreaterThan(-50);
  expect(max - min, `${label}: the meter must MOVE, not sit on one value (${min}..${max} dB)`).toBeGreaterThan(6);
}

async function expectConnected(page, timeout = 15000) {
  const conn = page.locator('[data-role="conn"]');
  await expect(conn).toHaveAttribute("data-state", "connected", { timeout });
  await expect(conn).toContainText("Pripojené");
}

async function shot(page, testInfo, name) {
  const file = testInfo.outputPath(name);
  await page.screenshot({ path: file });
  if (SCREENSHOT_DIR) {
    fs.mkdirSync(SCREENSHOT_DIR, { recursive: true });
    fs.copyFileSync(file, path.join(SCREENSHOT_DIR, name));
  }
}

// The cutter talks while `fn` runs: a 997 Hz tone into the hub's program stream (it reaches the
// phones bus). A pulsed tone (on 400 ms / off 400 ms) so a meter has something to MOVE with.
async function withPulsedTone(fn) {
  let stop = null;
  let on = false;
  const timer = setInterval(() => {
    if (on) {
      stop();
      stop = null;
    } else {
      stop = startTone({ port: hubCtl.VBAN_PORT, stream: "prog", channels: 1, hz: 997 });
    }
    on = !on;
  }, 400);
  try {
    return await fn();
  } finally {
    clearInterval(timer);
    if (stop) stop();
  }
}

test("opening the link connects with the mic OFF, and the incoming meter moves", async ({ page }, testInfo) => {
  const seen = watchConsole(page);
  await presetName(page, "Kamera 1");
  await page.goto("/");

  // No connect button at all; the page shows it is connecting, then connected.
  await expect(page.locator('[data-role="connect"]')).toHaveCount(0);
  await expectConnected(page);

  const mic = page.locator('[data-role="mic-toggle"]');
  await expect(mic).toHaveAttribute("data-muted", "true");
  await expect(mic).toContainText("Mikrofón vypnutý");
  await expect(page.locator('[data-role="tap-for-sound"]')).toBeHidden();
  await expect(page.locator('[data-role="name-sheet"]')).toBeHidden();
  expect(await page.evaluate(() => window.__gumCalls), "no microphone permission is requested on load").toBe(0);

  // The hub carries the phone by name, connected, its mic silent (the sender starts empty).
  await expect.poll(async () => (await hubPhone("Kamera 1") || {}).connected).toBe(true);
  expect((await hubPhone("Kamera 1")).mic_active, "nothing is sent before the mic is ON").toBe(false);
  expect(
    await page.evaluate(() => currentPc().getTransceivers().map((t) => [t.direction, !!t.sender.track])),
    "one sendrecv audio transceiver with an empty sender"
  ).toEqual([["sendrecv", false]]);

  // The incoming ("Strihač / réžia") meter shows the cutter's live voice.
  await expect(page.locator('[data-role="meter-in"]')).toBeVisible();
  expectMoving(await withPulsedTone(() => meterSamples(page, "meter-in", 3000)), "incoming meter");

  // The picture is on the page, full width.
  const img = page.locator('[data-role="picture"]');
  await expect(img).toBeVisible({ timeout: 10000 });
  const box = await page.locator('[data-role="picture-wrap"]').boundingBox();
  expect(box && box.width, "the picture fills the phone width").toBeGreaterThanOrEqual(388);

  // version-on-dashboard: the deployed version is visible and matches the hub's /api/version.
  const version = page.locator('[data-testid="version"]');
  await expect(version).toBeVisible();
  await expect(version).toHaveText(/^v\d+\.\d+\.\d+(-dev\.\d+)?$/);
  const api = await page.evaluate(() => fetch("/api/version").then((r) => r.json()));
  await expect(version).toHaveText(`v${api.version}`);

  await shot(page, testInfo, "phone-390x844-connected.png");
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

test("the mic toggle asks for permission once, sends my mic with a live meter, and mutes again", async ({ page }, testInfo) => {
  const seen = watchConsole(page);
  await presetName(page, "Kamera 2");
  await page.goto("/");
  await expectConnected(page);
  await expect.poll(async () => (await hubPhone("Kamera 2") || {}).connected).toBe(true);
  const sessions = await sessionsStarted();

  const mic = page.locator('[data-role="mic-toggle"]');
  await mic.click();
  await expect(mic).toHaveAttribute("data-muted", "false");
  await expect(mic).toContainText("MIKROFÓN ZAPNUTÝ");
  await expect(page.locator('[data-role="mic-hint"]')).toContainText("Počujú ťa");
  expect(await page.evaluate(() => window.__gumCalls), "the first mic ON asks for the microphone").toBe(1);
  // The mic really reaches the hub, on the SAME session (a sender swap, never a rebuild).
  await expect.poll(async () => (await hubPhone("Kamera 2")).mic_active, { timeout: 10000 }).toBe(true);
  expect(await sessionsStarted(), "the session is NOT rebuilt for the mic").toBe(sessions);

  const micMeter = page.locator('[data-role="meter-mic"]');
  await expect(micMeter).toBeVisible();
  expectMoving(await meterSamples(page, "meter-mic", 3000), "own mic meter");
  await shot(page, testInfo, "phone-390x844-mic-on.png");

  // OFF: the track is disabled (silence on the wire), the meter goes away.
  await mic.click();
  await expect(mic).toHaveAttribute("data-muted", "true");
  await expect(mic).toContainText("Mikrofón vypnutý");
  await expect(micMeter).toBeHidden();
  await expect.poll(async () => (await hubPhone("Kamera 2")).mic_active, { timeout: 10000 }).toBe(false);

  // ON again: no second permission prompt and no new session.
  await mic.click();
  await expect(mic).toHaveAttribute("data-muted", "false");
  await expect.poll(async () => (await hubPhone("Kamera 2")).mic_active, { timeout: 10000 }).toBe(true);
  expect(await page.evaluate(() => window.__gumCalls)).toBe(1);

  // Another mic from the settings sheet: a fresh getUserMedia, swapped in place — no new session,
  // the connection stays up.
  await page.locator('[data-role="settings-open"]').click();
  const select = page.locator('[data-role="mic-select"]');
  await expect.poll(async () => select.locator("option").count()).toBeGreaterThan(2);
  const other = await select.locator("option").nth(2).getAttribute("value");
  await select.selectOption(other);
  await page.locator('[data-role="settings-close"]').click();
  await expect.poll(() => page.evaluate(() => window.__gumCalls)).toBe(2);
  await expect(page.locator('[data-role="conn"]')).toHaveAttribute("data-state", "connected");
  await expect(mic).toHaveAttribute("data-muted", "false");
  expectMoving(await meterSamples(page, "meter-mic", 2500), "own mic meter after a device change");
  expect(await sessionsStarted(), "a device change is a plain track swap").toBe(sessions);
  expect((await hubPhone("Kamera 2")).mic_active).toBe(true);

  expect(seen, "browser console must stay completely clean").toEqual([]);
});

test("a tap on the picture makes it fullscreen and a second tap returns", async ({ page }) => {
  const seen = watchConsole(page);
  await presetName(page, "Kamera 3");
  await page.goto("/");
  await expectConnected(page);

  const wrap = page.locator('[data-role="picture-wrap"]');
  await expect(page.locator('[data-role="picture"]')).toBeVisible({ timeout: 10000 });
  await expect(wrap).toHaveAttribute("data-fullscreen", "false");

  await wrap.click();
  await expect(wrap).toHaveAttribute("data-fullscreen", "true");
  const box = await wrap.boundingBox();
  expect(box && box.height, "fullscreen covers the whole screen height").toBeGreaterThanOrEqual(800);

  await wrap.click();
  await expect(wrap).toHaveAttribute("data-fullscreen", "false");
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

test("on iPhone Safari a tap on the picture opens the native video player (issue 1379)", async ({ page }) => {
  // iPhone Safari: no element Fullscreen API, only HTMLVideoElement.webkitEnterFullscreen (the
  // native player). Emulate exactly that shape and record the native-player call.
  await page.addInitScript(() => {
    delete Element.prototype.requestFullscreen;
    delete Element.prototype.webkitRequestFullscreen;
    window.__nativeFs = [];
    HTMLVideoElement.prototype.webkitEnterFullscreen = function () {
      window.__nativeFs.push({
        role: this.dataset.role,
        readyState: this.readyState,
        hasStream: !!this.srcObject,
      });
    };
  });
  const seen = watchConsole(page);
  await presetName(page, "Kamera 5");
  await page.goto("/");
  await expectConnected(page);

  const wrap = page.locator('[data-role="picture-wrap"]');
  await expect(page.locator('[data-role="picture"]')).toBeVisible({ timeout: 10000 });
  // The native video is armed from the picture before any tap (webkitEnterFullscreen needs its
  // metadata and must run inside the tap itself).
  await expect
    .poll(() => page.evaluate(() => {
      const v = document.querySelector('[data-role="picture-native"]');
      return v ? v.readyState : -1;
    }), { timeout: 10000 })
    .toBeGreaterThanOrEqual(1);

  await wrap.click();
  const calls = await page.evaluate(() => window.__nativeFs);
  expect(calls, "the tap opens the native player exactly once").toHaveLength(1);
  expect(calls[0].role).toBe("picture-native");
  expect(calls[0].hasStream, "the native video carries the live picture").toBe(true);
  expect(calls[0].readyState).toBeGreaterThanOrEqual(1);
  // The CSS overlay is NOT used when the native player took over.
  await expect(wrap).toHaveAttribute("data-fullscreen", "false");
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

test("a lost hub shows the reconnect state and the page reconnects with the mic state kept", async ({ page }, testInfo) => {
  test.setTimeout(90000);
  const seen = watchConsole(page);
  await presetName(page, "Kamera 4");
  await page.goto("/");
  await expectConnected(page);

  const mic = page.locator('[data-role="mic-toggle"]');
  await mic.click();
  await expect(mic).toHaveAttribute("data-muted", "false");
  await expect.poll(async () => (await hubPhone("Kamera 4")).mic_active, { timeout: 10000 }).toBe(true);

  const outageFrom = seen.length;
  await hub.stop("SIGKILL");
  const conn = page.locator('[data-role="conn"]');
  await expect(conn).toHaveAttribute("data-state", "reconnecting", { timeout: 15000 });
  await expect(conn).toContainText("Odpojené – skúšam znova");
  // Red the instant the state changes (no colour transition that would show green for a moment).
  expect(await conn.evaluate((e) => getComputedStyle(e).backgroundColor)).toBe("rgb(74, 20, 20)");
  // The mic stays ON but never claims "they hear you" while the session is down.
  await expect(page.locator('[data-role="mic-hint"]')).toHaveText("Zapnutý — čakám na spojenie");
  await expect(page.locator('[data-role="meter-in-state"]')).toHaveText("čakám…");
  await shot(page, testInfo, "phone-390x844-reconnecting.png");

  hub = await hubCtl.startHub();
  await expectConnected(page, 20000);
  const outageTo = seen.length;
  await expect(page.locator('[data-role="mic-hint"]')).toContainText("Počujú ťa");
  // The rebuilt session sends the mic that was ON, without a second permission prompt.
  await expect.poll(async () => (await hubPhone("Kamera 4") || {}).mic_active, { timeout: 10000 }).toBe(true);
  expect(await page.evaluate(() => window.__gumCalls), "no new permission prompt after a reconnect").toBe(1);
  expectCleanOutsideOutage(seen, outageFrom, outageTo);
});

// issue 36 (19.11.2026): the tunnel stalled without closing anything, the room audio stopped and the
// page kept showing "Pripojené" until the cameraman reloaded it. The page must notice the dead media
// by itself (its getStats watchdog) and rebuild the session.
test("a silent media stall with the session still up rebuilds the session on its own", async ({ page }) => {
  const seen = watchConsole(page);
  await presetName(page, "Kamera 2");
  await page.goto("/");
  await expectConnected(page);
  await page.waitForTimeout(1500); // the room audio flows (the hub sends every 20 ms, silence too)
  const before = await sessionsStarted();
  // The media stops arriving while every state still says "connected": the inbound packet count
  // freezes where it is.
  await page.evaluate(() => {
    const pc = currentPc();
    const real = pc.getStats.bind(pc);
    let frozen = null;
    pc.getStats = async () => {
      const r = await real();
      const out = new Map();
      r.forEach((v, k) => {
        if (v.type === "inbound-rtp") {
          if (frozen === null) frozen = v.packetsReceived;
          out.set(k, { ...v, packetsReceived: frozen });
        } else {
          out.set(k, v);
        }
      });
      return out;
    };
  });
  const conn = page.locator('[data-role="conn"]');
  await expect(conn, "the dead media is noticed within seconds").not.toHaveAttribute("data-state", "connected", {
    timeout: 8000,
  });
  await expectConnected(page);
  expect(await sessionsStarted(), "the page started a new session without a reload").toBeGreaterThan(before);
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

// issue 36: the measured outages lasted 9-17 s; a backoff that grows to 15 s kept the phone silent
// long after the network was back. After many failed attempts the page must still come back within
// the 4 s cap (plus the session's own start) once the hub is back.
test("a long outage reconnects within seconds of the hub coming back (capped backoff)", async ({ page }) => {
  test.setTimeout(90000);
  const seen = watchConsole(page);
  await presetName(page, "Kamera 3");
  await page.goto("/");
  await expectConnected(page);
  const outageFrom = seen.length;
  await hub.stop("SIGKILL");
  const conn = page.locator('[data-role="conn"]');
  await expect(conn).toHaveAttribute("data-state", "reconnecting", { timeout: 15000 });
  // 15 s down: 1 + 2 + 4 + 4 + 4 s of failed attempts, the backoff long at its cap.
  await page.waitForTimeout(15000);
  hub = await hubCtl.startHub();
  const t0 = Date.now();
  await expectConnected(page, 20000);
  const took = Date.now() - t0;
  expect(took, `back ${took} ms after the hub (the 4 s cap + ICE + DTLS)`).toBeLessThan(10000);
  expectCleanOutsideOutage(seen, outageFrom, seen.length);
});

test("the name is asked once and remembered", async ({ page }) => {
  const seen = watchConsole(page);
  await page.goto("/");

  const sheet = page.locator('[data-role="name-sheet"]');
  await expect(sheet).toBeVisible();
  // The connection does not wait for the name.
  await expectConnected(page);

  await page.locator('[data-role="name"]').fill("Kamera 9");
  await page.locator('[data-role="name-save"]').click();
  await expect(sheet).toBeHidden();
  await expect(page.locator('[data-role="name-value"]')).toHaveText("Kamera 9");
  await expect.poll(async () => (await hubPhone("Kamera 9") || {}).connected, { message: "the new name reaches the hub" }).toBe(true);

  await page.reload();
  await expectConnected(page);
  await expect(sheet).toBeHidden();
  await expect(page.locator('[data-role="name-value"]')).toHaveText("Kamera 9");
  // The new session offers with the remembered name (the old one left on pagehide).
  await expect
    .poll(async () => (await hubState()).webrtc.phones.filter((p) => p.connected).map((p) => p.display))
    .toEqual(["Kamera 9"]);
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

// Emulate a phone browser that blocks sound until the first touch: the spec-defined autoplay
// rejection (play() -> NotAllowedError) until the first TRUSTED tap/key. Automated Chromium never
// blocks on its own, and its navigator.userActivation already reads true on a fresh page under
// Playwright (probed 25.9.2026), so the gate is our own trusted-event flag. It also records any
// AudioContext created before the first touch — the page must not create one then (a real Chrome
// logs a warning for it).
async function emulateAutoplayBlocked(page) {
  await page.addInitScript(() => {
    window.__touched = false;
    for (const type of ["click", "touchend", "keydown"]) {
      document.addEventListener(
        type,
        (e) => {
          if (e.isTrusted) window.__touched = true;
        },
        true
      );
    }
    const realPlay = HTMLMediaElement.prototype.play;
    HTMLMediaElement.prototype.play = function () {
      if (!window.__touched) {
        return Promise.reject(new DOMException("play() needs a user gesture", "NotAllowedError"));
      }
      return realPlay.call(this);
    };
    window.__ctxBeforeGesture = 0;
    const RealCtx = window.AudioContext;
    window.AudioContext = function (...args) {
      if (!window.__touched) window.__ctxBeforeGesture += 1;
      return new RealCtx(...args);
    };
  });
}

test("when autoplay is blocked, one tap on 'Ťukni pre zvuk' turns the sound on", async ({ page }, testInfo) => {
  const seen = watchConsole(page);
  await presetName(page, "Kamera 6");
  await emulateAutoplayBlocked(page);
  await page.goto("/");
  await expectConnected(page);

  const layer = page.locator('[data-role="tap-for-sound"]');
  await expect(layer).toBeVisible();
  await expect(layer).toContainText("Ťukni pre zvuk");
  await shot(page, testInfo, "phone-390x844-tap-for-sound.png");

  expect(await page.evaluate(() => window.__ctxBeforeGesture), "no AudioContext before the first touch").toBe(0);

  await layer.click();
  await expect(layer).toBeHidden();
  const paused = await page.evaluate(() => document.querySelector('[data-role="remote-audio"]').paused);
  expect(paused, "the room audio plays after the tap").toBe(false);
  expectMoving(await withPulsedTone(() => meterSamples(page, "meter-in", 3000)), "incoming meter after the tap");
  expect(seen, "browser console must stay completely clean").toEqual([]);
});
