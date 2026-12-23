// intercom#115 (owner 23.12.2026): the cutter approves a new cameraman. The REAL hub with
// `[phone_access]`: a phone page on one side, the cutter's level page (the loopback listener) on the
// other. The tray's window posts the same answers (tray/tests/tray_115_question.rs). Ports: the
// base + 13..16.
"use strict";
const fs = require("fs");
const path = require("path");
const { test, expect } = require("@playwright/test");
const { hubAt, BASE } = require("./webrtc-hub");

const CUTTER = `http://127.0.0.1:${BASE + 16}`;
const hubCtl = hubAt({
  httpPort: BASE + 13,
  vbanPort: BASE + 14,
  udpPort: BASE + 15,
  name: "access",
  hubExtra: `control_bind = "127.0.0.1:${BASE + 16}"\nlevels_file = "@RUN_DIR@/levels.toml"`,
  extraToml: `
[phone_access]

[[level]]
name = "phones"
label = "Telefóny"
dst = "cutters"
sources = ["phones"]
`,
});
let hub;

test.beforeEach(async () => {
  hubCtl.renderConfig();
  hub = await hubCtl.startHub();
});
test.afterEach(async ({ page }) => {
  await page.goto("about:blank");
  await hub.stop();
});

function watchConsole(page) {
  const seen = [];
  page.on("console", (msg) => seen.push(`${msg.type()}: ${msg.text()}`));
  page.on("pageerror", (err) => seen.push(`pageerror: ${err.message}`));
  return seen;
}

// A phone nobody knows: no name, no key. The picture is not under test (this hub has none).
async function openPhone(page) {
  const still = fs.readFileSync(path.join(__dirname, "fixtures", "picture-0.jpg"));
  await page.route("**/interkom.mjpeg*", (r) => r.fulfill({ status: 200, contentType: "image/jpeg", body: still }));
  await page.addInitScript(() => {
    Object.defineProperty(navigator.serviceWorker, "register", { value: () => new Promise(() => {}) });
  });
  await page.goto(`${hubCtl.BASE_URL}/`);
}

const bar = (page) => page.locator('[data-role="conn"]');

async function giveName(page, name) {
  await expect(bar(page)).toContainText("najprv napíš svoje meno");
  await page.locator('[data-role="name-form"] input').fill(name);
  await page.locator('[data-role="name-form"] button[type="submit"]').click();
  await expect(bar(page)).toHaveText(/Čaká na schválenie strihačom\s*$/);
}

async function openCutter(browser) {
  const ctx = await browser.newContext({ viewport: { width: 900, height: 900 } });
  const page = await ctx.newPage();
  const seen = watchConsole(page);
  await page.goto(`${CUTTER}/`);
  return { page, seen, close: () => ctx.close() };
}

async function phonesOnHub() {
  const r = await fetch(`${hubCtl.BASE_URL}/api/state`);
  return (await r.json()).webrtc.phones.map((p) => p.display);
}

test.setTimeout(90000);

test("a new cameraman joins after the cutter's yes and stays approved", async ({ page, browser }) => {
  const seen = watchConsole(page);
  const cutter = await openCutter(browser);
  await openPhone(page);
  await giveName(page, "Jozef");
  // The hub refuses the connection itself, not only the page.
  const offer = await page.request.post(`${hubCtl.BASE_URL}/api/phone/offer`, { data: { sdp: "v=0", display: "Jozef" } });
  expect(offer.status()).toBe(403);
  expect(await phonesOnHub()).toEqual([]);

  const asks = cutter.page.locator('[data-role="phone-waiting"]');
  await expect(asks).toHaveCount(1);
  await expect(asks).toContainText("Jozef");
  await page.evaluate(() => (window.__same = true));
  await cutter.page.locator('[data-role="phone-yes"]').click();
  await expect(bar(page)).toHaveAttribute("data-state", "connected", { timeout: 15000 });
  expect(await page.evaluate(() => window.__same), "without a reload").toBe(true);
  await expect(asks).toHaveCount(0);
  await expect(cutter.page.locator('[data-role="phone-approved"]')).toContainText("Jozef");

  // Another visit and a restarted hub ask nobody.
  await page.reload();
  await expect(bar(page)).toHaveAttribute("data-state", "connected", { timeout: 15000 });
  expect(seen, "the phone's console stays clean").toEqual([]);
  expect(cutter.seen, "the cutter's console stays clean").toEqual([]);
  await cutter.close();
  await page.goto("about:blank");
  await hub.stop();
  hub = await hubCtl.startHub();
  await page.goto(`${hubCtl.BASE_URL}/`);
  await expect(bar(page)).toHaveAttribute("data-state", "connected", { timeout: 15000 });

  // More than a year without a login: he is a newcomer again.
  await page.goto("about:blank");
  await hub.stop();
  const file = path.join(hubCtl.RUN_DIR, "phones.json");
  const list = JSON.parse(fs.readFileSync(file, "utf8"));
  const lastLogin = list.phones[0].last_login_s;
  list.phones[0].last_login_s = lastLogin - 366 * 86400;
  fs.writeFileSync(file, JSON.stringify(list));
  hub = await hubCtl.startHub();
  await page.goto(`${hubCtl.BASE_URL}/`);
  await expect(bar(page)).toHaveAttribute("data-state", "waiting", { timeout: 15000 });
  const year = await openCutter(browser);
  await year.page.locator('[data-role="phone-yes"]').click();
  await expect(bar(page)).toHaveAttribute("data-state", "connected", { timeout: 15000 });
  await year.close();

  // Taken off the list: the running session ends and he has to ask again.
  const again = await openCutter(browser);
  const off = again.page.locator('[data-role="phone-remove"]');
  await off.click();
  await expect(off).toHaveText("Naozaj odobrať?");
  expect(await phonesOnHub(), "one click ends nothing").toEqual(["Jozef"]);
  await off.click();
  await expect.poll(phonesOnHub).toEqual([]);
  await expect(bar(page)).toHaveAttribute("data-state", "waiting", { timeout: 30000 });
  await expect(page.locator('[data-role="conn-lost"]')).toBeHidden();
  await expect(again.page.locator('[data-role="phone-waiting"]')).toContainText("Jozef");
  expect(again.seen, "the cutter's console stays clean").toEqual([]);
  await again.close();
});

test("the cutter's no keeps a phone out", async ({ page, browser }) => {
  const seen = watchConsole(page);
  const cutter = await openCutter(browser);
  await openPhone(page);
  await giveName(page, "Cudzi");
  await cutter.page.locator('[data-role="phone-no"]').click();
  await expect(bar(page)).toHaveAttribute("data-state", "refused");
  await expect(bar(page)).toContainText("Strihač ťa nepustil");
  await page.reload();
  await expect(bar(page)).toHaveAttribute("data-state", "refused");
  await expect(cutter.page.locator('[data-role="phone-waiting"]')).toHaveCount(0);
  expect(await phonesOnHub()).toEqual([]);
  // A no by mistake is taken back.
  await cutter.page.locator('[data-role="phone-yes-after-no"]').click();
  await page.reload();
  await expect(bar(page)).toHaveAttribute("data-state", "connected", { timeout: 15000 });
  expect(seen, "the phone's console stays clean").toEqual([]);
  expect(cutter.seen, "the cutter's console stays clean").toEqual([]);
  await cutter.close();
});
