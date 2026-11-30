//! The camera box intercom service (intercom#55): the cameraman's headset, to and from every
//! configured hub. It runs apart from the camera program, so neither restarts the other.
//!
//! Start reading at [`gate`] (who may get the mic).

pub mod config;
pub mod gate;
pub mod hubs;
pub mod limiter;
pub mod playback_stall;
pub mod receive_watch;
pub mod return_queue;
pub mod wire;
