// Builds keep-errno.c once per run (Playwright's global setup) and names it to the WebKit projects
// (intercom#151). No compiler = the run fails, as the pages would die at random without it.
"use strict";
const fs = require("fs");
const os = require("os");
const path = require("path");
const { execFileSync } = require("child_process");

const DIR = path.join(os.tmpdir(), `intercom-keep-errno-${process.env.INTERKOM_E2E_PORT || 8792}`);
const LIB = path.join(DIR, "keep-errno.so");

module.exports = function build() {
  fs.mkdirSync(DIR, { recursive: true });
  const source = path.resolve(__dirname, "keep-errno.c");
  execFileSync(
    "cc",
    ["-shared", "-fPIC", "-O1", "-Wall", "-Werror", "-D_GNU_SOURCE", "-o", LIB, source, "-ldl"],
    { stdio: "inherit" },
  );
};
module.exports.launchOptions = { env: { ...process.env, LD_PRELOAD: LIB } };
