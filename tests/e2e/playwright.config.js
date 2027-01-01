// @ts-check
// Playwright config for the phone interkom PWA E2E (issue 1345, the 25.9.2026 phone UX rework).
// The stdlib stub hub (stub_hub.py) serves the REAL web client plus a stubbed hub API (the
// `/api/ice` modes) and no WebRTC leg. One worker. The `phone` project is Chromium at a phone-sized
// viewport with the Chromium fake-media flags, on the stub: the ICE servers (ice.spec.js), the page's
// call held by quiet-phone.js. The `iphone-webkit` project (issue 1379) is the iPhone engine and runs
// picture.spec.js on the REAL hub (picture-hub.js).
//
// Autoplay is ALLOWED here (an installed PWA / a site the phone already trusts). Playwright-driven
// Chromium plays media without a gesture whatever --autoplay-policy says (probed 25.9.2026: a plain
// WAV and a MediaStream both play, headless shell AND headed), so the blocked-autoplay test
// emulates the browser policy itself (see phone.spec.js) instead of a second project.
//
// intercom#42: the `webrtc` project runs webrtc.spec.js and phone.spec.js (the phone UX, on the
// page's one transport since Janus was removed in 1.9.43) against the REAL hub on adapter "webrtc"
// (webrtc.toml); each spec starts and stops that hub itself, on the base port + 4..6. Phase 3's
// webrtc-turn.spec.js (forced relay) adds coturn + a fake TURN key API + a second hub on + 7..11.
// intercom#34: the `levels` project runs levels.spec.js against the REAL hub binary (the second
// webServer, start-levels-hub.js: the cutter's loopback level page). The phone projects ignore it.
const { defineConfig, devices } = require("@playwright/test");
const levelsEnv = require("./levels-env");
const webrtcHub = require("./webrtc-hub");
const keepErrno = require("./keep-errno");

const PORT = Number(process.env.INTERKOM_E2E_PORT || 8792);

function phone() {
  return {
    ...devices["Desktop Chrome"],
    viewport: { width: 390, height: 844 },
    deviceScaleFactor: 2,
    isMobile: true,
    hasTouch: true,
    permissions: ["microphone"],
    launchOptions: {
      // A local run may borrow an already-installed Chromium whose revision differs from this
      // package's pinned one (INTERKOM_E2E_CHROMIUM=<path to chrome>); CI installs the pinned one.
      executablePath: process.env.INTERKOM_E2E_CHROMIUM || undefined,
      args: [
        "--use-fake-ui-for-media-stream",
        "--use-fake-device-for-media-stream",
        "--autoplay-policy=no-user-gesture-required",
      ],
    },
  };
}

module.exports = defineConfig({
  testDir: ".",
  globalSetup: require.resolve("./keep-errno"),
  timeout: 45000,
  fullyParallel: false,
  workers: 1,
  reporter: "line",
  use: {
    baseURL: `http://127.0.0.1:${PORT}`,
    // A failed test keeps its trace and a screenshot; CI uploads them (`e2e-failure`). On 17.12.2026
    // the levels-webkit fader test hung 45 s on CI and left nothing to read (intercom#69, PR #95).
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
  projects: [
    { name: "phone", use: phone(), testMatch: /ice\.spec\.js$/ },
    // The iPhone engine (issue 1379): WebKit at the iPhone 14 shape, for the picture. The specs of
    // the microphone lean on Chromium's fake media devices, which WebKit lacks.
    {
      name: "iphone-webkit",
      use: { ...devices["iPhone 14"], baseURL: webrtcHub.BASE_URL, launchOptions: keepErrno.launchOptions },
      testMatch: /picture\.spec\.js$/,
    },
    // The same engine for the approval at another venue (intercom#115): the cookie of the other hub.
    {
      name: "access-webkit",
      use: { ...devices["iPhone 14"], launchOptions: keepErrno.launchOptions },
      testMatch: /access\.spec\.js$/,
      grep: /every engine/,
    },
    // What keeps the WebKit projects' pages alive on Linux (intercom#151).
    {
      name: "webkit-errno",
      use: { ...devices["iPhone 14"], launchOptions: keepErrno.launchOptions },
      testMatch: /keep-errno\.spec\.js$/,
    },
    // The in-hub WebRTC phone leg (intercom#42): the phone page on the REAL hub with
    // adapter = "webrtc". Each spec starts, kills and restarts that hub itself (webrtc-hub.js).
    {
      name: "webrtc",
      testMatch: /(webrtc|webrtc-turn|phone|access|picture)\.spec\.js$/,
      use: { ...phone(), baseURL: webrtcHub.BASE_URL },
    },
    // The cutter's level page on the notebook (intercom#34): a desktop Chromium on the real hub.
    {
      name: "levels",
      // intercom#75: the usage log runs on the same hub (both its listeners' pages).
      testMatch: /(levels|ui-usage)\.spec\.js$/,
      use: {
        ...devices["Desktop Chrome"],
        baseURL: levelsEnv.CONTROL_URL,
        launchOptions: { executablePath: process.env.INTERKOM_E2E_CHROMIUM || undefined },
      },
    },
    {
      name: "levels-webkit",
      testMatch: /levels\.spec\.js$/,
      // The tray's mix window is WebKitGTK (intercom#39): the fader geometry runs in WebKit too.
      grep: /every engine/,
      use: {
        ...devices["Desktop Safari"],
        baseURL: levelsEnv.CONTROL_URL,
        launchOptions: keepErrno.launchOptions,
      },
    },
  ],
  webServer: [
    {
      command: `python3 ${require("path").resolve(__dirname, "stub_hub.py")} --port ${PORT}`,
      url: `http://127.0.0.1:${PORT}/__health`,
      reuseExistingServer: false,
      timeout: 20000,
    },
    {
      command: `node ${require("path").resolve(__dirname, "start-levels-hub.js")}`,
      url: `${levelsEnv.CONTROL_URL}/api/version`,
      reuseExistingServer: false,
      timeout: 30000,
      stdout: "pipe",
    },
  ],
});
