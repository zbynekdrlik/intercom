//! The camera box intercom service (intercom#55): the cameraman's headset, to and from its one
//! hub. It runs apart from the camera program, so neither restarts the other.
//!
//! Start reading at [`service`] (the threads) and [`gate`] (who may get the mic).

pub mod alsa_card;
pub mod audio_loop;
pub mod audio_sched;
pub mod button;
pub mod button_reader;
pub mod card;
pub mod config;
pub mod evdev;
pub mod gate;
pub mod hub;
pub mod lead;
pub mod levels;
pub mod limiter;
pub mod mute;
pub mod playback_stall;
pub mod receive_watch;
pub mod receiver;
pub mod report;
pub mod resolver;
pub mod return_queue;
pub mod sender;
pub mod service;
pub mod state_api;
pub mod status;
pub mod voice;
pub mod wire;
