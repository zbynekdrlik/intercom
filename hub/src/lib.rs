//! `intercom-hub` — the strih-snv intercom mix-minus (N-1) hub (issue 1345 M1).
//!
//! One tokio daemon on the strih-snv Linux notebook that replaces the Windows VB-Matrix's static
//! N-1 intercom for the VBAN world (the 7 camboxes) FIRST. It loads a declarative routing
//! [`matrix::Matrix`] from `intercom.toml` (GENERATED from the live VB-Matrix XML by
//! `scripts/vbmatrix_to_intercom_toml.py`, never a GUI); runs the [`engine::Engine`] N-1 mixer (for
//! every output channel, the sum of the routed input channels with gain, structurally EXCLUDING a
//! participant's own source — mix-minus); speaks byte-identical VBAN to the camboxes via
//! [`vban_io`] (recv + demux by stream name into per-participant jitter buffers; send `camN` stereo
//! PCM16 back to `camN.lan:6980`); and exposes [`state`] over [`http`] (`/api/state` JSON + a 1 Hz
//! `/ws` push + `/api/version`).
//!
//! Besides the VBAN legs it runs the local card / PipeWire / HDMI / Dante legs, the phones' in-hub
//! WebRTC leg (intercom#42; the Janus audiobridge leg it replaced was removed in 1.9.43) with the
//! phone PWA, and the Interkom picture. A participant declared with `adapter = "none"` is computed
//! by the engine but not delivered.

pub mod alsa_card;
pub mod alsa_leg;
pub mod alsa_spec;
pub mod block_clock;
pub mod cambox_mute;
pub mod config_api;
// The part-1 connector -> HDMI PCM matcher (issue 1424). The hub's own copy since the split from
// camera-box (intercom#1): camera-box keeps the appliance copy and its C-twin parity test against the
// OBS output module, so both sides pick the PCM by ONE rule. Std-only.
pub mod dante_guard;
pub mod dlink_leg;
pub mod drm_output_audio_match;
pub mod engine;
pub mod hdmi_audio;
pub mod hdmi_leg;
pub mod headset_proof;
pub mod http;
pub mod http_serve;
pub mod inputs;
pub mod levels;
pub mod levels_http;
pub mod local_audio;
pub mod matrix;
pub mod mix_thread;
pub mod ndi_video;
pub mod phone_away;
pub mod phone_codec;
pub mod phone_pacing;
pub mod pip;
pub mod pipe_fill;
pub mod pktinfo;
pub mod return_addr;
pub mod rig_api;
pub mod state;
pub mod status;
pub mod turn;
pub mod ui_assets;
pub mod ui_usage;
pub mod ui_usage_http;
pub mod ui_usage_store;
pub mod vban_classify;
pub mod vban_io;
pub mod vban_rate;
pub mod webrtc_http;
pub mod webrtc_leg;
pub mod webrtc_room;
pub mod webrtc_signal;
pub mod webrtc_turn;

// The clock crossing, shared with the cambox service since intercom#55 (crate `intercom-audio`),
// under the paths it always had here.
pub use intercom_audio::{asrc, fir, vban_jitter};
