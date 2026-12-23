// @ts-check
// Not a spec file: a page the PWA's service worker controls.
const { expect } = require("@playwright/test");

// Load the page, wait for /sw.js to be installed and active, then reload so the worker controls the
// page from its very first request — the state an installed phone is in on every later visit.
async function openControlledByWorker(page) {
  await page.goto("/");
  await page.evaluate(() => navigator.serviceWorker.ready.then(() => true));
  await page.reload();
  const controlled = await page.evaluate(async () => {
    await navigator.serviceWorker.ready;
    return !!navigator.serviceWorker.controller;
  });
  expect(controlled, "the service worker controls the page").toBe(true);
}

module.exports = { openControlledByWorker };
