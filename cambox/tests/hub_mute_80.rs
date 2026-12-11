//! intercom#80 across both sides: the hub's REAL mute packet (`intercom_hub::cambox_mute`) mutes
//! the camera box's mic through its real `HubLink` + `Mute`, and its three copies are one mute.

use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use intercom_cambox::hub::{Event, HubLink};
use intercom_cambox::mute::{Cause, Mute};
use intercom_cambox::receiver::apply;
use intercom_hub::cambox_mute::{mute_packet, MuteTarget, MUTE_GAP, MUTE_REPEATS};

const HUB: Ipv4Addr = Ipv4Addr::new(127, 81, 0, 1);

#[test]
fn the_hubs_packet_mutes_the_box_once_and_the_button_unmutes() {
    let mut link = HubLink::literal("cam4", HUB);
    let mute = Mute::default();
    let epoch = mute.epoch();
    assert_eq!(mute.press(epoch), Some(false), "the mic is open");
    let target = MuteTarget {
        name: "cam4".into(),
        stream: "cam4".into(),
        addr: "127.81.0.2:6980".parse().unwrap(),
    };
    let packet = mute_packet(&target, 99);
    let t0 = Instant::now();
    let mut events = Vec::new();
    for n in 0..MUTE_REPEATS as u32 {
        let event = link.receive(HUB, &packet, t0 + MUTE_GAP * n);
        events.push(event.clone());
        apply(event, &mute);
    }
    assert_eq!(events, [Some(Event::RemoteMute { id: 99 }), None, None]);
    assert!(mute.is_muted());
    assert_eq!(mute.cause(), Cause::Cutter);
    assert_eq!(mute.press(epoch), Some(false), "one press unmutes");
    // A packet for another camera's stream never mutes this one.
    let other = MuteTarget {
        stream: "cam5".into(),
        ..target
    };
    let event = link.receive(HUB, &mute_packet(&other, 100), t0 + Duration::from_secs(5));
    assert_eq!(event, None);
    apply(event, &mute);
    assert!(!mute.is_muted());
}
