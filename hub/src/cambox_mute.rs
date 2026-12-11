//! The cutter switches a cameraman's mic OFF from the level page (intercom#80, owner 11.12.2026:
//! "strihač v tej appke vie vypnúť na diaľku mikrofón kameramanovi").
//!
//! The hub sends the camera box a VBAN TEXT packet ([`intercom_vban::VbanText`], body
//! [`MUTE_COMMAND`]) on the camera's own return stream name, to the address its return audio goes
//! to now ([`ReturnAddrs::current`]: the learned source of its stream, else the TOML host), port
//! 6980. UDP, so it goes [`MUTE_REPEATS`] times [`MUTE_GAP`] apart with ONE command id (the frame
//! counter): the box treats the copies as one command. The box takes it only from its configured
//! hub's address and with its own stream name, mutes an open mic and leaves a muted one alone; the
//! cameraman unmutes with his button as before. Off only: there is no unmute command.
//!
//! Which cameras: every participant of role `cambox` with a VBAN return leg
//! (`Matrix::vban_outputs`). A camera's mic is LIVE while its stream arrives: a muted box sends
//! nothing ([`MIC_LIVE_MS`]).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;

use crate::headset_proof::{HeadsetView, Proofs};
use crate::matrix::{Matrix, CAMBOX_ROLE};
use crate::return_addr::ReturnAddrs;
use crate::state::HubState;

/// The command's body; the camera box matches it exactly (the one shared constant).
pub const MUTE_COMMAND: &str = intercom_vban::VBAN_TEXT_MUTE;

/// Copies of one command (UDP may lose one).
pub const MUTE_REPEATS: usize = 3;

/// The pause between two copies.
pub const MUTE_GAP: Duration = Duration::from_millis(20);

/// A camera's mic counts as live while its last packet is younger than this. A box sends a packet
/// every 2.7 ms while unmuted and nothing while muted.
pub const MIC_LIVE_MS: u64 = 1000;

/// One camera that can be muted: its participant name, its output slot (the order of
/// `Matrix::vban_outputs`, the index into [`ReturnAddrs`]) and the stream name the box listens to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CamboxLeg {
    pub name: String,
    pub slot: usize,
    pub stream: String,
    /// The participant id (the engine's output index: the headset test tone, intercom#53).
    pub id: usize,
    /// The stream the box sends (its mic's, and its headset report's, intercom#53).
    pub in_stream: Option<String>,
}

/// Every `cambox` participant with a VBAN return leg, in slot order: the one walk the mute
/// command and the headset proofs share.
pub fn cambox_legs(matrix: &Matrix) -> Vec<CamboxLeg> {
    matrix
        .vban_outputs()
        .into_iter()
        .enumerate()
        .filter(|(_, (id, _, _))| matrix.participants[*id].role == CAMBOX_ROLE)
        .map(|(slot, (id, stream, _))| CamboxLeg {
            name: matrix.participants[id].name.clone(),
            slot,
            stream,
            id,
            in_stream: matrix.participants[id].in_stream.clone(),
        })
        .collect()
}

/// Where a mute command for one camera goes now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuteTarget {
    pub name: String,
    pub stream: String,
    pub addr: SocketAddr,
}

/// Why a camera cannot be muted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MuteRefusal {
    /// No camera of that name on this hub.
    Unknown,
    /// The camera's address is not known (its host did not resolve and it never sent).
    Unresolved,
}

/// The cameras of one hub and the return-address table their legs share with the block loop.
#[derive(Clone, Default)]
pub struct Cameras {
    legs: Vec<CamboxLeg>,
    addrs: Arc<Mutex<ReturnAddrs>>,
    /// Their headset proofs (intercom#53): the hub's shared ones once [`Cameras::with_proofs`]
    /// set them, else none (no camera shows a `headset`, every tone is a 404).
    proofs: Proofs,
}

impl Cameras {
    /// Every `cambox` participant with a VBAN return leg, in slot order.
    pub fn from_matrix(matrix: &Matrix, addrs: Arc<Mutex<ReturnAddrs>>) -> Self {
        Cameras {
            legs: cambox_legs(matrix),
            addrs,
            proofs: Proofs::default(),
        }
    }

    /// The hub's shared headset proofs (the receive task feeds them, intercom#53).
    pub fn with_proofs(mut self, proofs: Proofs) -> Self {
        self.proofs = proofs;
        self
    }

    pub fn proofs(&self) -> &Proofs {
        &self.proofs
    }

    pub fn legs(&self) -> &[CamboxLeg] {
        &self.legs
    }

    /// Where `name`'s mute command goes now. The table's lock is held only for the copy.
    pub fn target(&self, name: &str) -> Result<MuteTarget, MuteRefusal> {
        let leg = self
            .legs
            .iter()
            .find(|l| l.name == name)
            .ok_or(MuteRefusal::Unknown)?;
        let addr = self
            .addrs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current(leg.slot)
            .ok_or(MuteRefusal::Unresolved)?;
        Ok(MuteTarget {
            name: leg.name.clone(),
            stream: leg.stream.clone(),
            addr,
        })
    }

    /// Each camera's mic state and headset proof for `GET /api/levels`, from the hub's latest
    /// snapshot.
    pub fn mics(&self, snapshot: &HubState) -> Vec<CameraMic> {
        let headsets = self.proofs.views(std::time::Instant::now());
        self.legs
            .iter()
            .map(|leg| {
                let last_rx_age_ms = snapshot
                    .participants
                    .iter()
                    .find(|p| p.name == leg.name)
                    .and_then(|p| p.last_rx_age_ms);
                CameraMic {
                    name: leg.name.clone(),
                    mic_live: mic_live(last_rx_age_ms),
                    last_rx_age_ms,
                    headset: headsets
                        .iter()
                        .find(|(name, _)| *name == leg.name)
                        .map(|(_, view)| view.clone()),
                }
            })
            .collect()
    }
}

/// One camera on `GET /api/levels` `cameras` (additive, intercom#80).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CameraMic {
    /// The participant name; the level page puts it on the strip whose only source it is.
    pub name: String,
    /// Its stream arrives now, so the mic is open.
    pub mic_live: bool,
    /// Since its last packet, null before the first one.
    pub last_rx_age_ms: Option<u64>,
    /// What its headset plays, from the box's reports (intercom#53); omitted for a camera the
    /// hub cannot prove (a cambox leg without an incoming stream).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headset: Option<HeadsetView>,
}

/// Whether a camera whose last packet is `last_rx_age_ms` old has its mic open.
pub fn mic_live(last_rx_age_ms: Option<u64>) -> bool {
    last_rx_age_ms.is_some_and(|age| age < MIC_LIVE_MS)
}

/// A command id for one click: the wall clock in ms (wrapping), so a restarted hub never repeats
/// the id the box saw last within its 2 s repeat window.
pub fn command_id() -> u32 {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    ms as u32
}

/// The command's bytes for `target` with `id`.
pub fn mute_packet(target: &MuteTarget, id: u32) -> Vec<u8> {
    intercom_vban::VbanText::encode(&target.stream, id, MUTE_COMMAND)
}

/// Send the command `repeats` times `gap` apart from a fresh ephemeral IPv4 socket (the box checks
/// the sender's IP, never its port). Returns the copies sent; the first send error ends it.
pub async fn send_mute(
    target: &MuteTarget,
    id: u32,
    repeats: usize,
    gap: Duration,
) -> std::io::Result<usize> {
    let socket = tokio::net::UdpSocket::bind(("0.0.0.0", 0)).await?;
    let packet = mute_packet(target, id);
    for n in 0..repeats {
        if n > 0 {
            tokio::time::sleep(gap).await;
        }
        socket.send_to(&packet, target.addr).await?;
    }
    Ok(repeats)
}
