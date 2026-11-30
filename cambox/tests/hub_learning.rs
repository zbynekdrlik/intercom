//! The service against the hub's REAL learning of a camera's address (`LearnFilter`,
//! `ReturnAddrs`) and its real packet decoding (design amendment 3). A plain "no return, no
//! packets" gate would deadlock here: after a camera's address changes, the hub keeps sending to
//! the old one until it hears the camera, and the camera would wait for the hub.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use intercom_cambox::config::HubTarget;
use intercom_cambox::gate::{MicAudio, PayloadKind};
use intercom_cambox::hubs::Hubs;
use intercom_cambox::wire::return_packet;
use intercom_hub::return_addr::{LearnFilter, ReturnAddrs, RETURN_PORT};
use intercom_hub::vban_classify::{classify_packet, RoutedPacket};

const HUB: Ipv4Addr = Ipv4Addr::new(10, 77, 9, 202);
const OLD: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 77, 8, 66));
const NEW: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 77, 9, 66));
const BLOCK: Duration = Duration::from_nanos(5_333_333);

/// The hub learned the old address of cam7. The camera now has the new one.
fn hub() -> (ReturnAddrs, LearnFilter) {
    let legs = vec![(0, "cam7".to_string(), None)];
    let mut addrs = ReturnAddrs::new(1, legs);
    let mut filter = LearnFilter::new(1);
    for _ in 0..8 {
        if filter.is_new(0, OLD) {
            addrs.learn(0, OLD);
        }
    }
    assert_eq!(addrs.current(0), Some(SocketAddr::new(OLD, RETURN_PORT)));
    (addrs, filter)
}

/// Run both for `blocks`. Returns the first block with real audio and the number of zero packets.
fn run(muted: bool, blocks: u32) -> (Option<u32>, u32, Option<SocketAddr>) {
    let (mut addrs, mut filter) = hub();
    let known = HashMap::from([("cam7".to_string(), 0)]);
    let mut camera = Hubs::new("cam7", &[HubTarget::Literal(HUB)]);
    let t0 = Instant::now();
    let (mut first_audio, mut zeros) = (None, 0);
    for block in 0..blocks {
        let now = t0 + BLOCK * block;
        // The hub sends on every block, to the address it knows.
        if addrs.current(0).map(|a| a.ip()) == Some(NEW) {
            camera.receive(HUB, &return_packet("cam7", block, 7), now);
        }
        if muted {
            continue;
        }
        for _ in 0..2 {
            let mic = MicAudio::new(&[i16::MAX; 128]);
            let packet = camera.mic_packet(0, &mic, now).unwrap();
            assert_eq!(packet.to, HUB);
            let RoutedPacket::Audio { audio, .. } = classify_packet(&known, &packet.bytes) else {
                panic!("the hub reads every packet, zeros too");
            };
            match packet.kind {
                PayloadKind::Zeros => {
                    zeros += 1;
                    assert!(first_audio.is_none());
                    assert!(packet.bytes[28..].iter().all(|&b| b == 0));
                    assert_eq!((audio.frames, audio.peak()), (128, 0));
                }
                PayloadKind::Audio => first_audio = first_audio.or(Some(block)),
            }
            if filter.is_new(0, NEW) {
                addrs.learn(0, NEW);
            }
        }
    }
    (first_audio, zeros, addrs.current(0))
}

#[test]
fn zero_packets_teach_the_hub_the_new_address_and_then_the_gate_opens() {
    let (first_audio, zeros, address) = run(false, 100);
    // Eight zero packets teach the hub, then its eight return packets open the gate.
    assert_eq!(first_audio, Some(11));
    assert_eq!(zeros, 22);
    assert_eq!(address, Some(SocketAddr::new(NEW, RETURN_PORT)));
}

/// The known limit, the same as in today's program: a muted camera teaches the hub nothing.
#[test]
fn a_muted_camera_sends_nothing_and_teaches_the_hub_nothing() {
    let (first_audio, zeros, address) = run(true, 1000);
    assert_eq!((first_audio, zeros), (None, 0));
    assert_eq!(address, Some(SocketAddr::new(OLD, RETURN_PORT)));
}
