# Autopilot log

One line per ticket: issue, commits, tests, decisions, PR.

- #80 (cutter switches a cameraman's mic OFF from the level page) — d1e6a48 vban `VbanText`, 260ae55 cambox `Mute::remote` (cause `cutter`, no epoch bump), e7cc5d1 hub `POST /api/cambox/{name}/mute` (TEXT `mute` x3, one id, to `ReturnAddrs::current`) + `/api/levels` `cameras`, 408f3ae level page switch, 50a7d51 review round 1 (no allocation per audio packet in the HubLink lock, honest status text, hold until the poll shows off); tests `hub/tests/cambox_mute_80.rs`, `cambox/tests/hub_mute_80.rs`, `ui/tests/mic_80.rs`, `ui/tests/mic_dom_80.rs`, `levels.spec.js` mute test; PR #81 merged 9d0ddfa (v1.9.55). Off only by owner ruling; needs camera-box to install the hub AND the cambox package.
