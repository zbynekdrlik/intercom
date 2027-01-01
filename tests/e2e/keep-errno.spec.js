// intercom#151: WebKit on Linux pauses a thread with a signal whose handler overwrites errno, and a
// pause in the middle of a number makes libwebrtc refuse a good ICE candidate: the page's process
// dies. The WebKit projects run with keep-errno.so, which puts errno back.
"use strict";
const fs = require("fs");
const { execFileSync, spawnSync } = require("child_process");
const { test, expect } = require("@playwright/test");

/** The page processes of the browser this worker started. */
function pageProcesses() {
  const parent = new Map();
  const pages = [];
  for (const pid of fs.readdirSync("/proc").filter((d) => /^\d+$/.test(d))) {
    let stat;
    try {
      stat = fs.readFileSync(`/proc/${pid}/stat`, "utf8");
    } catch (e) {
      if (e.code === "ENOENT" || e.code === "ESRCH") continue; // it ended meanwhile
      throw e;
    }
    const end = stat.lastIndexOf(")");
    parent.set(Number(pid), Number(stat.slice(end + 2).split(" ")[1]));
    if (/^(WebKit|WPE)WebPro/.test(stat.slice(stat.indexOf("(") + 1, end))) pages.push(Number(pid));
  }
  const ours = (pid) => pid === process.pid || (pid > 1 && ours(parent.get(pid) || 0));
  return pages.filter(ours);
}

test("the page's process pauses through the library that keeps errno", async ({ page }, testInfo) => {
  await page.goto("about:blank");
  const pids = pageProcesses();
  expect(pids.length, "the page's process is found").toBeGreaterThan(0);
  for (const pid of pids) {
    const maps = fs.readFileSync(`/proc/${pid}/maps`, "utf8");
    expect(maps.includes("/keep-errno.so"), "it carries the library").toBe(true);
    // WebKit's own library takes sigsuspend from outside, so the preloaded one answers it.
    const webkit = maps.match(/\/\S+\/lib(?:WPEWebKit|webkitgtk)-\S+/);
    expect(webkit, "WebKit's library is mapped").not.toBeNull();
    const imports = execFileSync("nm", ["-D", "--undefined-only", webkit[0]], { encoding: "utf8", maxBuffer: 1 << 26 });
    expect(/\bsigsuspend\b/.test(imports), "it pauses a thread with sigsuspend").toBe(true);
  }

  const check = testInfo.outputPath("keep-errno-check");
  execFileSync("cc", ["-O1", "-Wall", "-Werror", "-D_GNU_SOURCE", "-o", check, require.resolve("./keep-errno-check.c")]);
  // Without the library the pause leaves EINTR (4): the check sees the fault it is there for.
  const bare = spawnSync(check, { encoding: "utf8" });
  expect([bare.status, bare.stdout]).toEqual([1, "errno after the pause: 4\n"]);
  const env = { ...process.env, LD_PRELOAD: testInfo.project.use.launchOptions.env.LD_PRELOAD };
  expect(execFileSync(check, { env, encoding: "utf8" })).toBe("errno after the pause: 0\n");
});
