//! intercom#53 across both sides: the camera box's REAL headset report (`ReportSender`, built from
//! a status second) goes over UDP to the hub's VBAN port, and the hub's REAL intake
//! (`intercom_hub::headset_proof::Proofs`) takes it from that camera and shows what it played.

use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use intercom_cambox::report::ReportSender;
use intercom_hub::headset_proof::{Proofs, TextOutcome};
use intercom_hub::matrix::Matrix;
use intercom_hub::return_addr::ReturnAddrs;
use intercom_vban::{BoxPath, HeadsetReport};

const TOML: &str = r#"
[hub]
bind = "0.0.0.0:8790"
vban_bind = "0.0.0.0:6980"
sample_rate = 48000
block_frames = 256

[[participant]]
name = "cam4"
role = "cambox"
adapter = "vban"
host = "cam4.lan"
in_stream = "cam4"
out_stream = "cam4"
in_channels = 1
out_channels = 2

[[participant]]
name = "cutters"
role = "cutters"
adapter = "none"
in_channels = 0
out_channels = 2

[[point]]
src = "cam4"
in_ch = 1
dst = "cutters"
out_ch = 1
"#;

#[test]
fn the_boxs_report_reaches_the_hubs_proof_53() {
    let hub = UdpSocket::bind("127.83.0.1:0").unwrap();
    hub.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let hub_addr = hub.local_addr().unwrap();
    let mut sender = ReportSender::new(hub_addr.port());
    let report = HeadsetReport {
        written_dbfs: Some(-120.0),
        received_dbfs: Some(-30.3),
        path: BoxPath::SilentWhileFed,
        muted: true,
        starved: false,
        card_running: true,
    };
    let std::net::IpAddr::V4(to) = hub_addr.ip() else {
        panic!("IPv4")
    };
    assert!(sender.send(to, "cam4", &report).is_none());
    let mut buf = [0u8; 256];
    let (len, from) = hub.recv_from(&mut buf).unwrap();

    let m = Matrix::from_toml(TOML).unwrap();
    // The hub knows cam4 at the address its packets come from (learned or its TOML host).
    let addrs = Arc::new(Mutex::new(ReturnAddrs::new(
        m.participants.len(),
        vec![(
            m.id_of("cam4").unwrap(),
            "cam4".to_string(),
            Some(SocketAddr::new(from.ip(), 6980)),
        )],
    )));
    let proofs = Proofs::from_matrix(&m, addrs);
    let now = Instant::now();
    assert_eq!(
        proofs.take_text(from, &buf[..len], now),
        TextOutcome::Accepted
    );
    let views = proofs.views(now);
    let (name, view) = &views[0];
    assert_eq!(name, "cam4");
    assert!(view.reported);
    assert_eq!(view.played_db, Some(-120.0));
    assert_eq!(view.received_db, Some(-30.3));
    assert_eq!(view.box_path, Some("silent_while_fed"));
    assert_eq!(view.muted, Some(true));
}
