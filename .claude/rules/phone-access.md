---
paths:
  - "hub/src/phone_access*.rs"
  - "ui/src/access.rs"
  - "tray/src/linux_question.rs"
  - "tests/e2e/access.spec.js"
---

# The cutter approves the phones (intercom#115, owner 23.12.2026)

- The browser's key is an `HttpOnly` cookie, not `localStorage`: Safari deletes script-written storage
  after 7 days without a visit. An installed iPhone web app and Safari have separate cookies, so one
  phone can be two entries.
- `[phone_access] learn_until` (UTC day): before it every phone whose WebRTC connection came up is put on the list (20 per address); a
  phone the cutter took off or refused is not. No table = every phone joins (strih-pp until it gets
  its own date).
- The box's clock can be wrong at start: judge an age, never delete for it. `now_s` never reads before the hub's build, and the learning days end for good only after the clock said so for an hour.
- The list is `phones.json` beside `levels_file`. Deleting it makes the whole crew ask again.
- `[phone_access]` needs a `[[level]]`: the cutter's routes are on the loopback listener.
- The question window never takes the focus, and its buttons wait 1 s: the next question appears
  under the mouse that answered the last one.
- Check the window under `xvfb-run` + openbox with an xterm as the focused window: `/api/phone/access`
  asked twice with one made-up cookie (`interkom_device=` + 64 hex) makes a question.
- The picture, `/api/state` and `/api/ice` stay open to everybody, as before; the approval is for the sound.
- One approval for both venues is not built: the cookie belongs to one host name (open line on #115).
