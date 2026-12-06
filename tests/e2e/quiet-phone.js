// Init script for the specs that run the phone page on the STUB hub (stub_hub.py: the picture and
// the `/api/ice` modes) and do not test its audio: picture-sw*.spec.js and ice.spec.js.
// intercom#42: the page's audio is a native RTCPeerConnection to the hub's own WebRTC leg, which the
// stub does not have (the audio is tested against the REAL hub: phone.spec.js and webrtc.spec.js in
// the `webrtc` project). So, before app.js runs:
// - every RTCPeerConnection records the ICE servers it is built with (`window.__pcIce`: the list,
//   or null when the page left the browser's default);
// - the page's offer (`POST /api/phone/offer`) is recorded (`window.__offers`: its body) and then
//   held forever, a hub that never answers: no request leaves the page, so the stub logs nothing
//   and the page stays quiet (its connect watchdog rebuilds the session every 15 s, silently).
// It replaces the Janus double (fake-janus-server.js) these specs used until Janus went in 1.9.43.
(() => {
  const RealPc = window.RTCPeerConnection;
  window.__pcIce = [];
  if (RealPc) {
    window.RTCPeerConnection = class extends RealPc {
      constructor(cfg, ...rest) {
        window.__pcIce.push(cfg && cfg.iceServers ? JSON.parse(JSON.stringify(cfg.iceServers)) : null);
        super(cfg, ...rest);
      }
    };
  }
  window.__offers = [];
  const realFetch = window.fetch.bind(window);
  window.fetch = (input, init) => {
    const url = typeof input === "string" ? input : input && input.url;
    const method = ((init && init.method) || "GET").toUpperCase();
    if (method === "POST" && url && new URL(url, location.href).pathname === "/api/phone/offer") {
      let body = null;
      try {
        body = JSON.parse(init.body);
      } catch (e) {
        body = { unparsable: true };
      }
      window.__offers.push({ at: Date.now(), display: body.display, replaces: body.replaces, hasSdp: !!body.sdp });
      return new Promise(() => {});
    }
    return realFetch(input, init);
  };
})();
