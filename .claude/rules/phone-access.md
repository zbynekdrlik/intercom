---
paths:
  - "hub/src/phone_access*.rs"
  - "hub/src/phone_access/**"
  - "hub/src/phone_voucher_http.rs"
  - "ui/src/access.rs"
  - "ui/src/phone/mod.rs"
  - "ui/src/phone_logic.rs"
  - "tray/src/linux_question.rs"
  - "tests/e2e/access.spec.js"
---

# The cutter approves the phones (intercom#115, owner 23.12.2026)

- The browser's key is an `HttpOnly` cookie, not `localStorage`: Safari deletes script-written storage
  after 7 days without a visit. An installed iPhone web app and Safari have separate cookies, so one
  phone can be two entries.
- `[phone_access] learn_until` (UTC day): before it every phone whose WebRTC connection came up is put on the list (20 per address); a
  phone the cutter took off or refused is not. No table = every phone joins.
- The box's clock can be wrong at start: judge an age, never delete for it. `now_s` never reads before the hub's build, and the learning days end for good only after the clock said so for an hour.
- The list is `phones.json` beside `levels_file`. Deleting it makes the whole crew ask again.
- `[phone_access]` needs a `[[level]]`: the cutter's routes are on the loopback listener.
- The question window never takes the focus, and its buttons wait 1 s: the next question appears
  under the mouse that answered the last one.
- The window is one the window manager does not manage (`WindowType::Popup`): Openbox puts the focused
  full-screen window over every managed one, "always on top" included, so vswitcher hid the question
  (strih-snv, 29.12.2026). Check a tray window over vswitcher, not over an empty desktop.
- Check the window under `xvfb-run` + openbox with an xterm as the focused window: `/api/phone/access`
  asked twice with one made-up cookie (`interkom_device=` + 64 hex) makes a question.
- The picture, `/api/state` and `/api/ice` stay open to everybody, as before; the approval is for the sound.
- **One approval at every venue** (`hub/src/phone_voucher_http.rs`, `[phone_access] other_hubs`): the
  cookie belongs to one host name, so the page fetches a voucher from the other hub with that hub's
  cookie and its own hub has it confirmed there. It works while both hub names are one site
  (`*.newlevel.media`, https): only then is the `SameSite=Lax` cookie sent, in Safari too.
  - The voucher answer never sets a cookie: Safari cuts one from another address to 7 days.
  - An iPhone web app on the home screen has cookies of its own, one jar per app: the PP app does not
    have the SNV app's key, so there the cutter is asked as before. The same phone in Safari works.
  - A browser writes every failed request into the console, so the own hub looks first which hubs
    answer, and a "no" is a 200. Left: the phone itself cannot reach a hub that its own hub reaches.
  - Chrome asks the user before a public page reaches a private address: a phone on SNV's Wi-Fi that
    opens PP's page, when the router gives SNV's name a local address.
  - Only a cutter's yes given at that hub is passed on: never an approval that came by a voucher, and
    not one of the learning days (`learned` in `phones.json`; lists from before 2.1.0 lack the mark, so
    SNV's crew of 27.12.2026 counts everywhere).
  - A turned-away phone brings its voucher too: the hub does not let it in and remembers its approval
    at the other hub, so a cleared cookie does not help it. A key that was never seen together with
    that approval (the home-screen app beside Safari) cannot be linked.
  - Another name of the same hub (`interkom-snv.newlevel.media`) has cookies of its own: a phone
    approved under it is found only when the other hub's `other_hubs` lists that name too.
  - E2E: two names under `venue.localhost` (`a.localhost` and `b.localhost` are two sites). The hub
    looks them up itself: CI's container gets them by `--add-host`, dev1 by systemd-resolved.
