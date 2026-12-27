// @ts-check
// The in-hub WebRTC phone leg end to end (intercom#42): the REAL web client against the REAL
// intercom-hub binary with `adapter = "webrtc"` (webrtc.toml, started and stopped here through
// webrtc-hub.js). The page talks to the hub's own WebRTC endpoint with a native RTCPeerConnection
// (the only transport since Janus was removed in 1.9.43). Two Chromium pages are two phones with
// Chromium's fake microphone; a VBAN tone sent into the hub is the cutter's voice.
const fs = require("fs");
const path = require("path");
const { test, expect } = require("@playwright/test");
const hubCtl = require("./webrtc-hub");
const { startTone } = require("./vban-tone");

let hub = null;

test.beforeAll(async () => {
  hubCtl.renderConfig();
  hub = await hubCtl.startHub();
});

test.afterAll(async () => {
  if (hub) await hub.stop();
});

// Before app.js: the service worker never registers (the phone.spec.js pattern) and the name is
// preset, so the name sheet does not cover the page.
async function preparePage(page, name) {
  await page.addInitScript((n) => {
    if (navigator.serviceWorker) {
      Object.defineProperty(navigator.serviceWorker, "register", {
        value: () => new Promise(() => {}),
        configurable: true,
      });
    }
    try {
      localStorage.setItem("interkom.display", n);
    } catch (e) {
      // private mode: the name sheet would show and the test fail loudly.
    }
  }, name);
}

function watchConsole(page) {
  const seen = [];
  page.on("console", (msg) => seen.push(`${msg.type()}: ${msg.text()}`));
  page.on("pageerror", (err) => seen.push(`pageerror: ${err.message}`));
  return seen;
}

async function expectConnected(page, timeout = 15000) {
  const conn = page.locator('[data-role="conn"]');
  await expect(conn).toHaveAttribute("data-state", "connected", { timeout });
  await expect(conn).toContainText("Pripojené");
}

// The highest level a meter showed while sampling it every 100 ms for `ms`.
async function meterMax(page, role, ms) {
  const loc = page.locator(`[data-role="${role}"]`);
  let max = -120;
  const end = Date.now() + ms;
  while (Date.now() < end) {
    max = Math.max(max, Number(await loc.getAttribute("data-db")));
    await page.waitForTimeout(100);
  }
  return max;
}

// The meter falls at 30 dB/s (app.js METER_RELEASE_DB_PER_S), so "quiet" is: it reaches the
// silence floor, then STAYS there for the whole window (reading it at once raced the release).
async function expectQuiet(page, role, ms, message) {
  const loc = page.locator(`[data-role="${role}"]`);
  await expect
    .poll(async () => Number(await loc.getAttribute("data-db")), { message: `${message}: reaches silence`, timeout: 10000 })
    .toBeLessThan(-70);
  expect(await meterMax(page, role, ms), `${message}: stays silent`).toBeLessThan(-70);
}

async function hubState() {
  const r = await fetch(`${hubCtl.BASE_URL}/api/state`);
  return r.json();
}

// intercom#36: the hub's journal lines naming `display` and containing `what` (ANSI stripped).
function hubLines(display, what) {
  return fs
    .readFileSync(path.join(hubCtl.RUN_DIR, "hub.log"), "utf8")
    .replace(/\x1b\[[0-9;]*m/g, "")
    .split("\n")
    .filter((l) => l.includes(what) && l.includes(`display=${display} `));
}

// The one `webrtc: phone back` line of `display` (the page's report of why it was gone).
async function phoneBack(display) {
  await expect
    .poll(() => hubLines(display, "webrtc: phone back").length, {
      message: `the hub logged why ${display} was gone`,
      timeout: 10000,
    })
    .toBe(1);
  return hubLines(display, "webrtc: phone back")[0];
}

// The query of every DELETE (the end of a session) `page` sends from now on.
function leavesOf(page) {
  const out = [];
  page.on("request", (r) => {
    if (r.method() === "DELETE") out.push(new URL(r.url()).search);
  });
  return out;
}

function num(line, field) {
  const m = line.match(new RegExp(`${field}=(\\d+)`));
  return m ? Number(m[1]) : NaN;
}

test("two phones: each hears the cutter's tone, and A's mic reaches B but never A itself", async ({ browser }) => {
  // The ICE-quiet drop alone takes ~25 s (str0m's 15 s ICE-lite pair timeout + the hub's 10 s ICE
  // grace, polled for up to 40 s); the steps before it take ~30 s.
  test.setTimeout(120000);
  const ctxA = await browser.newContext();
  const ctxB = await browser.newContext();
  const a = await ctxA.newPage();
  const b = await ctxB.newPage();
  const seenA = watchConsole(a);
  const seenB = watchConsole(b);
  await preparePage(a, "Kamera A");
  await preparePage(b, "Kamera B");
  await a.goto("/");
  await b.goto("/");
  await expectConnected(a);
  await expectConnected(b);

  // The hub really carries two phones, by name, on its own WebRTC leg.
  await expect
    .poll(async () => {
      const st = await hubState();
      return (st.webrtc && st.webrtc.phones.filter((p) => p.connected).map((p) => p.display).sort()) || [];
    })
    .toEqual(["Kamera A", "Kamera B"]);

  // Quiet room: nobody talks, both incoming meters sit at silence.
  await expectQuiet(a, "meter-in", 1500, "A in a quiet room");
  await expectQuiet(b, "meter-in", 1500, "B in a quiet room");

  // The cutter's voice (a VBAN tone into the hub) reaches BOTH phones.
  const stopTone = startTone({ port: hubCtl.VBAN_PORT, stream: "prog", channels: 1, hz: 997 });
  try {
    await expect(a.locator('[data-role="meter-in"]')).toHaveAttribute("data-active", "true", { timeout: 10000 });
    await expect(b.locator('[data-role="meter-in"]')).toHaveAttribute("data-active", "true", { timeout: 10000 });
    await expect(a.locator('[data-role="meter-in-state"]')).toHaveText("hovorí");
  } finally {
    stopTone();
  }
  await expect(a.locator('[data-role="meter-in"]')).toHaveAttribute("data-active", "false", { timeout: 10000 });
  await expect(b.locator('[data-role="meter-in"]')).toHaveAttribute("data-active", "false", { timeout: 10000 });

  // A turns the mic on: B hears A (Chromium's fake microphone), A never hears itself (N-1).
  // First A's meter must have released the tone fully, so what it shows after is A's own room.
  await expectQuiet(a, "meter-in", 500, "A before its mic goes on");
  const micA = a.locator('[data-role="mic-toggle"]');
  await micA.click();
  await expect(micA).toHaveAttribute("data-muted", "false");
  await expect(a.locator('[data-role="mic-hint"]')).toContainText("Počujú ťa");
  expect(await meterMax(b, "meter-in", 4000), "B hears A's mic").toBeGreaterThan(-50);
  expect(await meterMax(a, "meter-in", 3000), "A never hears its own mic").toBeLessThan(-70);
  await expect
    .poll(async () => {
      const st = await hubState();
      const pa = st.webrtc.phones.find((p) => p.display === "Kamera A");
      return pa && pa.mic_active;
    })
    .toBe(true);

  // Mic OFF = the track is disabled, no renegotiation: B's incoming goes quiet again.
  await micA.click();
  await expect(micA).toHaveAttribute("data-muted", "true");
  await expect(b.locator('[data-role="meter-in"]')).toHaveAttribute("data-active", "false", { timeout: 10000 });
  await expectQuiet(b, "meter-in", 2000, "B after A's mic OFF");

  // A renames itself: the hub shows the new name.
  await a.locator('[data-role="settings-open"]').click();
  await a.locator('[data-role="name-change"]').click();
  await a.locator('[data-role="name"]').fill("Kamera 7");
  await a.locator('[data-role="name-form"] button[type="submit"]').click();
  await expect
    .poll(async () => (await hubState()).webrtc.phones.map((p) => p.display).sort())
    .toEqual(["Kamera 7", "Kamera B"]);

  expect(seenA, "browser console must stay completely clean").toEqual([]);
  expect(seenB, "browser console must stay completely clean").toEqual([]);

  // Leaving the page frees its slot at once (pagehide -> DELETE /api/phone/<id>; by navigation, see
  // phone.spec.js's afterEach) ...
  await b.goto("about:blank");
  await expect.poll(async () => (await hubState()).webrtc.phones.map((p) => p.display)).toEqual(["Kamera 7"]);
  await ctxB.close();
  // ... and a phone that vanishes without a word is dropped by the hub once its ICE stayed quiet
  // past the grace (intercom#42: 15 s to Disconnected + the 10 s ICE grace = ~25 s).
  // The renderer is crashed, so no pagehide, no DELETE and no DTLS close reach the hub: only the
  // missing STUN checks do (closing the context would fire pagehide -> DELETE).
  const cdp = await ctxA.newCDPSession(a);
  // Page.crash never answers (its target is gone), so it is not awaited: the hub sees the
  // phone's checks stop.
  cdp.send("Page.crash").catch(() => {});
  await expect.poll(async () => (await hubState()).webrtc.phones.length, { timeout: 40000 }).toBe(0);
  // The hub logs with ANSI colours (field names styled): stripped before matching `grace_ms=`.
  const hubLog = fs
    .readFileSync(path.join(hubCtl.RUN_DIR, "hub.log"), "utf8")
    .replace(/\x1b\[[0-9;]*m/g, "")
    .split("\n");
  const ended = hubLog.filter((l) => l.includes("phone session ended") && l.includes("Kamera 7"));
  expect(ended.length, ended.join("\n")).toBe(1);
  expect(ended[0], "dropped by ICE, not by a leave").toContain('"ICE disconnected"');
  // ... only after the ICE grace ran out (intercom#42): kept first, then ended with grace_ms.
  const kept = hubLog.filter((l) => l.includes("keeping the session for the grace") && l.includes("Kamera 7"));
  expect(kept.length, kept.join("\n")).toBe(1);
  expect(ended[0], "ended once its grace ran out").toMatch(/grace_ms=(\d+)/);
  expect(Number(ended[0].match(/grace_ms=(\d+)/)[1]), "the whole 10 s grace").toBeGreaterThanOrEqual(10000);
  await ctxA.close();
});

// intercom#36/#42, the event of 22.11.2026: an iPhone (iOS 18.7, Brave) lost the audio whenever it
// was locked or switched away; the hub dropped it ("ICE disconnected"), and back on the page it
// stayed "Pripojené" over silence until the cameraman reloaded it, 11 times in a morning. WebKit
// reports the dead pair only ~30 s later, and a browser without an inbound audio stats entry left
// the media watchdog blind. Coming back must check the audio AT ONCE and rebuild a dead session.
async function sessionsStarted() {
  return (await hubState()).webrtc.sessions_started;
}

async function blindStats(page) {
  // The browser reports no inbound audio entry (the Brave/WebKit case): the watchdog cannot see.
  await page.evaluate(() => {
    const pc = currentPc();
    const real = pc.getStats.bind(pc);
    pc.getStats = async () => {
      const r = await real();
      const out = new Map();
      r.forEach((v, k) => {
        if (v.type !== "inbound-rtp") out.set(k, v);
      });
      return out;
    };
  });
}

test("coming back to the page after a while rebuilds a session whose audio cannot be confirmed", async ({ page }) => {
  const seen = watchConsole(page);
  await preparePage(page, "Kamera 5");
  await page.goto(`${hubCtl.BASE_URL}/`);
  await expectConnected(page);
  const before = await sessionsStarted();
  const leaves = leavesOf(page);
  await blindStats(page);
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { value: "hidden", configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.waitForTimeout(6000);
  expect(await sessionsStarted(), "nothing rebuilds while the page is away").toBe(before);
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { value: "visible", configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await expect
    .poll(sessionsStarted, { message: "back on the page: a fresh session at once", timeout: 3000 })
    .toBeGreaterThan(before);
  await expectConnected(page);
  // intercom#36: the page says it gave the old session up. The hub's own line is tested in
  // webrtc_ice_grace_42.rs: here the media path works, so the browser's DTLS close may win.
  expect(leaves).toEqual(["?gave_up=true"]);
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

test("a page the phone froze (a gap in its own clock) rebuilds a session whose audio cannot be confirmed", async ({ page }) => {
  const seen = watchConsole(page);
  await preparePage(page, "Kamera 6");
  await page.goto(`${hubCtl.BASE_URL}/`);
  await expectConnected(page);
  const before = await sessionsStarted();
  await blindStats(page);
  // iOS can freeze a page without a visibility event: the next timer tick finds 20 s missing.
  await page.evaluate(() => {
    const real = Date.now.bind(Date);
    Date.now = () => real() + 20000;
  });
  await expect
    .poll(sessionsStarted, { message: "after the freeze: a fresh session at once", timeout: 4000 })
    .toBeGreaterThan(before);
  await expectConnected(page);
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

// Review of PR #50: the check must KEEP a session whose audio still flows (real stats).
test("coming back to the page keeps a session whose audio still flows", async ({ page }) => {
  const seen = watchConsole(page);
  await preparePage(page, "Kamera 1");
  await page.goto(`${hubCtl.BASE_URL}/`);
  await expectConnected(page);
  const before = await sessionsStarted();
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { value: "hidden", configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.waitForTimeout(6000);
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { value: "visible", configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.waitForTimeout(3000); // the probe's 1.2 s, with margin
  expect(await sessionsStarted(), "a live session is kept").toBe(before);
  // A freeze (a gap in the page's own clock) with live audio keeps it too.
  await page.evaluate(() => {
    const real = Date.now.bind(Date);
    Date.now = () => real() + 20000;
  });
  await page.waitForTimeout(3500);
  expect(await sessionsStarted(), "a live session survives a freeze").toBe(before);
  await expectConnected(page);
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

test("killing the hub and starting it again reconnects the page by itself", async ({ page }) => {
  test.setTimeout(90000);
  const seen = watchConsole(page);
  await preparePage(page, "Kamera R");
  await page.goto("/");
  await expectConnected(page);

  const conn = page.locator('[data-role="conn"]');
  const outageFrom = seen.length;
  await hub.stop("SIGKILL");
  await expect(conn, "the dead hub is noticed within seconds").toHaveAttribute("data-state", "reconnecting", {
    timeout: 15000,
  });
  await page.waitForTimeout(3000); // a few failed attempts against the dead hub
  hub = await hubCtl.startHub();
  // Back by itself: the 1 -> 4 s backoff brings it in within seconds, no reload.
  await expectConnected(page, 20000);
  // The outage ends once the page is connected again: a request refused just before the hub
  // answered may still be logged after startHub resolved.
  const outageTo = seen.length;

  // And the audio flows again.
  const stopTone = startTone({ port: hubCtl.VBAN_PORT, stream: "prog", channels: 1, hz: 997 });
  try {
    await expect(page.locator('[data-role="meter-in"]')).toHaveAttribute("data-active", "true", { timeout: 10000 });
  } finally {
    stopTone();
  }
  await expect
    .poll(async () => (await hubState()).webrtc.phones.filter((p) => p.connected).map((p) => p.display))
    .toEqual(["Kamera R"]);
  // intercom#36: the page tried while visible and the hub did not answer: the hub's side.
  const back = await phoneBack("Kamera R");
  expect(back).toContain('cause="hub_unreachable"');
  expect(num(back, "failed_offers"), back).toBeGreaterThanOrEqual(1);
  expect(back, "a restarted hub knows no claim: a fresh session").not.toContain("reconnect_of");

  // While the hub was DOWN the browser itself logs its network line for each refused request
  // (network class, never a JS error). Outside that
  // window nothing at all.
  const outside = [...seen.slice(0, outageFrom), ...seen.slice(outageTo)];
  expect(outside, "browser console must stay clean outside the outage").toEqual([]);
  const during = seen.slice(outageFrom, outageTo);
  for (const line of during) {
    expect(line, "only the browser's own network lines while the hub is down").toMatch(
      /^error: Failed to load resource: net::ERR_CONNECTION_REFUSED$/
    );
  }
});

// intercom#36 (owner 6.12.2026): a phone must stay awake while connected, tell the OS it plays
// media, and a cameraman must SEE and HEAR at once that the intercom is gone.
test("a connected phone stays awake; a lost session turns the screen red and sounds the alarm until it is back", async ({ page }) => {
  test.setTimeout(90000);
  const seen = watchConsole(page);
  await preparePage(page, "Kamera W");
  // The OS wake lock is the browser's, not ours: record the page's requests and let the test
  // release a lock the way the browser does when the page is hidden.
  await page.addInitScript(() => {
    window.__wake = { requests: 0, live: [] };
    Object.defineProperty(navigator, "wakeLock", {
      configurable: true,
      value: {
        request(type) {
          window.__wake.requests += 1;
          const listeners = [];
          const lock = {
            type,
            released: false,
            addEventListener: (ev, fn) => ev === "release" && listeners.push(fn),
            release() {
              lock.released = true;
              listeners.forEach((fn) => fn());
              return Promise.resolve();
            },
          };
          window.__wake.live.push(lock);
          return Promise.resolve(lock);
        },
      },
    });
  });
  await page.goto(`${hubCtl.BASE_URL}/`);
  await expectConnected(page);
  const body = page.locator("body");
  await expect(body, "connected: the screen is held awake").toHaveAttribute("data-wake-lock", "on");
  await expect(body, "connected: the OS is told the intercom plays").toHaveAttribute("data-media-session", "playing");
  expect(await page.evaluate(() => navigator.mediaSession.playbackState)).toBe("playing");
  // A real tap lets the page make sound (the alarm needs a running AudioContext).
  await page.locator('[data-role="conn"]').click();

  // Hidden: the browser drops the lock; back on the page the page asks again.
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { value: "hidden", configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
    window.__wake.live.forEach((l) => l.release());
  });
  await expect(body).toHaveAttribute("data-wake-lock", "off");
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { value: "visible", configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await expect(body, "back on the page: awake again").toHaveAttribute("data-wake-lock", "on");
  expect(await page.evaluate(() => window.__wake.requests)).toBe(2);
  await expectConnected(page);

  const lost = page.locator('[data-role="conn-lost"]');
  await expect(lost).toBeHidden();
  const outageFrom = seen.length;
  await hub.stop("SIGKILL");
  await expect(lost, "the loss is shown full screen").toBeVisible({ timeout: 25000 });
  await expect(body, "and sounded").toHaveAttribute("data-lost-alarms", "1");
  await expect(body, "the OS is told nothing plays").toHaveAttribute("data-media-session", "paused");
  await expect(body, "a lost session never keeps the phone awake").toHaveAttribute("data-wake-lock", "off");
  expect(await page.evaluate(() => window.__wake.live.every((l) => l.released))).toBe(true);
  // A tap on the red layer tries at once (the hub is still down: it stays red, one alarm only).
  await lost.click();
  await page.waitForTimeout(2000);
  await expect(lost).toBeVisible();
  await expect(body).toHaveAttribute("data-lost-alarms", "1");

  hub = await hubCtl.startHub();
  await expectConnected(page, 20000);
  const outageTo = seen.length;
  await expect(lost, "back: the red layer goes away by itself").toBeHidden();
  await expect(body).toHaveAttribute("data-media-session", "playing");
  await expect(body, "connected again: awake again").toHaveAttribute("data-wake-lock", "on");

  // Review of PR #61: a loss the page heals by itself (here a rebuild against a live hub, like
  // the ICE grace or a return to the page) never flashes red and never sounds.
  await page.evaluate(() => scheduleReconnect());
  await expectConnected(page);
  await page.waitForTimeout(9000); // past LOST_LAYER_DELAY_MS
  await expect(lost).toBeHidden();
  await expect(body, "no second alarm").toHaveAttribute("data-lost-alarms", "1");

  const outside = [...seen.slice(0, outageFrom), ...seen.slice(outageTo)];
  expect(outside, "browser console must stay clean outside the outage").toEqual([]);
  for (const line of seen.slice(outageFrom, outageTo)) {
    expect(line, "only the browser's own network lines while the hub is down").toMatch(
      /^error: Failed to load resource: net::ERR_CONNECTION_REFUSED$/
    );
  }
});

// intercom#36 (owner 7.12.2026): every reconnect tells the hub WHY the phone was gone, so each
// outage of an event is classified phone-side vs network / hub (scripts/phone_report.py).
test("a page hidden long enough to lose its session reports it on the reconnect: phone side", async ({ page }) => {
  const seen = watchConsole(page);
  await preparePage(page, "Kamera H");
  await page.goto(`${hubCtl.BASE_URL}/`);
  await expectConnected(page);
  const oldId = (await hubState()).webrtc.phones.find((p) => p.display === "Kamera H").id;
  await blindStats(page);
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { value: "hidden", configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.waitForTimeout(6000);
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { value: "visible", configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await expectConnected(page);
  const back = await phoneBack("Kamera H");
  expect(back).toContain('cause="hidden"');
  expect(back).toContain('trigger="resume_probe"');
  expect(back, "its own earlier session").toContain(`reconnect_of="${oldId}"`);
  expect(num(back, "hidden_ms"), back).toBeGreaterThanOrEqual(5500);
  expect(num(back, "away_ms"), back).toBeGreaterThanOrEqual(num(back, "hidden_ms"));
  expect(back).toContain("reload=false");
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

// The page's `POST /api/phone/<id>/page` messages: [full id, visible, seq, status].
function pageMessages(page) {
  const told = [];
  page.on("response", (r) => {
    const m = /\/api\/phone\/([0-9a-f]{32})\/page$/.exec(r.url());
    if (!m) return;
    const { visible, seq } = JSON.parse(r.request().postData());
    told.push([m[1], visible, seq, r.status()]);
  });
  return told;
}

async function setVisibility(page, state) {
  await page.evaluate((value) => {
    Object.defineProperty(document, "visibilityState", { value, configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  }, state);
}

// The page's newest PeerConnection says `state` (null = its real one again).
async function forceConnectionState(page, state) {
  await page.evaluate((value) => {
    const pc = window.__pcs[window.__pcs.length - 1];
    if (value) Object.defineProperty(pc, "connectionState", { value, configurable: true });
    else delete pc.connectionState;
    pc.dispatchEvent(new Event("connectionstatechange"));
  }, state);
}

async function keepPeerConnections(page) {
  await page.addInitScript(() => {
    window.__pcs = [];
    const Real = window.RTCPeerConnection;
    window.RTCPeerConnection = class extends Real {
      constructor(...a) {
        super(...a);
        window.__pcs.push(this);
      }
    };
  });
}

async function idOf(display) {
  return (await hubState()).webrtc.phones.find((p) => p.display === display)?.id;
}

// The next test's phone needs the slot (webrtc.toml has 4): leave the hub, as phone.spec.js does.
async function leave(page, display) {
  await page.goto("about:blank");
  await expect.poll(() => idOf(display)).toBeUndefined();
}

test("a page tells the hub at once when it is hidden and when it is back", async ({ page }) => {
  const seen = watchConsole(page);
  await preparePage(page, "Kamera P");
  const told = pageMessages(page);
  await page.goto(`${hubCtl.BASE_URL}/`);
  await expectConnected(page);
  await expect.poll(() => told.length, "each session starts with the page's state").toBe(1);
  const id = await idOf("Kamera P");
  await setVisibility(page, "hidden");
  await expect.poll(() => told.length).toBe(2);
  await setVisibility(page, "visible");
  await expect.poll(() => told.length).toBe(3);
  expect(told.every(([full]) => full.startsWith(id))).toBe(true);
  expect(told.map(([, visible, seq, status]) => [visible, seq, status])).toEqual([
    [true, 1, 204],
    [false, 2, 204],
    [true, 3, 204],
  ]);
  expect(seen, "browser console must stay completely clean").toEqual([]);
  await leave(page, "Kamera P");
});

test("a page back during a short ICE gap tells the hub it is visible, in the gap and after it", async ({ page }) => {
  const seen = watchConsole(page);
  await keepPeerConnections(page);
  await preparePage(page, "Kamera G");
  const told = pageMessages(page);
  const states = () => told.map(([, visible]) => visible);
  await page.goto(`${hubCtl.BASE_URL}/`);
  await expectConnected(page);
  await setVisibility(page, "hidden");
  await expect.poll(states).toEqual([true, false]);
  await forceConnectionState(page, "disconnected");
  await setVisibility(page, "visible");
  await expect.poll(states, "in the gap").toEqual([true, false, true]);
  await forceConnectionState(page, null);
  await expect.poll(states, "healed: told again, the gap may have eaten it").toEqual([true, false, true, true]);
  expect(new Set(told.map(([full]) => full)).size, "the same session").toBe(1);
  expect(seen, "browser console must stay completely clean").toEqual([]);
  await leave(page, "Kamera G");
});

test("a session built while the page is hidden is told as hidden", async ({ page }) => {
  const seen = watchConsole(page);
  await keepPeerConnections(page);
  await preparePage(page, "Kamera B2");
  const told = pageMessages(page);
  await page.goto(`${hubCtl.BASE_URL}/`);
  await expectConnected(page);
  await setVisibility(page, "hidden");
  await expect.poll(() => told.length).toBe(2);
  await forceConnectionState(page, "failed");
  await expect.poll(() => told.length, { timeout: 15000 }).toBe(3);
  expect(told[2][0], "a new session").not.toBe(told[1][0]);
  expect(told[2][1]).toBe(false);
  expect(seen, "browser console must stay completely clean").toEqual([]);
  await leave(page, "Kamera B2");
});

test("a message about the page that got lost or refused on the way is sent again", async ({ page }) => {
  const seen = watchConsole(page);
  await preparePage(page, "Kamera L");
  const told = pageMessages(page);
  let hidden = 0;
  await page.route("**/api/phone/*/page", (route) => {
    if (JSON.parse(route.request().postData()).visible) return route.continue();
    hidden++;
    if (hidden === 1) return route.abort();
    if (hidden === 2) return route.fulfill({ status: 502, body: "bad gateway" }); // the tunnel's own
    return route.continue();
  });
  await page.goto(`${hubCtl.BASE_URL}/`);
  await expectConnected(page);
  await setVisibility(page, "hidden");
  await expect
    .poll(() => told.map(([, visible, seq, status]) => [visible, seq, status]), { timeout: 10000 })
    .toEqual([
      [true, 1, 204],
      [false, 2, 502],
      [false, 2, 204],
    ]);
  expect(seen, "only the browser's own lines about the two lost tries").toEqual([
    expect.stringMatching(/^error: Failed to load resource: net::ERR_FAILED$/),
    expect.stringMatching(/^error: Failed to load resource: .*502/),
  ]);
  await leave(page, "Kamera L");
});

test("a page that went offline reports the network on the reconnect", async ({ page, context }) => {
  test.setTimeout(60000);
  const seen = watchConsole(page);
  await preparePage(page, "Kamera N");
  await page.goto(`${hubCtl.BASE_URL}/`);
  await expectConnected(page);
  const outageFrom = seen.length;
  await context.setOffline(true);
  // The session breaks while offline (the page rebuilds it; its offers cannot reach the hub).
  await page.evaluate(() => scheduleReconnect());
  await expect(page.locator('[data-role="conn"]')).toHaveAttribute("data-state", "reconnecting");
  await page.waitForTimeout(3000);
  await context.setOffline(false);
  await expectConnected(page, 20000);
  const outageTo = seen.length;
  const back = await phoneBack("Kamera N");
  expect(back).toContain('cause="network"');
  // The episode starts at the first offer the hub did not take (the test's own rebuild is not
  // a loss the page saw); the offline span counts from there.
  expect(back).toContain('trigger="offer_failed"');
  expect(num(back, "offline_ms"), back).toBeGreaterThanOrEqual(1000);
  expect(num(back, "away_ms"), back).toBeGreaterThanOrEqual(num(back, "offline_ms"));
  expect(num(back, "net_changes"), back).toBeGreaterThanOrEqual(1);
  expect(num(back, "failed_offers"), back).toBeGreaterThanOrEqual(1);
  // A visible return that keeps the live session reports nothing new.
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { value: "hidden", configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.waitForTimeout(1000);
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { value: "visible", configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.waitForTimeout(2000);
  // ... so the next rebuild (the test's own, which the page does not count as a loss) carries no
  // report: had the kept return left its hidden episode open, this offer would report "hidden".
  const started = await sessionsStarted();
  await page.evaluate(() => scheduleReconnect());
  await expect.poll(sessionsStarted, { timeout: 10000 }).toBeGreaterThan(started);
  await expectConnected(page);
  await page.waitForTimeout(1000);
  expect(hubLines("Kamera N", "webrtc: phone back").length, "nothing was lost: no report").toBe(1);

  const outside = [...seen.slice(0, outageFrom), ...seen.slice(outageTo)];
  expect(outside, "browser console must stay clean outside the offline window").toEqual([]);
  for (const line of seen.slice(outageFrom, outageTo)) {
    expect(line, "only the browser's own network lines while offline").toMatch(
      /^error: Failed to load resource: net::ERR_INTERNET_DISCONNECTED$/
    );
  }
});

// intercom#36, event of 27.12.2026: a phone came back after 65 minutes with a fresh page and could
// say nothing about how the old one ended. The old page's last sign of life now goes with the fresh
// page's first offers, however long ago it was (up to an event day).
async function lastPage(display, count) {
  await expect.poll(() => hubLines(display, "webrtc: phone last page").length, { timeout: 10000 }).toBe(count);
  return hubLines(display, "webrtc: phone last page")[count - 1];
}

test("a fresh page tells how the old one ended: just gone over an hour ago, or closed", async ({ context }) => {
  test.setTimeout(90000);
  const phone = async () => {
    const page = await context.newPage();
    const seen = watchConsole(page);
    await preparePage(page, "Kamera S");
    return { page, seen };
  };
  const first = await phone();
  await first.page.goto(`${hubCtl.BASE_URL}/`);
  await expectConnected(first.page);
  const id1 = await idOf("Kamera S");
  expect(hubLines("Kamera S", "webrtc: phone last page"), "a first visit has no old page").toEqual([]);
  // The page's own record a second later: visible, online, connected, not closed.
  await expect
    .poll(() => first.page.evaluate(() => JSON.parse(localStorage.getItem("interkom.alive")).connected))
    .toBe(true);
  const alive = await first.page.evaluate(() => localStorage.getItem("interkom.alive"));
  const leaves = leavesOf(first.page);
  await first.page.goto("about:blank");
  await expect.poll(() => idOf("Kamera S")).toBeUndefined();
  expect(leaves, "a closed page gives nothing up").toEqual([""]);

  // The same record as if the page had simply stopped 65 minutes ago (no pagehide).
  const second = await phone();
  await second.page.route("**/api/phone/offer", (route) => route.abort()); // cannot connect yet
  await second.page.addInitScript((raw) => {
    if (location.protocol === "about:" || sessionStorage.getItem("aged")) return;
    sessionStorage.setItem("aged", "1");
    const old = JSON.parse(raw);
    old.t = Date.now() - 65 * 60 * 1000;
    localStorage.setItem("interkom.alive", JSON.stringify(old));
  }, alive);
  await second.page.goto(`${hubCtl.BASE_URL}/`);
  await second.page.waitForTimeout(1500); // its own ticks have replaced the record
  await second.page.unroute("**/api/phone/offer");
  await second.page.reload(); // the cameraman reloads a page that does not connect
  await expectConnected(second.page);
  const gone = await lastPage("Kamera S", 1);
  expect(gone).toContain(`last_phone="${id1}"`);
  expect(num(gone, "age_ms"), gone).toBeGreaterThanOrEqual(65 * 60 * 1000);
  expect(num(gone, "age_ms"), gone).toBeLessThan(67 * 60 * 1000);
  for (const want of ["online=true", "connected=true", "closed=false"]) expect(gone).toContain(want);
  expect(gone, "it was visible").not.toContain("hidden_ms");
  const id2 = await idOf("Kamera S");
  await second.page.goto("about:blank"); // closed on purpose
  await expect.poll(() => idOf("Kamera S")).toBeUndefined();

  const third = await phone();
  await third.page.goto(`${hubCtl.BASE_URL}/`);
  await expectConnected(third.page);
  const closed = await lastPage("Kamera S", 2);
  for (const want of [`last_phone="${id2}"`, "connected=true", "closed=true"]) expect(closed).toContain(want);
  expect(closed, "the browser hides a page after it is closed: not a hidden phase").not.toContain("hidden_ms");
  expect(hubLines("Kamera S", "webrtc: phone back"), "neither is a comeback with a cause").toEqual([]);
  expect([...first.seen, ...third.seen], "browser console must stay completely clean").toEqual([]);
  for (const l of second.seen) {
    expect(l, "only the browser's own lines about the refused offers").toMatch(
      /^error: Failed to load resource: net::ERR_FAILED$/
    );
  }
  await leave(third.page, "Kamera S");
});
