// @ts-check
// The phone page fetches the hub's TURN servers before it opens its session (issue 1453): a phone
// on mobile data needs a media relay, and the venue uplink is CGNAT. The REAL web client served by
// stub_hub.py, whose `/api/ice` mode is switched per test (`/__test/ice/<mode>`). quiet-phone.js
// records the configuration of every RTCPeerConnection the page builds and the page's offer
// (intercom#42: the native session to the hub's own WebRTC leg; the stub has no leg, so the offer
// is held, see that file). So a test sees exactly which ICE servers the page's PeerConnection got
// and that the session went ahead to its offer. The connected session itself, against the REAL hub
// (with the relay through a real TURN server), is webrtc.spec.js / webrtc-turn.spec.js. Most tests
// neutralise the service-worker registration; one runs the hung-hub case with the worker in
// control, the path a real installed phone takes. (Until 1.9.43 these ran against a Janus double.)
const path = require("path");
const { test, expect } = require("@playwright/test");
const { openControlledByWorker } = require("./picture-helpers");

// Before app.js: the service worker never registers (a test that wants it in control skips this).
async function neutraliseWorker(page) {
  await page.addInitScript(() => {
    if (navigator.serviceWorker) {
      Object.defineProperty(navigator.serviceWorker, "register", {
        value: () => new Promise(() => {}),
        configurable: true,
      });
    }
  });
}

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    try {
      localStorage.setItem("interkom.display", "Kamera 1");
    } catch (e) {
      // private mode -- the name sheet would then show and the session still starts.
    }
  });
  await page.addInitScript({ path: path.join(__dirname, "quiet-phone.js") });
});

test.afterEach(async ({ request }) => {
  await request.get("/__test/ice/off");
});

function watchConsole(page) {
  const seen = [];
  page.on("console", (msg) => seen.push(`${msg.type()}: ${msg.text()}`));
  page.on("pageerror", (err) => seen.push(`pageerror: ${err.message}`));
  return seen;
}

// The page's first offer: the session went ahead (it is posted once ICE gathering is done).
async function firstOffer(page, timeout = 15000) {
  await expect.poll(() => page.evaluate(() => window.__offers.length), { timeout }).toBeGreaterThan(0);
  return page.evaluate(() => window.__offers[0]);
}

// The ICE servers the page's first PeerConnection was built with (null = the browser's default).
async function pageIce(page) {
  await expect.poll(() => page.evaluate(() => window.__pcIce.length), { timeout: 15000 }).toBeGreaterThan(0);
  return page.evaluate(() => window.__pcIce[0]);
}

test("the hub's TURN servers reach the page's PeerConnection before the offer", async ({ page, request }) => {
  await neutraliseWorker(page);
  await request.get("/__test/ice/on");
  const seen = watchConsole(page);
  await page.goto("/");
  const offer = await firstOffer(page);
  expect(offer.display).toBe("Kamera 1");
  expect(offer.hasSdp).toBe(true);

  const ice = await pageIce(page);
  expect(ice).toEqual([
    {
      urls: ["stun:127.0.0.1:3479", "turn:127.0.0.1:3479?transport=udp"],
      username: "stub-user",
      credential: "stub-credential",
    },
  ]);
  const hits = await (await request.get("/__test/ice-hits")).json();
  expect(hits, "one /api/ice fetch per session").toBe(1);
  expect(seen, `console must be clean:\n${seen.join("\n")}`).toEqual([]);
});

test("a box without TURN keeps the browser's default ICE servers", async ({ page, request }) => {
  await neutraliseWorker(page);
  await request.get("/__test/ice/off");
  const seen = watchConsole(page);
  await page.goto("/");
  await firstOffer(page);
  expect(await pageIce(page), "turn=off never passes an empty list").toBeNull();
  expect(seen, `console must be clean:\n${seen.join("\n")}`).toEqual([]);
});

test("a hub that answers garbage still starts with the default ICE servers", async ({ page, request }) => {
  await neutraliseWorker(page);
  await request.get("/__test/ice/garbage");
  const seen = watchConsole(page);
  await page.goto("/");
  await firstOffer(page);
  expect(await pageIce(page)).toBeNull();
  expect(seen, `console must be clean:\n${seen.join("\n")}`).toEqual([]);
});

test("a hub that never answers /api/ice does not block the session", async ({ page, request }) => {
  await neutraliseWorker(page);
  await request.get("/__test/ice/hang");
  const seen = watchConsole(page);
  const t0 = Date.now();
  await page.goto("/");
  await firstOffer(page);
  const took = Date.now() - t0;
  // The stub holds the answer 12 s; the page gives up after 6 s and starts with the default.
  expect(took, `offered after ${took} ms`).toBeLessThan(10000);
  expect(await pageIce(page)).toBeNull();
  expect(seen, `console must be clean:\n${seen.join("\n")}`).toEqual([]);
});

test("with the service worker in control a hung /api/ice still starts the session with a clean console", async ({ page, request }) => {
  await request.get("/__test/ice/off");
  await openControlledByWorker(page);
  await request.get("/__test/ice/hang");
  const seen = watchConsole(page);
  const t0 = Date.now();
  await page.reload();
  const controlled = await page.evaluate(() => !!navigator.serviceWorker.controller);
  expect(controlled, "the reloaded page is controlled by the worker").toBe(true);
  await firstOffer(page);
  const took = Date.now() - t0;
  expect(took, `offered after ${took} ms`).toBeLessThan(10000);
  expect(seen, `console must be clean:\n${seen.join("\n")}`).toEqual([]);
});
