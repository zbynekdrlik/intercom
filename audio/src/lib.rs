//! `intercom-audio`: how a stream of audio packets crosses into another clock (intercom#55).
//!
//! The hub and the cambox service both play a network stream on a clock its sender does not know.
//! They share ONE implementation of that crossing: the fixed-target fill controller
//! ([`vban_jitter`]), the resampler and its rate controller ([`asrc`]), and the filter design under
//! it ([`fir`]), and the real-time class of one thread ([`realtime`], moved from the hub's
//! `mix_thread`) and the lock such a thread may wait for ([`pi_mutex`]). The three files moved here UNCHANGED from the hub, which re-exports them under
//! their old paths, so the hub's code and tests did not change.

pub mod asrc;
pub mod block_clock;
pub mod fir;
pub mod pi_mutex;
pub mod realtime;
pub mod vban_jitter;
