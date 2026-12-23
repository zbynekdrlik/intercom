// @ts-check
// The cutter's picture in the phone's own call (intercom#103): the REAL page, the REAL hub and a real
// H.264 stream (picture-hub.js). In Chromium and in WebKit, the iPhone's engine, with the PWA's
// service worker in control as on an installed phone. Every test asserts a clean console.
const { test, expect } = require("@playwright/test");
const hubCtl = require("./picture-hub");
const { openControlledByWorker } = require("./worker");

let hub = null;
let picture = null;

test.beforeAll(async () => {
  hubCtl.renderConfig();
  hub = await hubCtl.startHub();
});

test.afterAll(async () => {
  if (hub) await hub.stop();
});

test.beforeEach(async ({ page }) => {
  picture = hubCtl.startPicture();
  await page.addInitScript(() => localStorage.setItem("interkom.display", "Kamera 8"));
});

// The phone leaves the hub (pagehide), so its slot is free for the next test.
test.afterEach(async ({ page }) => {
  await page.goto("about:blank");
  await picture.stop();
});

function watchConsole(page) {
  const seen = [];
  page.on("console", (msg) => seen.push(`${msg.type()}: ${msg.text()}`));
  page.on("pageerror", (err) => seen.push(`pageerror: ${err.message}`));
  return seen;
}

const video = (page) => page.locator('[data-role="picture"]');
const placeholder = (page) => page.locator('[data-role="picture-placeholder"]');

async function expectPicture(page) {
  await expect(video(page), "the picture moves").toHaveAttribute("data-live", "true", { timeout: 20000 });
  await expect(placeholder(page)).toBeHidden();
}

// The colours of the picture's middle over `ms`, one letter each. Read from what is on the screen:
// a canvas draws nothing of a stream's video in Playwright's headless WebKit.
async function coloursSeen(page, ms) {
  const seen = new Set();
  const end = Date.now() + ms;
  while (Date.now() < end) {
    const shot = (await page.locator('[data-role="picture-wrap"]').screenshot()).toString("base64");
    seen.add(
      await page.evaluate(async (png) => {
        const img = new Image();
        img.src = `data:image/png;base64,${png}`;
        await img.decode();
        const c = document.createElement("canvas");
        c.width = img.width;
        c.height = img.height;
        const ctx = c.getContext("2d");
        ctx.drawImage(img, 0, 0);
        const [r, g, b] = ctx.getImageData(c.width / 2, c.height / 2, 1, 1).data;
        if (r > 150 && g < 110 && b < 110) return "r";
        if (g > 150 && r < 110 && b < 110) return "g";
        if (b > 150 && r < 110 && g < 110) return "b";
        return `other(${r},${g},${b})`;
      }, shot)
    );
    await page.waitForTimeout(100);
  }
  return [...seen].sort();
}

async function phones(request) {
  const state = await (await request.get("/api/state")).json();
  return state.webrtc.phones;
}

test("the picture comes in the call, moves, and gives way to the placeholder while there is none", async ({ page, request }) => {
  const seen = watchConsole(page);
  await openControlledByWorker(page);
  await expect(page.locator('[data-role="conn"]')).toHaveAttribute("data-state", "connected", { timeout: 15000 });
  await expectPicture(page);
  expect(await video(page).evaluate((el) => [el.videoWidth, el.videoHeight])).toEqual([640, 360]);
  expect(await coloursSeen(page, 4000), "the live picture, decoded").toEqual(["b", "g", "r"]);
  const [phone] = await phones(request);
  expect(phone.picture).toBe("large");

  // The picture's program dies: the call goes on, and no frozen picture stays.
  await picture.stop();
  await expect(video(page)).toHaveAttribute("data-live", "false", { timeout: 10000 });
  await expect(placeholder(page)).toBeVisible();
  picture = hubCtl.startPicture();
  await expectPicture(page);
  const after = await phones(request);
  expect(after.map((p) => p.id), "the same call all along").toEqual([phone.id]);
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

test("the sound is never held for the picture: each is a stream of its own", async ({ page }) => {
  const seen = watchConsole(page);
  await page.goto("/");
  await expectPicture(page);
  const ids = await page.evaluate(() => {
    const sdp = currentPc().remoteDescription.sdp;
    return [...sdp.matchAll(/^a=msid:(\S+)/gm)].map((m) => m[1]);
  });
  expect(ids).toHaveLength(2);
  expect(ids[0]).not.toBe(ids[1]);
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

test("a tap makes the picture fullscreen and a second tap returns", async ({ page, browserName }) => {
  const seen = watchConsole(page);
  await page.goto("/");
  await expectPicture(page);
  const wrap = page.locator('[data-role="picture-wrap"]');
  await expect(wrap).toHaveAttribute("data-fullscreen", "false");
  await wrap.click();
  await expect(wrap).toHaveAttribute("data-fullscreen", "true");
  const box = await wrap.boundingBox();
  const height = await page.evaluate(() => window.innerHeight);
  expect(box && box.height, `the whole screen height in ${browserName}`).toBeGreaterThanOrEqual(height - 1);
  await wrap.click();
  await expect(wrap).toHaveAttribute("data-fullscreen", "false");
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

test("on an iPhone a tap opens the video player of the phone with the picture (issue 1379)", async ({ page }) => {
  // iPhone Safari's shape: no element Fullscreen API, only HTMLVideoElement.webkitEnterFullscreen.
  // WebKit has the real function; record the call instead of entering a headless fullscreen.
  await page.addInitScript(() => {
    delete Element.prototype.requestFullscreen;
    delete Element.prototype.webkitRequestFullscreen;
    window.__nativeFs = [];
    HTMLVideoElement.prototype.webkitEnterFullscreen = function () {
      window.__nativeFs.push({ role: this.dataset.role, ready: this.readyState >= 1, width: this.videoWidth });
    };
  });
  const seen = watchConsole(page);
  await page.goto("/");
  await expectPicture(page);
  const wrap = page.locator('[data-role="picture-wrap"]');
  await wrap.click();
  expect(await page.evaluate(() => window.__nativeFs), "opened exactly once").toEqual([
    { role: "picture", ready: true, width: 640 },
  ]);
  await expect(wrap, "no overlay of the page beside it").toHaveAttribute("data-fullscreen", "false");

  // The player leaves the video paused when it closes; the page plays it on.
  await video(page).evaluate((el) => {
    el.pause();
    el.dispatchEvent(new Event("webkitendfullscreen"));
  });
  await expect.poll(() => video(page).evaluate((el) => el.paused)).toBe(false);
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

test("a paused picture is never shown as live, and plays again by itself or by a touch", async ({ page }) => {
  const seen = watchConsole(page);
  await page.goto("/");
  await expectPicture(page);
  await video(page).evaluate((el) => el.pause());
  await expect.poll(() => video(page).evaluate((el) => el.paused), { timeout: 5000 }).toBe(false);

  // An iPhone on low battery plays no video before a touch.
  await video(page).evaluate((el) => {
    el.play = () => Promise.reject(new DOMException("a touch is needed", "NotAllowedError"));
    el.pause();
  });
  await expect(video(page)).toHaveAttribute("data-live", "false", { timeout: 5000 });
  await expect(placeholder(page)).toBeVisible();
  await video(page).evaluate((el) => delete el.play);
  await page.locator('[data-role="meter-in"]').click();
  await expectPicture(page);
  expect(seen, "browser console must stay completely clean").toEqual([]);
});
