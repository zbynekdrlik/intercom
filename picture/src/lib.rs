//! The phones' picture (intercom#103): the wire between `intercom-picture`, which encodes
//! vswitcher's picture on the graphics card, and the hub, which sends it to the phones.
//!
//! Two processes on purpose: the hub locks all its memory and mixes the headsets in real time, so
//! no graphics driver may live in it. The program serves a unix socket ([`server`]); the hub
//! connects, says what it wants ([`wire::Wish`]) and gets finished H.264 pictures ([`wire`]).
pub mod annexb;
pub mod server;
pub mod wire;

/// Where the program listens unless told otherwise. Its unit makes the directory.
pub const DEFAULT_SOCKET: &str = "/run/intercom-picture/picture.sock";
