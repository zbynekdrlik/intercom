---
paths:
  - "ui/src/usage.rs"
  - "ui/src/usage_logic.rs"
  - "ui/src/levels.rs"
  - "ui/src/phone/view.rs"
  - "ui/tests/it/usage*"
  - "hub/src/ui_usage*.rs"
  - "hub/tests/it/ui_usage_75.rs"
  - "tray/src/lib.rs"
  - "tray/src/linux.rs"
  - "tests/e2e/ui-usage.spec.js"
  - "tests/fixtures/ui_usage_batch.json"
---

# The UI's per-control usage log (intercom#75, the fleet rule airuleset#1450)

Owner 7.12.2026: UI kept being built that nobody uses, with no way to tell. Every control of every
UI here is recorded from the day it ships; adding or removing a control is judged from the
summary. Pattern: songplayer issue 256. Design: issue 75 comments 7624798507 + 7624984678.

## How it works

- **The pages (`ui/src/usage.rs` glue, `ui/src/usage_logic.rs` pure).** `start()` installs it for
  the shell's page (`levels`, `phone`); the wasm tests never install it. ONE capture-phase listener
  on `document` per `click` / `change` / `submit`. A use counts only inside a control
  (`CONTROL_SELECTOR`: `button, input, select, textarea, a[href], [role=button]`); a submit is its
  `<form>`'s (`control_for`). Name = the nearest `data-role`, prefixed by the nearest `data-name`
  (the strip's slider): `cam3:slider`, `cam3:mute`, `cam3:mic-off`, `master:slider`, `pip`,
  `mic-toggle`, `settings-open`, `name-form`, `picture-wrap`, `lost-retry`, `tap-sound`. No hook =
  `<tag>` (a visible gap). One `page` event per load once the page is visible. Buffered; POSTed to
  the page's OWN listener every 10 s, at once at 200, by `navigator.sendBeacon` on hide / pagehide.
  A failed send is dropped (statistics: never a status line).
- **A NEW CONTROL NEEDS ITS OWN `data-role`.** `ui/tests/it/usage_dom_75.rs` mounts both pages and
  fails on any element matching `CONTROL_SELECTOR` without its own `data-role` (one inside a
  hooked container would otherwise borrow the container's name: review round 1, the phone's two
  layer buttons got `lost-retry` / `tap-sound` for it); add the new control's name to its list.
- **Excluded:** `navigator.webdriver === true` (every Playwright run, the boxes' post-deploy
  checks) or the `intercom_no_usage` localStorage key. The usage E2E opts back in with an init
  script making `navigator.webdriver` read `false` (`asAPerson`); every other spec records nothing.
- **The tray** (`tray/src/lib.rs` `post_usage` / `record_use`, `linux.rs`): each menu item posts
  page `tray`, control `open` / `copy-url` / `exit` (the question window: `access-yes` / `access-no`) to the control listener from a short-lived
  thread (Exit inline, `USAGE_TIMEOUT` 300 ms). The window's page records itself.
- **Routes (`hub/src/ui_usage_http.rs`).** `POST /api/ui-usage` on BOTH listeners: `:8790` takes
  only page `phone`, `:8791` only `levels` / `tray` (and keeps its loopback Host / Origin guard).
  Body read as bytes whatever the content type (sendBeacon = `text/plain`), <= 32 KiB (413), typed
  parse (`ui_usage::parse_batch`): 1..200 events, control <= 64 of `a-z 0-9 _ : < > -`, empty only
  for kind `page`, `ts_ms` at most 1 h old (`MAX_EVENT_AGE_MS`: review round 1, a backdated event
  got around the daily cap into every past day) and capped at the hub's clock; else 400 + a fixed
  text. A token bucket per listener (burst 30, 2/s), taken BEFORE the parse -> 429; a full writer
  queue -> 503; stored -> 204.
  `GET /api/ui-usage/summary?days=N` (1..400, default 400) on `:8791` ONLY: `{now_ms, days,
  from_day, to_day, events, loaded, dropped_events, dropped_batches, bad_lines, write_errors,
  rows: [{page, control, kind, count, days_used, first_ms, last_ms}]}`, most used first; the
  window = the last N local calendar days, today included. No live-window column: the intercom has
  no on-air notion of its own.
- **Store (`hub/src/ui_usage_store.rs`).** `<levels_file dir>/ui-usage/YYYY-MM.jsonl` (the unit's
  `StateDirectory`; no unit or config change), one JSON line per event, appended by ONE `ui-usage`
  OS thread fed by a bounded `sync_channel` (64 batches, `try_send`: the handler never waits).
  At start the thread replays the kept files into a LOCAL aggregate and swaps it in (a summary
  never waits on the files); a bad line counts in `bad_lines`. Per local day (`libc::localtime_r`,
  the box's zone) and PER PAGE at most 10 000 events and 500 keys (`dropped_events`, one warn at
  the first): a flood on the public phone listener never takes the cutters' (`levels`, `tray`)
  quota, and with the 1 h age bound it can make the box write at most ~1 MB a day. Retention 400
  days: older day buckets leave the aggregate and whole month files are deleted, at start and when
  the local day changes. A failed write warns once per transition (`write_errors`); usage is never
  fatal. Nothing runs on hub-mix.

## Reading it (the owner's question "which controls are used?")

On a strih box: `curl -s http://127.0.0.1:8791/api/ui-usage/summary | jq '.rows[] | [.page,
.control, .kind, .count, .days_used]'` (`?days=30` for the last month). The files are
`/var/lib/intercom-hub/ui-usage/*.jsonl`. A control that never shows up after a few events is a
removal candidate; a `<tag>` row is a control without a hook (a bug: give it a `data-role`).

## Tests

- `hub/tests/it/ui_usage_75.rs`: the wire (the shared fixture `tests/fixtures/ui_usage_batch.json`,
  every refusal), the calendar, the aggregate (counts, days, first/last, caps, retention), the
  store (append, restart replay, a bad line, an old month deleted, a failing dir), the routes on a
  real listener (both pages, the tray's exact body, the guard, 413, the bucket, the summary only on
  `:8791`), the `main.rs` wiring.
- `ui/tests/it/usage_75.rs` (host: naming, exclusion, buffer, the fixture), `ui/tests/it/usage_dom_75.rs`
  (wasm: every control of both pages named), `tray/tests/tray_75_usage.rs` (the body, the post, a
  refusal, the thread).
- `tests/e2e/ui-usage.spec.js` (project `levels`, the real hub): the level page's mute twice + a
  keyboard fader step + the page view via the 10 s flush (a label click is no row); the phone page
  on the main listener: the first-visit name sheet (input `change`, `name-save` click, `name-form`
  submit) + settings open/close + the page view via sendBeacon on hide (a still frame for the
  picture, as `phone.spec.js`); an automated session records nothing. Clean console in each.

## Live check after a hub install (camera-box installs releases)

`curl -s http://127.0.0.1:8791/api/ui-usage/summary` on strih-snv / strih-pp -> `loaded: true`,
`write_errors: 0`; open the level page from the tray, toggle a mute, wait 10 s: a `levels
<slider>:mute click` row; the tray's "Kopírovať URL": a `tray copy-url click` row; a phone opening
interkom: a `phone  page` row after it locks or leaves. `/var/lib/intercom-hub/ui-usage/` holds the
month file.
