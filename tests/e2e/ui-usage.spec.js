// @ts-check
// intercom#75: the per-control usage log, end to end on the REAL hub (start-levels-hub.js, the
// `levels` project). Each page records every control's use with ONE generic capture listener
// (ui/src/usage.rs) and POSTs it to its own listener; the summary is read from the loopback
// control listener's GET /api/ui-usage/summary (the backend effect):
// - the cutter's level page: a mute toggled twice, a fader stepped with the keyboard, the page
//   view; sent by the page's 10 s flush;
// - the phone page on the main listener: the first visit's name sheet (typed, saved: the input's
//   change, the button's click, the form's submit), the settings sheet opened and closed, the page
//   view; sent by navigator.sendBeacon when the page is hidden;
// - an automated session (navigator.webdriver, which Playwright sets) records nothing.
// Playwright's own traffic is excluded by that very rule, so the tests that must record make the
// page read as a person's browser first (`asAPerson`, songplayer's #256 recipe). Every test ends on
// a completely empty console.
const fs = require("fs");
const path = require("path");
const { test, expect } = require("@playwright/test");
const env = require("./levels-env");

const PHONE_URL = `http://127.0.0.1:${env.HTTP_PORT}/`;

function watchConsole(page) {
  const seen = [];
  page.on("console", (msg) => seen.push(`${msg.type()}: ${msg.text()}`));
  page.on("pageerror", (err) => seen.push(`pageerror: ${err.message}`));
  return seen;
}

/** Playwright sets navigator.webdriver, which turns the log off: make this page read as a
 * person's browser. */
async function asAPerson(page) {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "webdriver", { configurable: true, get: () => false });
  });
}

/** The summary over today, as {"page control kind": count}. */
async function usage(request) {
  const r = await request.get("/api/ui-usage/summary?days=1");
  expect(r.status()).toBe(200);
  const s = await r.json();
  const out = {};
  for (const row of s.rows) out[`${row.page} ${row.control} ${row.kind}`] = row;
  return { summary: s, rows: out };
}

const count = (u, key) => (u.rows[key] ? u.rows[key].count : 0);

/** The page is being hidden (a tab switched away, a phone locked). */
async function hide(page) {
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "hidden" });
    document.dispatchEvent(new Event("visibilitychange"));
  });
}

test.afterEach(async ({ request }) => {
  // The level page's uses changed cam3; the next spec starts from 0 dB, unmuted.
  const r = await request.put("/api/levels/cam3", { data: { db: 0, muted: false } });
  expect(r.ok()).toBe(true);
});

test("the level page records a mute and a fader by their strip, and the page view", async ({ page, request }) => {
  const seen = watchConsole(page);
  const before = await usage(request);
  expect(before.summary.loaded).toBe(true);
  await asAPerson(page);
  await page.goto("/");
  const strip = page.locator('[data-role="strip"][data-name="cam3"]');
  await expect(strip).toBeVisible();
  const mute = strip.locator('[data-role="mute"]');
  await mute.click();
  await expect(strip).toHaveAttribute("data-muted", "true");
  await mute.click();
  await expect(strip).toHaveAttribute("data-muted", "false");
  const slider = strip.locator('[data-role="slider"]');
  await slider.focus();
  await page.keyboard.press("ArrowUp");
  await expect(strip).toHaveAttribute("data-db", "0.5");
  // A click on bare page (the strip's label) is no control use.
  await strip.locator('[data-role="label"]').click();

  // The page's own 10 s flush sends it.
  await expect
    .poll(async () => count(await usage(request), "levels cam3:mute click") - count(before, "levels cam3:mute click"), {
      timeout: 20000,
    })
    .toBe(2);
  const after = await usage(request);
  expect(count(after, "levels  page") - count(before, "levels  page")).toBe(1);
  expect(count(after, "levels cam3:slider change") - count(before, "levels cam3:slider change")).toBe(1);
  const rowKeys = Object.keys(after.rows);
  expect(rowKeys.filter((k) => k.includes("label"))).toEqual([]);
  expect(rowKeys.filter((k) => k.includes("<"))).toEqual([]);
  const mutes = after.rows["levels cam3:mute click"];
  expect(mutes.days_used).toBe(1);
  expect(mutes.last_ms).toBeGreaterThanOrEqual(mutes.first_ms);
  expect(Math.abs(Date.now() - mutes.last_ms)).toBeLessThan(60000);
  expect(seen).toEqual([]);
});

test("the phone page records its controls through the public listener, sent as the page hides", async ({
  page,
  request,
}) => {
  const seen = watchConsole(page);
  const before = await usage(request);
  // This hub has no [video]: one still frame for the picture, or its 503 is a console line (as
  // phone.spec.js).
  const still = fs.readFileSync(path.join(__dirname, "fixtures", "picture-0.jpg"));
  await page.route("**/interkom.mjpeg*", (route) => route.fulfill({ status: 200, contentType: "image/jpeg", body: still }));
  await asAPerson(page);
  await page.goto(PHONE_URL);
  // A first visit asks the name.
  await expect(page.locator('[data-role="name-sheet"]')).toBeVisible();
  await page.locator('[data-role="name"]').fill("Kameraman E2E");
  await page.locator('[data-role="name-save"]').click();
  await expect(page.locator('[data-role="name-sheet"]')).toBeHidden();
  await page.locator('[data-role="settings-open"]').click();
  await expect(page.locator('[data-role="settings"]')).toBeVisible();
  await page.locator('[data-role="settings-close"]').click();
  await expect(page.locator('[data-role="settings"]')).toBeHidden();
  await hide(page);

  await expect
    .poll(async () => count(await usage(request), "phone settings-open click") - count(before, "phone settings-open click"), {
      timeout: 10000,
    })
    .toBe(1);
  const after = await usage(request);
  expect(count(after, "phone settings-close click") - count(before, "phone settings-close click")).toBe(1);
  expect(count(after, "phone  page") - count(before, "phone  page")).toBe(1);
  for (const key of ["phone name change", "phone name-save click", "phone name-form submit"]) {
    expect(count(after, key) - count(before, key), key).toBe(1);
  }
  await page.close({ runBeforeUnload: true });
  expect(seen).toEqual([]);
});

test("an automated session records nothing", async ({ page, request }) => {
  const seen = watchConsole(page);
  const before = await usage(request);
  await page.goto("/");
  const strip = page.locator('[data-role="strip"][data-name="cam3"]');
  await strip.locator('[data-role="mute"]').click();
  await expect(strip).toHaveAttribute("data-muted", "true");
  await hide(page);
  // Longer than the page's 10 s flush.
  await page.waitForTimeout(11000);
  const after = await usage(request);
  expect(after.summary.events).toBe(before.summary.events);
  expect(seen).toEqual([]);
});
