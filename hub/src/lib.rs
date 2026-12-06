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
//! M1 scope is the VBAN leg + the engine + observability. The MiniFuse/PipeWire adapter (cutters,
//! speakers, line-3/4, the −8/−10 dB program refs into the cans), Janus + the phone PWA + the
//! Interkom video, and the cut-over are M2/M3/M4 — those participants are declared in the matrix
//! with `adapter = "none"` and are computed by the engine but not yet delivered.

pub mod alsa_card;
pub mod alsa_leg;
pub mod alsa_spec;
pub mod block_clock;
// The part-1 connector -> HDMI PCM matcher (issue 1424). The hub's own copy since the split from
// camera-box (intercom#1): camera-box keeps the appliance copy and its C-twin parity test against the
// OBS output module, so both sides pick the PCM by ONE rule. Std-only.
pub mod dante_guard;
pub mod dlink_leg;
pub mod drm_output_audio_match;
pub mod engine;
pub mod hdmi_audio;
pub mod hdmi_leg;
pub mod http;
pub mod http_serve;
pub mod inputs;
pub mod janus_codec;
pub mod janus_pacing;
pub mod janus_relay;
pub mod janus_rtp;
pub mod janus_sender;
pub mod janus_ws_guard;
pub mod levels;
pub mod levels_http;
pub mod local_audio;
pub mod matrix;
pub mod mix_thread;
pub mod mulaw;
pub mod ndi_video;
pub mod pip;
pub mod pipe_fill;
pub mod pktinfo;
pub mod return_addr;
pub mod state;
pub mod turn;
pub mod ui_assets;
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
