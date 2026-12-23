// The REAL hub with a picture for the phones (intercom#103): webrtc-hub.js's hub with `[video]`, and
// `intercom-picture-clip` in the place of `intercom-picture`, which needs a graphics card. It serves
// two recorded H.264 files (fixtures/picture-{large,small}.h264: 640x360 and 320x180, 30 pictures a
// second, the middle red / green / blue for half a second each) on the same socket.
"use strict";
const fs = require("fs");
const path = require("path");
const { spawn } = require("child_process");
const { hubAt, BASE } = require("./webrtc-hub");

const CLIP_BIN = process.env.INTERCOM_PICTURE_CLIP || path.resolve(__dirname, "../../target/release/intercom-picture-clip");
const VIDEO = '\n[video]\nsocket = "@RUN_DIR@/picture.sock"\n';
const hub = hubAt({
  httpPort: BASE + 4,
  vbanPort: BASE + 5,
  udpPort: BASE + 6,
  name: "picture",
  extraToml: VIDEO,
});
const file = (name) => path.join(__dirname, "fixtures", name);

/** Start the picture for the hub in `runDir`; `stop()` resolves once its process is gone. */
function startPicture(runDir = hub.RUN_DIR) {
  if (!fs.existsSync(CLIP_BIN)) {
    throw new Error(`no ${CLIP_BIN} (cargo build --release -p intercom-picture, or set INTERCOM_PICTURE_CLIP)`);
  }
  const args = [path.join(runDir, "picture.sock"), file("picture-large.h264"), file("picture-small.h264")];
  const child = spawn(CLIP_BIN, args, { stdio: "inherit" });
  const gone = new Promise((resolve) => child.once("exit", resolve));
  return {
    stop() {
      child.kill("SIGKILL");
      return gone;
    },
  };
}

module.exports = { ...hub, startPicture, VIDEO };
