// @ts-check
// intercom#34 + #38: the cutter's mixer page, end to end on the REAL hub binary (start-levels-hub.js
// runs it on levels.toml, shaped like strih-snv: FOH, LV1, Click, Kamera 1..7, Telefóny and the
// Master). The browser drags a fader, uses the keyboard on it and toggles mutes; each result is
// read back from the hub's /api/levels AND from the state file it wrote (the backend effect), one
// camera's fader moves only that camera, the master trims the whole output, the page shows the
// hub's version, the cans' meter is live, a reload keeps the values, the mixer fits a 1366-wide
// notebook screen (and a narrower window scrolls the faders, never the page), and the console stays
// completely empty.
const dgram = require("dgram");
const fs = require("fs");
const path = require("path");
const { test, expect } = require("@playwright/test");
const env = require("./levels-env");
const { startTone } = require("./vban-tone");

const STATE_FILE = path.join(env.RUN_DIR, "state.toml");
const WORKSPACE_VERSION = /\[workspace\.package\]\s*\nversion = "([^"]+)"/.exec(
  fs.readFileSync(path.resolve(__dirname, "../../Cargo.toml"), "utf8"),
)[1];

const NAMES = ["foh", "lv1", "click", "cam1", "cam2", "cam3", "cam4", "cam5", "cam6", "cam7", "telefony", "master"];
const LABELS = ["FOH", "LV1", "Click", "Kamera 1", "Kamera 2", "Kamera 3", "Kamera 4", "Kamera 5", "Kamera 6", "Kamera 7", "Telefóny", "Master"];

function watchConsole(page) {
  const seen = [];
  page.on("console", (msg) => seen.push(`${msg.type()}: ${msg.text()}`));
  page.on("pageerror", (err) => seen.push(`pageerror: ${err.message}`));
  return seen;
}

async function apiLevels(request) {
  const r = await request.get("/api/levels");
  expect(r.ok()).toBe(true);
  return (await r.json()).levels;
}

async function apiLevel(request, name) {
  return (await apiLevels(request)).find((l) => l.name === name);
}

/** {name: [db, muted]} of every slider but the ones named. */
async function othersThan(request, names) {
  const out = {};
  for (const l of await apiLevels(request)) {
    if (!names.includes(l.name)) out[l.name] = [l.db, l.muted];
  }
  return out;
}

/** The state file's entry for one slider ({db, muted}), or null before the first save. */
function storedLevel(name) {
  if (!fs.existsSync(STATE_FILE)) return null;
  const text = fs.readFileSync(STATE_FILE, "utf8");
  const m = new RegExp(`\\[levels\\.${name}\\]\\s*\\ndb = ([-0-9.e]+)\\s*\\nmuted = (true|false)`).exec(text);
  return m ? { db: Number(m[1]), muted: m[2] === "true" } : null;
}

const strip = (page, name) => page.locator(`[data-role="strip"][data-name="${name}"]`);

// One hub serves every test: each starts from the shipped 0 dB, unmuted, on every slider, and the
// alive pip on (intercom#36).
test.beforeEach(async ({ request }) => {
  for (const name of NAMES) {
    const r = await request.put(`/api/levels/${name}`, { data: { db: 0, muted: false } });
    expect(r.ok()).toBe(true);
  }
  const r = await request.post("/api/pip", { data: { enabled: true } });
  expect(r.ok()).toBe(true);
});

/** The state file's `[pip] enabled`, or null before the first save. */
function storedPip() {
  if (!fs.existsSync(STATE_FILE)) return null;
  const m = /\[pip\]\s*\nenabled = (true|false)/.exec(fs.readFileSync(STATE_FILE, "utf8"));
  return m ? m[1] === "true" : null;
}

/** The main listener's /api/state `pip` facet (the camera-box side reads it there). */
async function statePip(request) {
  const r = await request.get(`http://127.0.0.1:${env.HTTP_PORT}/api/state`);
  expect(r.ok()).toBe(true);
  return (await r.json()).pip;
}

// intercom#36 (owner 6.12.2026): the alive pip in every cameraman's ear must be switchable off live
// during an event. The switch on the level page turns it off for every listener at once; the hub
// holds it, stores it beside the sliders and shows it in /api/state; a reload shows the hub's state.
test("the alive pip switch turns the pip off and on live and the hub stores it", async ({ page, request }) => {
  const consoleSeen = watchConsole(page);
  await page.goto("/");
  const pip = page.locator('[data-role="pip"]');
  await expect(pip).toBeVisible();
  await expect(pip).toContainText("Pípanie v slúchadlách (každých 10 s)");
  await expect(pip).toHaveAttribute("data-enabled", "true");
  await expect(pip).toHaveAttribute("aria-pressed", "true");
  await expect(page.locator('[data-role="pip-state"]')).toHaveText("Zapnuté");
  // Two listener legs: the phones and cam5's camera-box return (intercom#80).
  expect(await statePip(request)).toEqual({ enabled: true, interval_s: 10, legs: 2 });

  await pip.click();
  await expect(pip).toHaveAttribute("data-enabled", "false");
  await expect(page.locator('[data-role="pip-state"]')).toHaveText("Vypnuté");
  // It STAYS off across two of the page's 1 s polls (a poll sent before the click must not flip
  // it back: the operator would read that as "it did not take" and click again).
  await page.waitForTimeout(2500);
  await expect(pip).toHaveAttribute("data-enabled", "false");
  await expect(page.locator('[data-role="status"]')).toHaveText("Pripojené — uložené");
  const off = await (await request.get("/api/pip")).json();
  expect(off.enabled).toBe(false);
  expect(storedPip()).toBe(false);
  expect((await statePip(request)).enabled).toBe(false);

  // A reload shows what the hub holds; the sliders are untouched by it.
  await page.reload();
  await expect(pip).toHaveAttribute("data-enabled", "false");
  expect((await apiLevel(request, "foh")).db).toBe(0);

  // A change from elsewhere (another window, curl) reaches the page with the 1 s poll.
  expect((await request.post("/api/pip", { data: { enabled: true } })).ok()).toBe(true);
  await expect(pip).toHaveAttribute("data-enabled", "true", { timeout: 5000 });

  // Quick off/on clicks right on the poll's beat: the switch ends on the last click and stays.
  for (const want of ["false", "true", "false", "true"]) {
    await pip.click();
    await expect(pip).toHaveAttribute("data-enabled", want);
  }
  await page.waitForTimeout(2500);
  await expect(pip).toHaveAttribute("data-enabled", "true");
  await expect.poll(() => storedPip()).toBe(true);
  expect((await statePip(request)).enabled).toBe(true);

  expect(consoleSeen).toEqual([]);
});

test("the cutter drags, steps and mutes the faders; the hub applies and stores them", async ({ page, request }) => {
  const consoleSeen = watchConsole(page);
  await page.goto("/");

  // The hub's own version, from the binary under test.
  await expect(page.locator('[data-role="version"]')).toHaveText(`v${WORKSPACE_VERSION}`);
  const ver = await (await request.get("/api/version")).json();
  expect(ver.version).toBe(WORKSPACE_VERSION);

  await expect(page.locator('[data-role="status"]')).toHaveAttribute("data-state", "good");
  await expect(page.locator('[data-role="strip"]')).toHaveCount(NAMES.length);
  await expect(page.locator('[data-role="strip"] [data-role="label"]')).toHaveText(LABELS);
  await expect(strip(page, "foh").locator('[data-role="db"]')).toHaveText("0.0 dB");

  // Drag the FOH fader (vertical, -60..+12 dB) from its bottom to near its top.
  const slider = strip(page, "foh").locator('[data-role="slider"]');
  const box = await slider.boundingBox();
  if (!box) throw new Error("the foh fader has no box");
  const x = box.x + box.width / 2;
  await page.mouse.move(x, box.y + box.height - 2);
  await page.mouse.down();
  await page.mouse.move(x, box.y + box.height * 0.5, { steps: 8 });
  await page.mouse.move(x, box.y + 4, { steps: 8 });
  await page.mouse.up();

  const shown = Number(await strip(page, "foh").getAttribute("data-db"));
  expect(shown).toBeGreaterThan(6);
  expect(shown).toBeLessThanOrEqual(12);
  await expect.poll(async () => (await apiLevel(request, "foh")).db).toBe(shown);
  await expect.poll(() => storedLevel("foh")).toEqual({ db: shown, muted: false });
  await expect(strip(page, "foh")).toHaveAttribute("data-saved", "true");

  // The keyboard steps it by 0.5 dB.
  await slider.focus();
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  const stepped = shown - 1;
  await expect(strip(page, "foh")).toHaveAttribute("data-db", String(stepped));
  await expect.poll(async () => (await apiLevel(request, "foh")).db).toBe(stepped);
  await expect.poll(() => storedLevel("foh")).toEqual({ db: stepped, muted: false });

  // Mute Click: the button shows it, the hub and the file hold it, the dB is kept.
  const mute = strip(page, "click").locator('[data-role="mute"]');
  await mute.click();
  await expect(mute).toHaveAttribute("aria-pressed", "true");
  await expect(strip(page, "click").locator('[data-role="db"]')).toHaveText("stlmené");
  await expect.poll(async () => (await apiLevel(request, "click")).muted).toBe(true);
  await expect.poll(() => storedLevel("click")).toEqual({ db: 0, muted: true });
  expect((await apiLevel(request, "foh")).db).toBe(stepped);

  // The cans' meter is the hub's live output reading (no input here: silence).
  await expect(page.locator('[data-role="meter-value"]')).toHaveText("ticho", { timeout: 5000 });
  await expect(page.locator('[data-role="meter"]')).toHaveAttribute("data-db", "-120");

  // A reload shows what the hub holds.
  await page.reload();
  await expect(strip(page, "foh")).toHaveAttribute("data-db", String(stepped));
  await expect(strip(page, "click")).toHaveAttribute("data-muted", "true");

  // Unmute again: back to 0 dB for Click.
  await strip(page, "click").locator('[data-role="mute"]').click();
  await expect.poll(() => storedLevel("click")).toEqual({ db: 0, muted: false });

  expect(consoleSeen).toEqual([]);
});

// intercom#38/#39 live 20.11.2026: the tray's window is WebKitGTK, which ignored the range's
// `writing-mode: vertical-lr` and drew each fader as a tiny horizontal slider in the strip. A cutter
// clicks where the fader is: the top of the strip's fader is the maximum, the bottom the minimum,
// in every engine (the `levels-webkit` project runs this test in WebKit).
test("a click at the top or bottom of a fader sets its max or min (every engine)", async ({ page, request }) => {
  const seen = watchConsole(page);
  await page.goto("/");
  await expect(page.locator('[data-role="status"]')).toHaveAttribute("data-state", "good");
  const slider = strip(page, "cam3").locator('[data-role="slider"]');
  const box = await slider.boundingBox();
  if (!box) throw new Error("the cam3 fader has no box");
  expect(box.height, "the fader stands upright").toBeGreaterThan(box.width * 3);
  const x = box.x + box.width / 2;
  await page.mouse.click(x, box.y + 3);
  await expect.poll(async () => (await apiLevel(request, "cam3")).db).toBeGreaterThanOrEqual(10);
  await page.mouse.click(x, box.y + box.height - 3);
  await expect.poll(async () => (await apiLevel(request, "cam3")).db).toBeLessThanOrEqual(-55);
  await page.mouse.click(x, box.y + box.height / 2);
  // The PUT goes out on `change`: wait for the hub to hold the middle value, like the two above.
  await expect
    .poll(async () => (await apiLevel(request, "cam3")).db, { message: "the middle of the fader is the middle of -60..+12" })
    .toBeGreaterThan(-36);
  expect((await apiLevel(request, "cam3")).db).toBeLessThan(-12);
  expect(seen, "browser console must stay completely clean").toEqual([]);
});

test("one camera's fader moves only that camera, the master its own value", async ({ page, request }) => {
  const consoleSeen = watchConsole(page);
  await page.goto("/");
  await expect(page.locator('[data-role="strip"]')).toHaveCount(NAMES.length);

  // Kamera 3 down 3 dB by the keyboard: only cam3 changes in the hub and in the file.
  const before = await othersThan(request, ["cam3"]);
  const cam3 = strip(page, "cam3").locator('[data-role="slider"]');
  await cam3.focus();
  for (let i = 0; i < 6; i++) await page.keyboard.press("ArrowDown");
  await expect(strip(page, "cam3")).toHaveAttribute("data-db", "-3");
  await expect.poll(async () => (await apiLevel(request, "cam3")).db).toBe(-3);
  await expect.poll(() => storedLevel("cam3")).toEqual({ db: -3, muted: false });
  expect(await othersThan(request, ["cam3"])).toEqual(before);
  expect(storedLevel("cam4")).toEqual({ db: 0, muted: false });

  // The master is its own strip, set apart, last; it moves and mutes like the others.
  const master = strip(page, "master");
  await expect(master).toHaveAttribute("data-master", "true");
  await expect(strip(page, "cam3")).toHaveAttribute("data-master", "false");
  await expect(page.locator('[data-role="strip"]').last()).toHaveAttribute("data-name", "master");
  await master.locator('[data-role="slider"]').focus();
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("ArrowUp");
  await expect.poll(async () => (await apiLevel(request, "master")).db).toBe(1);
  await expect.poll(() => storedLevel("master")).toEqual({ db: 1, muted: false });
  expect((await apiLevel(request, "cam3")).db).toBe(-3);
  await master.locator('[data-role="mute"]').click();
  await expect.poll(async () => (await apiLevel(request, "master")).muted).toBe(true);
  await expect(master.locator('[data-role="db"]')).toHaveText("stlmené");
  expect((await apiLevel(request, "master")).db).toBe(1);
  expect((await apiLevel(request, "cam3")).muted).toBe(false);

  expect(consoleSeen).toEqual([]);
});

test("the mixer fits a 1366-wide notebook screen; a narrower window scrolls the faders, not the page", async ({ page }) => {
  const consoleSeen = watchConsole(page);
  await page.setViewportSize({ width: 1366, height: 768 });
  await page.goto("/");
  await expect(page.locator('[data-role="strip"]')).toHaveCount(NAMES.length);

  // Side by side: one row, left to right, every fader and its mute on screen without scrolling.
  const boxes = [];
  for (const name of NAMES) {
    const b = await strip(page, name).boundingBox();
    if (!b) throw new Error(`${name} has no box`);
    boxes.push(b);
  }
  for (let i = 1; i < boxes.length; i++) {
    expect(Math.abs(boxes[i].y - boxes[0].y)).toBeLessThan(2);
    expect(boxes[i].x).toBeGreaterThan(boxes[i - 1].x + boxes[i - 1].width - 1);
  }
  for (const name of NAMES) {
    for (const role of ["slider", "mute"]) {
      const b = await strip(page, name).locator(`[data-role="${role}"]`).boundingBox();
      if (!b) throw new Error(`${name} ${role} has no box`);
      expect(b.x + b.width).toBeLessThanOrEqual(1366);
      expect(b.y + b.height).toBeLessThanOrEqual(768);
      // A fader tall enough to set by hand.
      if (role === "slider") expect(b.height).toBeGreaterThanOrEqual(180);
    }
  }
  const meter = await page.locator('[data-role="meter"]').boundingBox();
  if (!meter) throw new Error("no meter");
  expect(meter.x + meter.width).toBeLessThanOrEqual(1366);
  const pageScroll = () =>
    page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(await pageScroll()).toBeLessThanOrEqual(0);

  // A narrow window: the page never scrolls sideways; the fader row does, and its last strip is
  // reachable and usable.
  await page.setViewportSize({ width: 700, height: 768 });
  expect(await pageScroll()).toBeLessThanOrEqual(0);
  const row = page.locator('[data-role="strips"]');
  const overflow = await row.evaluate((el) => el.scrollWidth - el.clientWidth);
  expect(overflow).toBeGreaterThan(0);
  await strip(page, "master").locator('[data-role="mute"]').scrollIntoViewIfNeeded();
  await strip(page, "master").locator('[data-role="mute"]').click();
  await expect(strip(page, "master")).toHaveAttribute("data-muted", "true");
  expect(await pageScroll()).toBeLessThanOrEqual(0);

  expect(consoleSeen).toEqual([]);
});

test("a change the hub cannot store still applies and the page says it was not saved", async ({ page, request }) => {
  const consoleSeen = watchConsole(page);
  await page.goto("/");
  await expect(page.locator('[data-role="strip"]')).toHaveCount(NAMES.length);
  // The state file's path turned into a non-empty directory: the hub's rename onto it fails (as
  // root too, which the CI container runs as), so the write fails like a full or read-only disk.
  const keep = fs.existsSync(STATE_FILE) ? fs.readFileSync(STATE_FILE) : null;
  fs.rmSync(STATE_FILE, { recursive: true, force: true });
  fs.mkdirSync(path.join(STATE_FILE, "blocker"), { recursive: true });
  try {
    const slider = strip(page, "click").locator('[data-role="slider"]');
    await slider.focus();
    await page.keyboard.press("ArrowDown");
    await expect(strip(page, "click")).toHaveAttribute("data-saved", "false");
    await expect(page.locator('[data-role="status"]')).toHaveAttribute("data-state", "warn");
    await expect(page.locator('[data-role="status"]')).toContainText("neuložilo sa");
    // The hub applies it anyway (the mix follows the slider until the next restart).
    await expect.poll(async () => (await apiLevel(request, "click")).db).toBe(-0.5);
  } finally {
    fs.rmSync(STATE_FILE, { recursive: true, force: true });
    if (keep) fs.writeFileSync(STATE_FILE, keep);
  }
  expect(consoleSeen).toEqual([]);
});

test("a value the hub refuses changes nothing the page shows", async ({ page, request }) => {
  const consoleSeen = watchConsole(page);
  await page.goto("/");
  await expect(page.locator('[data-role="strip"]')).toHaveCount(NAMES.length);
  const before = await apiLevel(request, "click");

  const r = await request.put("/api/levels/click", { data: { db: 99, muted: false } });
  expect(r.status()).toBe(400);
  expect(await r.text()).toContain("outside -60 .. 12 dB");
  expect(await apiLevel(request, "click")).toEqual(before);

  // The page still shows the hub's value after a reload.
  await page.reload();
  await expect(strip(page, "click")).toHaveAttribute("data-db", String(before.db));
  await expect(strip(page, "click")).toHaveAttribute("data-muted", String(before.muted));

  expect(consoleSeen).toEqual([]);
});

test("the cans' meter follows one camera's fader and the master", async ({ page }) => {
  const consoleSeen = watchConsole(page);
  // Only cam3's leg gets a real VBAN tone.
  const stop = startTone({ port: env.VBAN_PORT, stream: "cam3", channels: 1 });
  const meterDb = async () => Number(await page.locator('[data-role="meter"]').getAttribute("data-db"));
  const toggle = async (name, on) => {
    const mute = strip(page, name).locator('[data-role="mute"]');
    if ((await mute.getAttribute("aria-pressed")) !== String(on)) await mute.click();
    await expect(mute).toHaveAttribute("aria-pressed", String(on));
  };
  try {
    await page.goto("/");
    await expect(page.locator('[data-role="strip"]')).toHaveCount(NAMES.length);
    await expect.poll(meterDb, { timeout: 15000 }).toBeGreaterThan(-40);
    await expect(page.locator('[data-role="meter-value"]')).not.toHaveText("ticho");

    // Every other source muted: cam3 still plays.
    for (const name of NAMES.filter((n) => n !== "cam3" && n !== "master")) await toggle(name, true);
    await page.waitForTimeout(2500);
    expect(await meterDb()).toBeGreaterThan(-40);

    // Kamera 3 muted: the cans go silent.
    await toggle("cam3", true);
    await expect.poll(meterDb, { timeout: 10000 }).toBe(-120);
    await expect(page.locator('[data-role="meter-value"]')).toHaveText("ticho");

    // Kamera 3 back on, then the master muted: silent again; master on: it plays.
    await toggle("cam3", false);
    await expect.poll(meterDb, { timeout: 10000 }).toBeGreaterThan(-40);
    await toggle("master", true);
    await expect.poll(meterDb, { timeout: 10000 }).toBe(-120);
    await toggle("master", false);
    await expect.poll(meterDb, { timeout: 10000 }).toBeGreaterThan(-40);
  } finally {
    stop();
  }
  expect(consoleSeen).toEqual([]);
});

// intercom#80 (owner 11.12.2026): the cutter switches a cameraman's forgotten mic OFF from this
// page instead of walking to the camera. cam5 is a camera-box leg whose return goes to
// 127.0.0.85:6980: a UDP socket there stands in for the box. Its mic counts as open while its
// stream arrives (a muted box sends nothing); a click sends the box the VBAN TEXT `mute` three
// times with one command id; once its stream stops, the page shows the mic off again.
const CAM5_BOX = "127.0.0.85";

function vbanText(buf) {
  if (buf.length < 28 || buf.toString("ascii", 0, 4) !== "VBAN" || (buf[4] & 0xe0) !== 0x40) return null;
  const name = buf.toString("ascii", 8, 24).replace(/\0+$/, "");
  return { name, id: buf.readUInt32LE(24), body: buf.toString("utf8", 28) };
}

test("the cutter switches an open camera mic off and the camera box gets the mute command", async ({ page }) => {
  const consoleSeen = watchConsole(page);
  const box = dgram.createSocket("udp4");
  const commands = [];
  box.on("message", (msg) => {
    const text = vbanText(msg);
    if (text) commands.push(text);
  });
  await new Promise((resolve, reject) => {
    box.once("error", reject);
    box.bind(6980, CAM5_BOX, resolve);
  });
  let stop = () => {};
  try {
    await page.goto("/");
    const mic = strip(page, "cam5").locator('[data-role="mic"]');
    const off = mic.locator('[data-role="mic-off"]');
    // Only the camera-box strip has the switch; its mic is off before the box sends.
    await expect(page.locator('[data-role="mic"]')).toHaveCount(1);
    await expect(mic).toHaveAttribute("data-live", "false");
    await expect(mic.locator('[data-role="mic-state"]')).toHaveText("Mikrofón vypnutý");
    await expect(off).toHaveText("Vypnúť mikrofón");
    await expect(off).toBeDisabled();

    // The cameraman talks: his stream arrives from the box's address.
    stop = startTone({ port: env.VBAN_PORT, stream: "cam5", channels: 1, from: CAM5_BOX });
    await expect(mic).toHaveAttribute("data-live", "true", { timeout: 10000 });
    await expect(mic.locator('[data-role="mic-state"]')).toHaveText("Mikrofón zapnutý");
    await expect(off).toBeEnabled();

    await off.click();
    await expect(page.locator('[data-role="status"]')).toHaveText(
      "Kamera 5: príkaz na vypnutie mikrofónu odoslaný",
    );
    await expect(off).toBeDisabled(); // while the hub still counts the stream's last packets
    await expect.poll(() => commands.length, { timeout: 5000 }).toBe(3);
    await page.waitForTimeout(300);
    expect(commands.length).toBe(3);
    for (const c of commands) expect(c).toEqual({ name: "cam5", id: commands[0].id, body: "mute" });

    // The box muted: its stream stops, the page shows the mic off and the button disabled.
    stop();
    stop = () => {};
    await expect(mic).toHaveAttribute("data-live", "false", { timeout: 10000 });
    await expect(mic.locator('[data-role="mic-state"]')).toHaveText("Mikrofón vypnutý");
    await expect(off).toBeDisabled();
  } finally {
    stop();
    box.close();
  }
  expect(consoleSeen).toEqual([]);
});

// intercom#53 (owner 29.11.2026: the system must SHOW per camera whether the headset really plays).
// The stand-in box at 127.0.0.85 sends the hub its once-a-second headset report (a VBAN TEXT
// `hs1 ...` on its stream name, as intercom-cambox does): the strip turns green; reports of silence
// while the hub feeds it (the alive pip every 10 s) turn it red for more than 15 s, and the hub's
// /api/status warns that camera's link; a played second makes it green again. "Test slúchadiel"
// plays the test tone into THIS camera's return only (read from the packets the box gets) and the
// result follows the box's reports.
function headsetReport(written) {
  const body = Buffer.from(`hs1 w=${written} r=-30.0 p=ok m=1 st=0 c=1`, "ascii");
  const h = Buffer.alloc(28);
  h.write("VBAN", 0, "ascii");
  h[4] = 0x40; // TEXT
  h[7] = 0x10; // UTF-8
  h.write("cam5", 8, "ascii");
  return Buffer.concat([h, body]);
}

/** The peak sample of a cam5 return audio packet (PCM16 after the 28-byte header), or null. */
function returnPeak(msg) {
  if (msg.length <= 28 || msg.toString("ascii", 0, 4) !== "VBAN" || (msg[4] & 0xe0) !== 0) return null;
  if (msg.toString("ascii", 8, 24).replace(/\0+$/, "") !== "cam5") return null;
  let peak = 0;
  for (let i = 28; i + 1 < msg.length; i += 2) peak = Math.max(peak, Math.abs(msg.readInt16LE(i)));
  return peak;
}

test("a camera box's headset report shows green, red when silent while fed, and the test tone reaches that headset", async ({ page, request }) => {
  test.setTimeout(90000);
  const consoleSeen = watchConsole(page);
  const box = dgram.createSocket("udp4");
  let peaks = [];
  // Since the last report: the peak the stand-in box "played" (what it received).
  let played = 0;
  box.on("message", (msg) => {
    const p = returnPeak(msg);
    if (p !== null) {
      peaks.push(p);
      played = Math.max(played, p);
    }
  });
  await new Promise((resolve, reject) => {
    box.once("error", reject);
    box.bind(6980, CAM5_BOX, resolve);
  });
  // A fixed written level, or "follow": report what really arrived in the last second (as a box
  // whose headset plays what it gets).
  let written = "-20.0";
  const timer = setInterval(() => {
    let w = written;
    if (written === "follow") {
      w = played > 0 ? (20 * Math.log10(played / 32768)).toFixed(1) : "-120.0";
    }
    played = 0;
    box.send(headsetReport(w), env.VBAN_PORT, "127.0.0.1");
  }, 1000);
  try {
    await page.goto("/");
    const headset = strip(page, "cam5").locator('[data-role="headset"]');
    const state = headset.locator('[data-role="headset-state"]');
    // Only the camera-box strip has a headset proof.
    await expect(page.locator('[data-role="headset"]')).toHaveCount(1);
    await expect(headset).toHaveAttribute("data-color", "green", { timeout: 10000 });
    await expect(state).toHaveText("Slúchadlá hrajú");
    const cam5 = async () =>
      (await (await request.get("/api/levels")).json()).cameras.find((c) => c.name === "cam5").headset;
    expect((await cam5()).played_db).toBe(-20);

    // The box writes silence while the hub feeds it the pip: red after more than 15 s.
    written = "-120.0";
    await expect(headset).toHaveAttribute("data-color", "red", { timeout: 40000 });
    await expect(state).toHaveText("Slúchadlá TICHO!");
    expect((await cam5()).state).toBe("silent_while_fed");
    const status = await (await request.get(`http://127.0.0.1:${env.HTTP_PORT}/api/status`)).json();
    const link = status.links.find((l) => l.id === "cam5");
    expect(link.health).toBe("warn");
    expect(link.problems.some((p) => p.startsWith("headset silent while fed"))).toBe(true);

    // It plays again: green at the next report.
    written = "-20.0";
    await expect(headset).toHaveAttribute("data-color", "green", { timeout: 10000 });

    // The test tone: into cam5's return only, -20 dBFS (~3277), far above the -30 dBFS pip (~1036).
    // The box now reports what it really gets: quiet (or the pip) before, the tone during it.
    written = "follow";
    await page.waitForTimeout(2500);
    peaks = [];
    const test_ = headset.locator('[data-role="headset-test"]');
    await expect(test_).toHaveText("Test slúchadiel");
    await test_.click();
    await expect(page.locator('[data-role="status"]')).toHaveText(
      "Kamera 5: testovací tón v slúchadlách (2 s)",
    );
    await expect(test_).toBeDisabled();
    await expect.poll(() => Math.max(0, ...peaks), { timeout: 5000 }).toBeGreaterThan(3000);
    await expect(headset.locator('[data-role="headset-tone"]')).toHaveText("Test: tón prešiel", {
      timeout: 15000,
    });
    expect((await cam5()).tone.result).toBe("heard");
    await expect(test_).toBeEnabled({ timeout: 10000 });
    // A second tone while one plays is refused by the hub (409); none plays now, so this one starts.
    const r = await request.post("/api/cambox/cam5/tone", { data: {} });
    expect(r.status()).toBe(200);
    const busy = await request.post("/api/cambox/cam5/tone", { data: {} });
    expect(busy.status()).toBe(409);
  } finally {
    clearInterval(timer);
    box.close();
  }
  expect(consoleSeen).toEqual([]);
});

// intercom#111: in WebKit the module trapped once while the strips were built (CI 23.12.2026,
// "Out of bounds call_indirect") and the page stayed connected with no fader. A real trap (a tiny
// module whose one function is `unreachable`) stands for it: thrown from a task and from a promise.
const TRAP = `new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([
  0,97,115,109,1,0,0,0, 1,4,1,96,0,0, 3,2,1,0, 7,5,1,1,116,0,0, 10,5,1,3,0,0,11]))).exports.t()`;

for (const [how, code] of [
  ["a task", `setTimeout(() => { ${TRAP} }, 0)`],
  ["a promise", `Promise.resolve().then(() => { ${TRAP} })`],
]) {
  test(`a WASM trap in ${how} reloads the page with its faders (every engine)`, async ({ page }) => {
    await page.goto("/");
    await expect(page.locator('[data-role="strip"]')).toHaveCount(NAMES.length);
    await page.evaluate(() => (document.body.dataset.old = "1"));
    const told = page.waitForRequest((r) => r.url().endsWith("/api/page-trap") && r.method() === "POST");
    await page.evaluate(`{ ${code}; } void 0`);
    expect((await told).postDataJSON()).toEqual({ message: expect.stringMatching(/unreachable/i), reloading: true });
    await expect(page.locator("body[data-old]")).toHaveCount(0);
    await expect(page.locator('[data-role="strip"]')).toHaveCount(NAMES.length);
  });
}

test("a page that traps on every load stops reloading after three (every engine)", async ({ page }) => {
  let loads = 0;
  // Not addInitScript: WebKit mutes an error thrown there ("Script error.", no error object). An
  // evaluate that meets the reload is dropped; the next load's own one follows.
  page.on("load", () => {
    loads++;
    // WebKit's "internal error" takes the session storage with it: the count must not live there.
    page.evaluate(`sessionStorage.clear(); setTimeout(() => { ${TRAP} }, 0); void 0`).catch(() => {});
  });
  await page.goto("/");
  // Room for a reload that fails and is tried again 3 s later.
  await expect.poll(() => loads, { timeout: 15000 }).toBe(4);
  await expect(page.locator('[data-role="trap"]')).toHaveText(
    "Stránka v prehliadači opakovane padá.",
  );
  // Longer than the 3 s after which a reload that failed is tried again.
  await page.waitForTimeout(4000);
  expect(loads).toBe(4);
  // The tray only hides its window on close, so the way out is on the page itself, and it counts anew.
  await page.locator('[data-role="trap-reload"]').click();
  await expect.poll(() => loads, { timeout: 15000 }).toBe(8);
});

// intercom#111: in WebKit the reload itself once ended in "WebKit encountered an internal error" (dev
// run 51856860235), which leaves the old page in place with its dead module.
test("a reload that fails is tried again until the page is new (every engine)", async ({ page }) => {
  await page.goto("/");
  await expect(page.locator('[data-role="strip"]')).toHaveCount(NAMES.length);
  await page.evaluate(() => (document.body.dataset.old = "1"));
  let tries = 0;
  // "aborted" keeps the old page, as that error did; a refused one would put up an error page.
  await page.route("/", (route) => (++tries <= 2 ? route.abort("aborted") : route.continue()));
  await page.evaluate(`setTimeout(() => { ${TRAP} }, 0); void 0`);
  await expect.poll(() => tries, { timeout: 15000 }).toBe(3);
  await expect(page.locator("body[data-old]")).toHaveCount(0);
  await expect(page.locator('[data-role="strip"]')).toHaveCount(NAMES.length);
});

test("an ordinary script error never reloads the page (every engine)", async ({ page }) => {
  await page.goto("/");
  await expect(page.locator('[data-role="strip"]')).toHaveCount(NAMES.length);
  await page.evaluate(() => {
    document.body.dataset.old = "1";
    setTimeout(() => {
      throw new Error("not a trap");
    }, 0);
  });
  await page.waitForTimeout(1000);
  await expect(page.locator("body[data-old]")).toHaveCount(1);
});
