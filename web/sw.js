"use strict";
// intercom phone PWA service worker (issue 1345 M3b). It exists ONLY to satisfy the browser's
// PWA-install requirement (a registered service worker + a manifest), so a cameraman can install
// the Interkom page as a windowed app on the phone home screen. It deliberately does NO caching:
// the page is server-truth (a live intercom client — it must never serve a stale UI, a stale
// Janus config, or a frozen picture), so `fetch` is a pure passthrough to the network. The Cache
// Storage API is NOT used anywhere — a cached intercom client is a broken intercom
// client.
//
// Worker version: 3 (intercom#103, the picture comes in the call). Bump it on EVERY change
// to this file: an installed phone keeps its registered worker across hub versions and replaces it
// only when the bytes of /sw.js differ.

// Anything that is not a GET is left to the browser (no respondWith): there is nothing to gain from
// proxying it.
self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()));
self.addEventListener("fetch", (event) => {
  if (event.request.method !== "GET") return;
  event.respondWith(fetch(event.request));
});
