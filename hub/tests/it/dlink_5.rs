//! intercom#5: the hub's own Dante device (dstack's `dlink` in the hub process). The ring between
//! dlink's pump and the hub, the processor, the drain into the participant's resampler leg, the
//! `[dlink]` table and `adapter = "dlink"` in the routing matrix, the `/api/state` facet, and one
//! real dlink device in this process carrying samples into the hub's buffer.

use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dlink::Process;
use intercom_hub::dlink_leg::{
    drain_blocks, rx_facets, spawn_dlink, to_i16, DlinkFacet, DlinkLegConfig, DlinkRxFacet,
    DlinkStats, RxEvent, RxProcessor, RxWatch, SampleRing, DEFAULT_STATE_FILE,
};
use intercom_hub::inputs::input_buffers;
use intercom_hub::matrix::{Matrix, ADAPTER_DLINK};
use intercom_hub::state::{HubState, RuntimeStats};
use intercom_hub::vban_io::{BufferKind, JitterBuffer};

const HEAD: &str = r#"
[hub]
bind = "0.0.0.0:8790"
vban_bind = "0.0.0.0:6980"
sample_rate = 48000
block_frames = 256

[[participant]]
name = "cam1"
role = "cambox"
adapter = "vban"
host = "cam1.lan"
in_stream = "cam1"
out_stream = "cam1"
in_channels = 1
out_channels = 2
"#;

const DLINK: &str = r#"
[dlink]
name = "strih-snv-intercom"
iface = "enp7s0.70"
rx = ["FOH L", "FOH R", "Click"]
"#;

fn participant(in_channels: usize, out_channels: usize) -> String {
    format!(
        r#"
[[participant]]
name = "foh_dante"
role = "program_ref"
adapter = "dlink"
in_channels = {in_channels}
out_channels = {out_channels}
"#
    )
}

fn load(s: &str) -> anyhow::Result<Matrix> {
    Matrix::from_toml(s)
}

fn refusal(s: &str) -> String {
    format!("{:#}", load(s).expect_err("the matrix must be refused"))
}

// --- the ring ----------------------------------------------------------------------------------

#[test]
fn the_ring_hands_out_exactly_what_was_written_in_order() {
    let ring = SampleRing::new(8, 2);
    ring.push_frames(3, |f, ch| (f * 10 + ch) as i16);
    assert_eq!(ring.frames_queued(), 3);
    assert_eq!(
        ring.pop_planar(4),
        None,
        "fewer queued than asked: nothing taken"
    );
    assert_eq!(ring.frames_queued(), 3);
    let got = ring.pop_planar(2).unwrap();
    assert_eq!(got, vec![vec![0, 10], vec![1, 11]]);
    assert_eq!(ring.frames_queued(), 1);
    assert_eq!(ring.pop_planar(1).unwrap(), vec![vec![20], vec![21]]);
    assert_eq!(ring.dropped_frames(), 0);
}

#[test]
fn the_ring_wraps_around_many_times_without_losing_a_sample() {
    let ring = SampleRing::new(5, 3);
    let mut next = 0i32;
    let mut expect = 0i32;
    for round in 0..200 {
        let n = 1 + round % 4;
        let base = next;
        ring.push_frames(n, |f, ch| ((base + f as i32) * 3 + ch as i32) as i16);
        next += n as i32;
        while let Some(planar) = ring.pop_planar(1) {
            for (ch, c) in planar.iter().enumerate() {
                assert_eq!(c[0], (expect * 3 + ch as i32) as i16, "round {round}");
            }
            expect += 1;
        }
    }
    assert_eq!(expect, next);
    assert_eq!(ring.dropped_frames(), 0);
}

#[test]
fn a_full_ring_drops_the_newest_frames_and_counts_them() {
    let ring = SampleRing::new(4, 1);
    ring.push_frames(3, |f, _| f as i16);
    ring.push_frames(3, |f, _| 100 + f as i16);
    assert_eq!(ring.frames_queued(), 4);
    assert_eq!(ring.dropped_frames(), 2);
    assert_eq!(ring.pop_planar(4).unwrap(), vec![vec![0, 1, 2, 100]]);
}

#[test]
fn samples_become_i16_rounded_and_saturating() {
    assert_eq!(to_i16(0.0), 0);
    assert_eq!(to_i16(0.5), 16384);
    assert_eq!(to_i16(-0.5), -16384);
    assert_eq!(to_i16(1.0), 32767);
    assert_eq!(to_i16(-1.0), -32768);
    assert_eq!(to_i16(7.0), 32767);
    assert_eq!(to_i16(-7.0), -32768);
    assert_eq!(to_i16(f64::NAN), 0);
    assert_eq!(to_i16(1.0 / 32768.0), 1);
}

#[test]
fn the_processor_copies_every_rx_channel_and_writes_no_tx() {
    let ring = Arc::new(SampleRing::new(64, 2));
    let mut proc = RxProcessor::new(ring.clone());
    let frames = 32;
    let mut input = vec![0.0f64; frames * 2];
    for f in 0..frames {
        input[f] = 0.25;
        input[frames + f] = -0.5;
    }
    let mut output = vec![9.0f64; frames];
    let mut block = dlink::Block::new(frames, &input, &mut output);
    proc.process(&mut block);
    assert!(output.iter().all(|&x| x == 0.0), "no TX: outputs zeroed");
    let got = ring.pop_planar(frames).unwrap();
    assert_eq!(got[0], vec![8192; frames]);
    assert_eq!(got[1], vec![-16384; frames]);
}

#[test]
fn a_device_channel_the_engine_did_not_hand_reads_silent() {
    // The ring has 2 channels; the block carries only one.
    let ring = Arc::new(SampleRing::new(64, 2));
    let mut proc = RxProcessor::new(ring.clone());
    let input = vec![0.5f64; 8];
    let mut output: Vec<f64> = Vec::new();
    proc.process(&mut dlink::Block::new(8, &input, &mut output));
    let got = ring.pop_planar(8).unwrap();
    assert_eq!(got[0], vec![16384; 8]);
    assert_eq!(got[1], vec![0; 8]);
}

#[test]
fn the_drain_pushes_whole_hub_blocks_into_the_participant_s_leg() {
    let ring = SampleRing::new(2048, 2);
    ring.push_frames(256 * 3 + 100, |_, ch| if ch == 0 { 1000 } else { -1000 });
    let jitter = Mutex::new(vec![
        JitterBuffer::new(4096),
        JitterBuffer::card_capture(8192, 512, 48_000),
    ]);
    let pushed = drain_blocks(&ring, 256, "foh_dante", 1, &jitter);
    assert_eq!(pushed, 3);
    assert_eq!(
        ring.frames_queued(),
        100,
        "the partial block stays for the next drain"
    );
    let jb = jitter.lock().unwrap();
    assert!(
        jb[1].last_rx_age_ms().is_some(),
        "the dlink participant's leg received"
    );
    assert!(
        jb[0].last_rx_age_ms().is_none(),
        "no other participant touched"
    );
}

// --- the routing matrix -------------------------------------------------------------------------

#[test]
fn a_dlink_participant_loads_with_its_table_and_defaults() {
    let m = load(&format!("{HEAD}{DLINK}{}", participant(3, 0))).unwrap();
    let (d, id) = m.dlink_participant().expect("the device");
    assert_eq!(id, 1);
    assert_eq!(m.participants[id].adapter, ADAPTER_DLINK);
    assert_eq!(d.name, "strih-snv-intercom");
    assert_eq!(d.iface, "enp7s0.70");
    assert_eq!(d.rx, vec!["FOH L", "FOH R", "Click"]);
    assert_eq!(
        (d.network_latency_ms, d.receive_buffer_ms),
        (None, None),
        "dlink's default terms, owner 4.11.2026"
    );
    assert_eq!(d.state_file.to_str(), Some(DEFAULT_STATE_FILE));
    // dlink's own device config builds from it: dlink's default terms, 48 kHz, the three RX
    // names. The Dante latency P is the split's (a) + (b) (dlink v0.6.106).
    let c = d.link_config(48_000);
    let split = c.split().unwrap();
    let dev = c.device().unwrap();
    assert_eq!(dev.latency_ns, split.latency_ns);
    assert!(dev.latency_ns < dlink::REFERENCE_PATH_NS && dev.latency_ns >= dlink::MIN_LATENCY_NS);
    assert_eq!(d.latency.map(|l| l.latency_ns), Some(split.latency_ns));
    assert_eq!(dev.rx.len(), 3);
    assert!(dev.tx.is_empty());
}

#[test]
fn set_latency_terms_reach_dstack_and_api_state() {
    // intercom#28 (dlink v0.6.106): (a) and (b) in ms with decimals feed `Config::network_latency_ns`
    // and `Config::receive_buffer_ns`; P = (a) + (b), whole samples at the device's rate (48 kHz).
    let table = format!("{DLINK}network_latency_ms = 0.25\nreceive_buffer_ms = 4.75\n");
    let m = load(&format!("{HEAD}{table}{}", participant(3, 0))).unwrap();
    let (d, id) = m.dlink_participant().unwrap();
    assert_eq!(
        (d.network_latency_ms, d.receive_buffer_ms),
        (Some(0.25), Some(4.75))
    );
    let split = d.link_config(48_000).split().unwrap();
    assert_eq!(split.network_latency_ns, 250_000);
    assert_eq!(split.receive_buffer_ns, 4_750_000);
    assert_eq!(split.latency_ns, 5_000_000);
    assert_eq!(
        d.link_config(48_000).device().unwrap().latency_ns,
        5_000_000
    );
    let mut stats = vec![RuntimeStats::default(); m.participants.len()];
    stats[id].dlink = Some(Default::default());
    let v = serde_json::to_value(HubState::snapshot(&m, "test", &stats)).unwrap();
    let l = &v["participants"][id]["dlink"]["latency"];
    assert_eq!(l["network_latency_ns"], 250_000);
    assert_eq!(l["receive_buffer_ns"], 4_750_000);
    assert_eq!(l["latency_ns"], 5_000_000);
}

#[test]
fn a_box_without_dlink_has_no_device() {
    let m = load(HEAD).unwrap();
    assert!(m.dlink.is_none());
    assert!(m.dlink_participant().is_none());
}

#[test]
fn the_dlink_participant_and_its_table_come_together() {
    assert!(refusal(&format!("{HEAD}{}", participant(2, 0))).contains("needs a [dlink] table"));
    assert!(refusal(&format!("{HEAD}{DLINK}")).contains("no participant has adapter 'dlink'"));
}

#[test]
fn the_dlink_participant_is_an_input_of_the_device_s_channels() {
    assert!(refusal(&format!("{HEAD}{DLINK}{}", participant(2, 2))).contains("input only"));
    assert!(refusal(&format!("{HEAD}{DLINK}{}", participant(0, 0))).contains("1..=3 in_channels"));
    assert!(refusal(&format!("{HEAD}{DLINK}{}", participant(4, 0))).contains("1..=3 in_channels"));
    // Fewer inputs than device channels is fine (an unrouted spare channel).
    load(&format!("{HEAD}{DLINK}{}", participant(2, 0))).unwrap();
}

#[test]
fn only_one_dlink_participant() {
    let two = format!(
        "{HEAD}{DLINK}{}{}",
        participant(1, 0),
        participant(1, 0).replace("foh_dante", "foh_dante2")
    );
    assert!(refusal(&two).contains("only one participant may have adapter 'dlink'"));
}

#[test]
fn dstack_s_own_device_checks_refuse_a_bad_table_at_load() {
    let bad_name = DLINK.replace("strih-snv-intercom", "strih snv");
    let e = refusal(&format!("{HEAD}{bad_name}{}", participant(1, 0)));
    assert!(e.starts_with("dlink: "), "{e}");
    assert!(e.contains("name"), "{e}");
    // (a) + (b) under an RX-only device's 4 ms floor: dstack's split refuses it.
    let low = format!("{DLINK}network_latency_ms = 0.5\nreceive_buffer_ms = 0.5\n");
    let e = refusal(&format!("{HEAD}{low}{}", participant(1, 0)));
    assert!(e.contains("network_latency_ns + receive_buffer_ns"), "{e}");
    for bad in ["0", "-1.5", "0.0000004", "0.0000009", "1001", "nan", "inf"] {
        let t = format!("{DLINK}network_latency_ms = {bad}\n");
        let e = refusal(&format!("{HEAD}{t}{}", participant(1, 0)));
        assert!(
            e.contains("network_latency_ms: ms from 0.000001 to"),
            "{bad}: {e}"
        );
        let t = format!("{DLINK}receive_buffer_ms = {bad}\n");
        let e = refusal(&format!("{HEAD}{t}{}", participant(1, 0)));
        assert!(
            e.contains("receive_buffer_ms: ms from 0.000001 to"),
            "{bad}: {e}"
        );
    }
    let rel = format!("{DLINK}state_file = \"dlink.toml\"\n");
    assert!(refusal(&format!("{HEAD}{rel}{}", participant(1, 0)))
        .contains("state_file: an absolute path"));
    let no_iface = DLINK.replace("enp7s0.70", "");
    assert!(refusal(&format!("{HEAD}{no_iface}{}", participant(1, 0))).contains("iface"));
    let no_rx = DLINK.replace(r#"["FOH L", "FOH R", "Click"]"#, "[]");
    assert!(
        refusal(&format!("{HEAD}{no_rx}{}", participant(1, 0))).contains("at least one RX channel")
    );
    let typo = format!("{DLINK}latncy_ms = 10\n");
    assert!(refusal(&format!("{HEAD}{typo}{}", participant(1, 0))).contains("latncy_ms"));
}

#[test]
fn the_dlink_participant_gets_the_card_capture_resampler_leg_and_may_set_its_target() {
    let p = participant(2, 0).replace("in_channels", "target_ms = 21.33\nin_channels");
    let m = load(&format!("{HEAD}{DLINK}{p}")).unwrap();
    let bufs = input_buffers(&m);
    assert_eq!(bufs[1].kind(), BufferKind::CardCapture);
    assert_eq!(bufs[1].network_stats().unwrap().target_frames, 1024);
}

// --- /api/state ---------------------------------------------------------------------------------

#[test]
fn the_dlink_facet_is_on_the_dlink_participant_only() {
    let m = load(&format!("{HEAD}{DLINK}{}", participant(3, 0))).unwrap();
    let mut stats = vec![RuntimeStats::default(); 2];
    stats[1].dlink = Some(DlinkFacet {
        running: true,
        starts: 2,
        ends: 1,
        blocks: 77,
        ring_frames: 12,
        ring_dropped_frames: 3,
        rx: vec![DlinkRxFacet {
            rx: 1,
            name: "FOH L".into(),
            tx_channel: Some("Repro 0db L".into()),
            tx_device: Some("master-asio-dante".into()),
            status: Some("Receiving"),
            state: Some("connected"),
            flow: Some(1),
            packets: 900,
            written: 14_400,
        }],
    });
    // Even a stray facet on another participant is not rendered there.
    stats[0].dlink = stats[1].dlink.clone();
    let v = serde_json::to_value(HubState::snapshot(&m, "test", &stats)).unwrap();
    let p = &v["participants"];
    assert!(p[0].get("dlink").is_none());
    let d = &p[1]["dlink"];
    assert_eq!(d["device"], "strih-snv-intercom");
    assert_eq!(d["iface"], "enp7s0.70");
    assert!(
        d.get("latency_ms").is_none(),
        "the budget is gone (dlink v0.6.106)"
    );
    let l = &d["latency"];
    let split = m
        .dlink
        .as_ref()
        .unwrap()
        .link_config(48_000)
        .split()
        .unwrap();
    assert_eq!(l["network_latency_ns"], split.network_latency_ns);
    assert_eq!(l["receive_buffer_ns"], split.receive_buffer_ns);
    assert_eq!(l["latency_ns"], split.latency_ns);
    assert_eq!(l["rx_handoff_ns"], split.rx_handoff_ns);
    assert_eq!(l["work_margin_ns"], split.work_margin_ns);
    assert_eq!(l["rx_path_ns"], split.rx_path_ns);
    assert_eq!(d["rx_channels"], 3);
    assert_eq!(d["running"], true);
    assert_eq!(d["starts"], 2);
    assert_eq!(d["ends"], 1);
    assert_eq!(d["blocks"], 77);
    assert_eq!(d["ring_frames"], 12);
    assert_eq!(d["ring_dropped_frames"], 3);
    let rx = &d["rx"][0];
    assert_eq!(rx["rx"], 1);
    assert_eq!(rx["name"], "FOH L");
    assert_eq!(rx["tx_channel"], "Repro 0db L");
    assert_eq!(rx["tx_device"], "master-asio-dante");
    assert_eq!(rx["status"], "Receiving");
    assert_eq!(rx["state"], "connected");
    assert_eq!(rx["flow"], 1);
    assert_eq!(rx["packets"], 900);
    assert_eq!(rx["written"], 14_400);
    assert_eq!(p[1]["adapter"], "dlink");
}

fn channel(
    rx: usize,
    sub: Option<(&str, &str)>,
    status: Option<dlink::SubStatus>,
) -> dlink::RxChannel {
    dlink::RxChannel {
        rx,
        subscription: sub.map(|(c, d)| dstack::device::Subscription {
            tx_channel: c.into(),
            tx_device: d.into(),
        }),
        status,
        flow: status.map(|_| 1),
        packets: 10,
        written: 160,
    }
}

#[test]
fn rx_facets_name_each_channel_and_its_dante_state() {
    let names = vec![
        "REPRO L".to_string(),
        "REPRO R".to_string(),
        "GUIDE".to_string(),
    ];
    let rows = rx_facets(
        &names,
        &[
            channel(
                1,
                Some(("Repro 0db L", "master-asio-dante")),
                Some(dlink::SubStatus::Receiving),
            ),
            channel(
                2,
                Some(("Repro 0db R", "master-asio-dante")),
                Some(dlink::SubStatus::TxFail),
            ),
            channel(3, None, None),
        ],
    );
    assert_eq!(rows[0].name, "REPRO L");
    assert_eq!(rows[0].state, Some("connected"));
    assert_eq!(rows[0].status, Some(dlink::SubStatus::Receiving.label()));
    assert_eq!(rows[0].tx_device.as_deref(), Some("master-asio-dante"));
    assert_eq!(rows[1].state, Some("error"));
    assert_eq!(rows[1].status, Some(dlink::SubStatus::TxFail.label()));
    assert_eq!(
        (
            rows[2].name.as_str(),
            rows[2].state,
            rows[2].tx_channel.as_deref()
        ),
        ("GUIDE", None, None)
    );
}

fn row(rx: usize, state: Option<&'static str>, written: u64) -> DlinkRxFacet {
    DlinkRxFacet {
        rx,
        state,
        status: state.map(|_| "s"),
        written,
        ..DlinkRxFacet::default()
    }
}

#[test]
fn the_rx_watch_tells_a_lost_flow_from_a_state_change() {
    let t0 = Instant::now();
    let mut w = RxWatch::default();
    // The first read names every subscribed channel's state; an unsubscribed one stays quiet.
    assert_eq!(
        w.observe(t0, &[row(1, Some("connected"), 0), row(2, None, 0)]),
        vec![RxEvent::State {
            rx: 1,
            from: None,
            to: Some("connected"),
            status: Some("s")
        }]
    );
    // Samples flowing: nothing to say.
    assert!(w
        .observe(
            t0 + Duration::from_millis(200),
            &[row(1, Some("connected"), 100), row(2, None, 0)]
        )
        .is_empty());
    // Connected but `written` stands still: nothing before RX_STALL, one Stalled at it, then quiet.
    assert!(w
        .observe(
            t0 + Duration::from_millis(1100),
            &[row(1, Some("connected"), 100), row(2, None, 0)]
        )
        .is_empty());
    assert_eq!(
        w.observe(
            t0 + Duration::from_millis(1200),
            &[row(1, Some("connected"), 100), row(2, None, 0)]
        ),
        vec![RxEvent::Stalled { rx: 1 }]
    );
    assert!(w
        .observe(
            t0 + Duration::from_millis(3000),
            &[row(1, Some("connected"), 100), row(2, None, 0)]
        )
        .is_empty());
    // Samples again: Resumed; then the subscription fails: one State to error, and no stall
    // warning for a channel that is not connected.
    assert_eq!(
        w.observe(
            t0 + Duration::from_millis(3200),
            &[row(1, Some("connected"), 200), row(2, None, 0)]
        ),
        vec![RxEvent::Resumed { rx: 1 }]
    );
    assert_eq!(
        w.observe(
            t0 + Duration::from_millis(3400),
            &[row(1, Some("error"), 200), row(2, None, 0)]
        ),
        vec![RxEvent::State {
            rx: 1,
            from: Some("connected"),
            to: Some("error"),
            status: Some("s")
        }]
    );
    assert!(w
        .observe(
            t0 + Duration::from_millis(9000),
            &[row(1, Some("error"), 200), row(2, None, 0)]
        )
        .is_empty());
    // Back to connected after a long error with `written` still frozen: a state change restarts
    // the stall timer, so no "flow lost" fires before RX_STALL has passed in the new state.
    assert_eq!(
        w.observe(
            t0 + Duration::from_millis(9200),
            &[row(1, Some("connected"), 200), row(2, None, 0)]
        ),
        vec![RxEvent::State {
            rx: 1,
            from: Some("error"),
            to: Some("connected"),
            status: Some("s")
        }]
    );
    assert!(w
        .observe(
            t0 + Duration::from_millis(10_100),
            &[row(1, Some("connected"), 200), row(2, None, 0)]
        )
        .is_empty());
    assert_eq!(
        w.observe(
            t0 + Duration::from_millis(10_200),
            &[row(1, Some("connected"), 200), row(2, None, 0)]
        ),
        vec![RxEvent::Stalled { rx: 1 }]
    );
}

#[test]
fn the_unit_keeps_a_writable_state_directory_for_the_device() {
    let unit = include_str!("../../../systemd/intercom-hub.service");
    assert!(
        unit.lines()
            .any(|l| l.trim() == "StateDirectory=intercom-hub"),
        "the device state file lives under /var/lib/intercom-hub"
    );
    assert!(DEFAULT_STATE_FILE.starts_with("/var/lib/intercom-hub/"));
}

/// The hub's Dante device follows Dante PTP in process (dlink's dsync-ptp follower), like DVS; the
/// dsync service is only its fallback (owner, 4.11.2026, dstack#1). The follower binds UDP 319, so
/// the unit grants CAP_NET_BIND_SERVICE: ambient, so it holds for setup-strih's non-root User=
/// drop-in, and the only capability the hub keeps. Without it dlink logs "dsync's in-process
/// follower did not start ... port 319 needs CAP_NET_BIND_SERVICE" and runs on the service clock.
#[test]
fn the_unit_lets_the_ptp_follower_bind_port_319_and_grants_no_other_capability() {
    let unit = include_str!("../../../systemd/intercom-hub.service");
    let directives: Vec<&str> = unit
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .collect();
    assert!(
        directives.contains(&"AmbientCapabilities=CAP_NET_BIND_SERVICE"),
        "the follower binds port 319 as the unit's (non-root) user"
    );
    assert!(
        directives.contains(&"CapabilityBoundingSet=CAP_NET_BIND_SERVICE"),
        "the hub keeps no capability but the one the follower needs"
    );
    let grants = directives
        .iter()
        .filter(|d| {
            d.starts_with("AmbientCapabilities=") || d.starts_with("CapabilityBoundingSet=")
        })
        .count();
    assert_eq!(
        grants, 2,
        "one grant and one bounding set, nothing added elsewhere"
    );
}

// --- one real dlink device in this process -------------------------------------------------------

/// The box's IPv4 address on its default route (connecting a UDP socket sends nothing).
fn routed_ipv4() -> std::net::Ipv4Addr {
    let probe = UdpSocket::bind("0.0.0.0:0").unwrap();
    probe.connect("192.0.2.1:9").unwrap();
    match probe.local_addr().expect("the routed address") {
        SocketAddr::V4(a) => *a.ip(),
        other => panic!("no routed IPv4 address on this box: {other}"),
    }
}

/// The hub's processor, plus a constant 0.5 on one TX channel this test device carries so its own
/// RX 1 can subscribe to it (the hub's device has no TX; this is the only way one device in one
/// process hears real Dante audio, dstack's own dlink test does the same).
struct HubPlusTone(RxProcessor);

impl Process for HubPlusTone {
    fn process(&mut self, block: &mut dlink::Block<'_>) {
        self.0.process(block);
        block.output(0).fill(0.5);
    }
}

#[test]
fn a_real_dlink_device_hears_its_declared_subscription_in_the_hub_s_leg() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("dlink.toml");
    // Slot 29 (dstack v0.6.117): its flow ports are its slot's block; slot 0 may be a real device
    // of the box (dev1 holds 4440 on its routed address).
    let table = format!(
        "{HEAD}[dlink]\nname = \"intercom-test\"\niface = \"lo\"\nrx = [\"In 1\", \"In 2\"]\nstate_file = \"{}\"\n\
         arc_port = 4469\ncmc_port = 8829\nflows_port = 4484\nprocess_id = 9\n\
         [[dlink.subscribe]]\nrx = \"In 1\"\ntx_channel = \"Tone\"\ntx_device = \"intercom-test\"\n{}",
        state.display(),
        participant(2, 0)
    );
    let m = load(&table).unwrap();
    let (d, pid) = m.dlink_participant().unwrap();
    // The hub's config, plus one TX channel for the tone.
    let config = d.link_config(48_000).tx(["Tone"]);
    // RX 1's subscription comes only from the TOML's `[[dlink.subscribe]]`: no state file yet.
    assert!(!state.exists());

    let ring = Arc::new(SampleRing::new(4096, 2));
    let link = dlink::Link::start_on(
        &config,
        &dlink::Place::Ip(routed_ipv4()),
        dlink::Map {
            rx: vec![0, 1],
            tx: vec![0],
        },
        HubPlusTone(RxProcessor::new(ring.clone())),
        dlink::Clock::System,
    )
    .expect("the dlink device started");

    let jitter = Mutex::new(input_buffers(&m));
    let end = Instant::now() + Duration::from_secs(10);
    let mut heard = false;
    while !heard && Instant::now() < end {
        // Pop through the ring directly to see the values, then hand a block to the leg.
        if let Some(block) = ring.pop_planar(256) {
            heard = block[0].contains(&16384);
            assert!(
                block[1].iter().all(|&s| s == 0),
                "RX 2 is not subscribed: silent"
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // Empty the ring, then let the pump deliver more: only frames it wrote after this point can
    // reach the drain, so `pushed` proves the pump is still running.
    while ring.pop_planar(1).is_some() {}
    std::thread::sleep(Duration::from_millis(50));
    let pushed = drain_blocks(&ring, 256, "foh_dante", pid, &jitter);
    assert_eq!(link.ended(), None);
    let stopped = link.stop();
    assert!(
        heard,
        "our TX tone came back on RX 1 through the hub's processor and ring"
    );
    assert!(pushed >= 1);
    assert!(jitter.lock().unwrap()[pid].last_rx_age_ms().is_some());
    assert!(matches!(stopped, dlink::Stopped::Done), "{stopped:?}");
}

// --- the network rate (dstack #20: the site runs 96 kHz, the hub 48 kHz) -------------------------

#[test]
fn network_rate_runs_the_device_at_96k_and_the_hub_at_48k() {
    let m = load(&format!(
        "{HEAD}{DLINK}network_rate = 96000\n{}",
        participant(3, 0)
    ))
    .unwrap();
    let (d, _) = m.dlink_participant().unwrap();
    let c = d.link_config(48_000);
    // The device joins a 96 kHz transmitter's flow; the hub's processor gets 48 kHz blocks.
    assert_eq!(c.device().unwrap().sample_rate, 96_000);
    assert_eq!(c.device_rate(), 96_000);
    assert!(c.converts());
}

#[test]
fn no_network_rate_runs_the_device_at_the_hub_s_rate() {
    let m = load(&format!("{HEAD}{DLINK}{}", participant(3, 0))).unwrap();
    let (d, _) = m.dlink_participant().unwrap();
    let c = d.link_config(48_000);
    assert_eq!(c.device().unwrap().sample_rate, 48_000);
    assert!(!c.converts());
}

#[test]
fn a_network_rate_dante_does_not_run_fails_the_load() {
    let err = load(&format!(
        "{HEAD}{DLINK}network_rate = 12345\n{}",
        participant(3, 0)
    ))
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("12345") && err.contains("is not one of"),
        "{err}"
    );
}

/// A native-rate transmitter: a constant 0.5 on its one TX channel, nothing else.
struct Tone;

impl Process for Tone {
    fn process(&mut self, block: &mut dlink::Block<'_>) {
        block.output(0).fill(0.5);
    }
}

#[test]
fn a_96k_transmitter_reaches_the_hub_at_48k_through_dlink_s_rate_step() {
    // strih-snv's shape: a native 96 kHz Dante transmitter (FOH's Ableton devices) and the hub's
    // device with network_rate 96000 handing the hub 48 kHz. Two devices in one process, so the
    // transmitter takes its own ports and process id (as two devices on one address must).
    let dir = tempfile::tempdir().unwrap();
    let tx_cfg = dlink::Config::new("intercom-tx-96", dir.path().join("tx.toml"))
        .tx(["Tone"])
        .sample_rate(96_000)
        .product("newlevel", "intercom-test")
        // Slots 30 and 31 (dstack v0.6.117, intercom#28): a device's flow ports come from its
        // slot, and a port outside 4440-4471 has none; the top slots stay clear of a box's own.
        .ports(dlink::Ports {
            arc: 4470,
            cmc: 8830,
            flows: 4485,
        })
        .process_id(7);
    assert!(!tx_cfg.converts());
    let state = dir.path().join("dlink.toml");
    let table = format!(
        "{HEAD}[dlink]\nname = \"intercom-rx-96\"\niface = \"lo\"\nrx = [\"In 1\", \"In 2\"]\n\
         network_rate = 96000\nstate_file = \"{}\"\n\
         arc_port = 4471\ncmc_port = 8831\nflows_port = 4486\nprocess_id = 8\n\
         [[dlink.subscribe]]\nrx = \"In 1\"\ntx_channel = \"Tone\"\ntx_device = \"intercom-tx-96\"\n{}",
        state.display(),
        participant(2, 0)
    );
    let m = load(&table).unwrap();
    let (d, pid) = m.dlink_participant().unwrap();
    let rx_cfg = d.link_config(48_000);
    assert_eq!(rx_cfg.device().unwrap().sample_rate, 96_000);
    assert!(rx_cfg.converts());

    let place = dlink::Place::Ip(routed_ipv4());
    let tx = dlink::Link::start_on(
        &tx_cfg,
        &place,
        dlink::Map {
            rx: vec![],
            tx: vec![0],
        },
        Tone,
        dlink::Clock::System,
    )
    .expect("the 96 kHz transmitter started");
    let ring = Arc::new(SampleRing::new(4096, 2));
    let rx = dlink::Link::start_on(
        &rx_cfg,
        &place,
        dlink::Map {
            rx: vec![0, 1],
            tx: vec![],
        },
        RxProcessor::new(ring.clone()),
        dlink::Clock::System,
    )
    .expect("the hub's 96 kHz device started");

    // The claim: a flow forms at 96 kHz and the hub reads the transmitter's constant at its scale,
    // 16384, at 48 kHz. Count samples at 16384 +-8 until a whole second of them (48000) came
    // back. Not gapless: under a slow build (CI's llvm-cov) the two devices' pumps run late, the
    // missing blocks ring through the rate step, and that timing is dstack's to test, not ours.
    // Without network_rate no flow forms and not one sample arrives (range 0..0).
    let jitter = Mutex::new(input_buffers(&m));
    let started = Instant::now();
    let end = started + Duration::from_secs(20);
    let mut at_tone = 0usize;
    // When the tone first came, and the off-tone samples after it: a late flow and a broken one
    // read the same in at_tone alone.
    let mut first_tone: Option<Duration> = None;
    let mut off_after_first = 0usize;
    let (mut lo, mut hi) = (i16::MAX, i16::MIN);
    while at_tone < 48_000 && Instant::now() < end {
        // Drain all that is there, so the ring never overflows on a slow runner.
        while let Some(block) = ring.pop_planar(256) {
            lo = lo.min(*block[0].iter().min().unwrap());
            hi = hi.max(*block[0].iter().max().unwrap());
            let hits = block[0].iter().filter(|&&s| s.abs_diff(16384) <= 8).count();
            if hits > 0 && first_tone.is_none() {
                first_tone = Some(started.elapsed());
            }
            if first_tone.is_some() {
                off_after_first += block[0].len() - hits;
            }
            at_tone += hits;
            assert!(
                block[1].iter().all(|&s| s == 0),
                "RX 2 is not subscribed: silent"
            );
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    while ring.pop_planar(1).is_some() {}
    std::thread::sleep(Duration::from_millis(50));
    let pushed = drain_blocks(&ring, 256, "foh_dante", pid, &jitter);
    // dlink's own view of the same flow, as the hub's /api/state shows it.
    let rows = rx_facets(&d.rx, &rx.rx_channels());
    assert_eq!(rows[0].name, "In 1");
    assert_eq!(rows[0].state, Some("connected"), "{rows:?}");
    assert_eq!(rows[0].tx_device.as_deref(), Some("intercom-tx-96"));
    assert!(
        rows[0].flow.is_some() && rows[0].packets > 0 && rows[0].written > 0,
        "{rows:?}"
    );
    assert_eq!((rows[1].state, rows[1].written), (None, 0), "{rows:?}");
    assert_eq!(rx.ended(), None);
    assert_eq!(tx.ended(), None);
    // Both devices' own counts (the pump's rebootstraps / missed / overruns, the RX gaps, the TX
    // holes), so a failure names the side that lost the tone (dstack's ask, dstack #1).
    let (rx_status, tx_status) = (rx.status(), tx.status());
    let rx_stopped = rx.stop();
    let tx_stopped = tx.stop();
    assert!(
        at_tone >= 48_000,
        "a second of the 96 kHz tone at 16384 in the hub's 48 kHz (got {at_tone}, range {lo}..{hi}, \
         first tone at {first_tone:?}, {off_after_first} off-tone samples after it)\n\
         hub device: {rx_status}\ntransmitter: {tx_status}"
    );
    assert!(pushed >= 1);
    assert!(matches!(rx_stopped, dlink::Stopped::Done), "{rx_stopped:?}");
    assert!(matches!(tx_stopped, dlink::Stopped::Done), "{tx_stopped:?}");
}

// --- the ports (a second device on strih-snv: OBS's strih-obs) -----------------------------------

#[test]
fn the_ports_and_process_id_reach_dstack_s_device_config() {
    let table =
        format!("{DLINK}arc_port = 4441\ncmc_port = 8801\nflows_port = 4456\nprocess_id = 1\n");
    let m = load(&format!("{HEAD}{table}{}", participant(3, 0))).unwrap();
    let (d, _) = m.dlink_participant().unwrap();
    let dev = d.link_config(48_000).device().unwrap();
    assert_eq!(
        (
            dev.arc_port,
            dev.cmc_port,
            dev.flows_port,
            dev.process_id,
            dev.rx_port_base,
            dev.tx_port_base
        ),
        (4441, 8801, 4456, 1, None, None)
    );
}

#[test]
fn absent_ports_keep_dante_s_defaults() {
    let m = load(&format!("{HEAD}{DLINK}{}", participant(3, 0))).unwrap();
    let dev = m.dlink.unwrap().link_config(48_000).device().unwrap();
    assert_eq!(
        (
            dev.arc_port,
            dev.cmc_port,
            dev.flows_port,
            dev.process_id,
            dev.rx_port_base,
            dev.tx_port_base
        ),
        (4440, 8800, 4455, 0, None, None)
    );
}

#[test]
fn the_three_control_ports_come_together() {
    let partial = format!("{DLINK}arc_port = 4441\n");
    assert!(refusal(&format!("{HEAD}{partial}{}", participant(1, 0))).contains("all three or none"));
}

#[test]
fn the_removed_keys_fail_the_load() {
    // intercom#28: `latency_ms` (the budget, gone in dlink v0.6.106) and `rx_port_base` (the flow
    // ports come from the slot since v0.6.117) are refused, never silently read another way.
    for key in [
        "latency_ms = 15",
        "rx_port_base = 30100",
        "tx_port_base = 30132",
    ] {
        let t = format!("{DLINK}{key}\n");
        let e = refusal(&format!("{HEAD}{t}{}", participant(1, 0)));
        assert!(e.contains("unknown field"), "{key}: {e}");
    }
}

// --- declared subscriptions (dlink v0.5.12) -----------------------------------------------------

#[test]
fn declared_subscriptions_reach_dstack_by_rx_number() {
    let table = format!(
        "{DLINK}[[dlink.subscribe]]\nrx = \"Click\"\ntx_channel = \"02\"\ntx_device = \"dasio\"\n\
         [[dlink.subscribe]]\nrx = \"FOH L\"\ntx_channel = \"01\"\ntx_device = \"dasio\"\n"
    );
    let m = load(&format!("{HEAD}{table}{}", participant(3, 0))).unwrap();
    let dev = m.dlink.unwrap().link_config(48_000).device().unwrap();
    let got: Vec<_> = dev
        .subscribe
        .iter()
        .map(|s| (s.rx, s.tx_channel.as_str(), s.tx_device.as_str()))
        .collect();
    // rx is the 1-based position of the name in `rx = ["FOH L", "FOH R", "Click"]`.
    assert_eq!(got, vec![(3, "02", "dasio"), (1, "01", "dasio")]);
}

#[test]
fn no_declared_subscription_leaves_dstack_s_list_empty() {
    let m = load(&format!("{HEAD}{DLINK}{}", participant(3, 0))).unwrap();
    assert!(m
        .dlink
        .unwrap()
        .link_config(48_000)
        .device()
        .unwrap()
        .subscribe
        .is_empty());
}

#[test]
fn a_subscription_names_a_known_rx_channel_once() {
    let unknown = format!(
        "{DLINK}[[dlink.subscribe]]\nrx = \"Talkback\"\ntx_channel = \"01\"\ntx_device = \"dasio\"\n"
    );
    assert!(refusal(&format!("{HEAD}{unknown}{}", participant(3, 0)))
        .contains("rx 'Talkback' is not one of the RX channels"));
    let twice = format!(
        "{DLINK}[[dlink.subscribe]]\nrx = \"Click\"\ntx_channel = \"01\"\ntx_device = \"dasio\"\n\
         [[dlink.subscribe]]\nrx = \"Click\"\ntx_channel = \"02\"\ntx_device = \"dasio\"\n"
    );
    assert!(refusal(&format!("{HEAD}{twice}{}", participant(3, 0)))
        .contains("rx 'Click' is declared twice"));
    let typo = format!(
        "{DLINK}[[dlink.subscribe]]\nrx = \"Click\"\nchannel = \"01\"\ntx_channel = \"01\"\ntx_device = \"dasio\"\n"
    );
    assert!(refusal(&format!("{HEAD}{typo}{}", participant(3, 0))).contains("unknown field"));
    let empty = format!(
        "{DLINK}[[dlink.subscribe]]\nrx = \"Click\"\ntx_channel = \"\"\ntx_device = \"dasio\"\n"
    );
    assert!(refusal(&format!("{HEAD}{empty}{}", participant(3, 0)))
        .contains("subscribe: rx 3: a valid Dante channel and device name"));
}

// --- the ring across threads (review round 1) ---------------------------------------------------

#[test]
fn a_third_thread_never_reads_more_frames_queued_than_the_ring_holds() {
    // The pump pushes, dlink-rx pops, and the block loop's snapshot reads `frames_queued` from a
    // third thread. A snapshot that loaded `written` before `read` could see the consumer pass its
    // stale `written` and wrap to ~usize::MAX.
    use std::sync::atomic::{AtomicBool, Ordering};
    let ring = Arc::new(SampleRing::new(64, 2));
    let stop = Arc::new(AtomicBool::new(false));
    let producer = {
        let (ring, stop) = (ring.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                ring.push_frames(1, |_, _| 1);
            }
        })
    };
    let consumer = {
        let (ring, stop) = (ring.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let _ = ring.pop_planar(1);
            }
        })
    };
    let end = Instant::now() + Duration::from_secs(3);
    let (mut worst, mut worst_raw) = (0usize, 0usize);
    while Instant::now() < end {
        worst = worst.max(ring.frames_queued());
        worst_raw = worst_raw.max(ring.queued_samples_unclamped());
    }
    stop.store(true, Ordering::Relaxed);
    producer.join().unwrap();
    consumer.join().unwrap();
    assert!(
        worst <= 64,
        "frames_queued read {worst} from a 64-frame ring"
    );
    // The load order itself (the clamp alone would hide a wrap as a full ring): both counters
    // move between the loads, so the raw reading may overshoot a little, but never wraps.
    assert!(
        worst_raw < 1 << 32,
        "the raw reading wrapped: {worst_raw} samples (written loaded before read?)"
    );
}

#[test]
fn two_threads_move_every_sample_in_order_and_untorn() {
    let ring = Arc::new(SampleRing::new(37, 3));
    const FRAMES: usize = 300_000;
    let producer = {
        let ring = ring.clone();
        std::thread::spawn(move || {
            let mut sent = 0usize;
            while sent < FRAMES {
                let before = ring.dropped_frames();
                let n = 7.min(FRAMES - sent);
                let base = sent;
                // Push only what fits, so nothing is dropped and the sequence stays whole.
                if ring.frames_queued() + n <= 37 {
                    ring.push_frames(n, |f, ch| (((base + f) * 3 + ch) % 30_000) as i16);
                    assert_eq!(ring.dropped_frames(), before);
                    sent += n;
                }
            }
        })
    };
    let mut got = 0usize;
    while got < FRAMES {
        if let Some(planar) = ring.pop_planar(1) {
            for (ch, c) in planar.iter().enumerate() {
                assert_eq!(
                    c[0],
                    ((got * 3 + ch) % 30_000) as i16,
                    "frame {got} ch {ch}"
                );
            }
            got += 1;
        }
    }
    producer.join().unwrap();
}

// --- the supervisor (review round 1) -------------------------------------------------------------

#[test]
fn a_device_that_cannot_start_is_counted_down_and_the_leg_stops_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let table = format!(
        "{HEAD}[dlink]\nname = \"intercom-test2\"\niface = \"no-such-nic0\"\nrx = [\"In 1\"]\nstate_file = \"{}\"\n{}",
        dir.path().join("dlink.toml").display(),
        participant(1, 0)
    );
    let m = load(&table).unwrap();
    let (d, pid) = m.dlink_participant().unwrap();
    let stats = Arc::new(DlinkStats::default());
    let leg = spawn_dlink(
        DlinkLegConfig {
            config: d.clone(),
            participant: pid,
            name: "foh_dante".into(),
            sample_rate: 48_000,
            block_frames: 256,
        },
        Arc::new(Mutex::new(input_buffers(&m))),
        stats.clone(),
    );
    // The first attempt runs at once (backoff 0), the second after 1 s.
    let end = Instant::now() + Duration::from_secs(5);
    while stats.snapshot().ends < 2 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let f = stats.snapshot();
    assert!(f.ends >= 2, "each failed start is counted: {f:?}");
    assert_eq!((f.starts, f.running, f.blocks), (0, false, 0), "{f:?}");
    // The stop lands inside a backoff sleep and returns within a watch step or two.
    let t = Instant::now();
    leg.stop();
    assert!(
        t.elapsed() < Duration::from_secs(2),
        "stop took {:?}",
        t.elapsed()
    );
}

#[test]
fn more_rx_channels_than_the_hub_reads_are_refused() {
    let names: Vec<String> = (1..=17).map(|n| format!("\"In {n}\"")).collect();
    let table = DLINK.replace(
        r#"["FOH L", "FOH R", "Click"]"#,
        &format!("[{}]", names.join(", ")),
    );
    let e = refusal(&format!("{HEAD}{table}{}", participant(1, 0)));
    assert!(e.contains("the hub reads at most 16"), "{e}");
}

// --- the deployed device over a phase-1 state file (review of the subscriptions) -----------------

#[test]
fn strih_snv_s_device_loads_over_the_phase_1_state_file() {
    // 1.9.3 ran with rx = ["Master", "Click"], beside which the config's "CLICK BEAT 3" and "GUIDE"
    // are new channels. dstack compares names case-insensitively: a clash would once have refused
    // the state, and the device would never have started.
    let m = Matrix::from_toml(include_str!("../../../intercom.strih-snv.toml")).unwrap();
    let mut d = m.dlink.unwrap();
    let dir = tempfile::tempdir().unwrap();
    d.state_file = dir.path().join("dlink.toml");
    let mut phase1 = d.clone();
    phase1.rx = vec!["Master".into(), "Click".into()];
    phase1.subscribe.clear();
    let old = phase1.link_config(48_000).device().unwrap();
    dstack::device::DeviceState::from_config(&old)
        .save(&d.state_file)
        .unwrap();
    let recorded = std::fs::read_to_string(&d.state_file).unwrap();
    let dev = d.link_config(48_000).device().unwrap();
    let load = || {
        let state = dstack::device::DeviceState::load_or_default(&dev)
            .expect("the device state loads over the older file");
        // The declared subscriptions hold on the channels nobody subscribed in Dante Controller.
        assert!(state.subscriptions[0].is_some() && state.subscriptions[1].is_some());
        state.rx
    };

    // A file from before dstack v1.5.3 does not say which names came from the config, so the saved
    // ones hold. Both strih boxes have such a file at their first start with v1.5.3.
    let unrecorded: String = recorded
        .lines()
        .filter(|l| !l.starts_with("#@"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert_ne!(unrecorded, recorded, "v1.5.3 records the config's names");
    std::fs::write(&d.state_file, unrecorded).unwrap();
    assert_eq!(load(), ["Master", "Click", "CLICK BEAT 3", "GUIDE"]);

    // With the record a name the config changed wins (dstack#718).
    std::fs::write(&d.state_file, recorded).unwrap();
    assert_eq!(load(), ["PA 0DB L", "PA 0DB R", "CLICK BEAT 3", "GUIDE"]);
}

// --- the flow ports come from the device's slot (dstack v0.6.117, intercom#28) -------------------

#[test]
fn every_deployed_device_takes_its_slot_s_flow_ports_inside_dstack_s_range() {
    // camera-box#1519: one generic stateful Dante-leg filter on every PC accepts dstack's flow
    // range (29800-31847). The hub's device declares no base, so dstack binds its own slot's
    // block (strih-snv ARC 4441 = slot 1: RX 29864-29895, TX 29896-29927; strih-pp ARC 4442 = slot
    // 2: RX 29928-29959, TX 29960-29991), clear of OBS's strih-obs (slot 0).
    use dstack::device::ports::{flow_bases, FLOW_PORT_FIRST, FLOW_PORT_LAST, PORT_SLOTS};
    let mut devices = 0;
    for (name, toml) in [
        (
            "strih-snv",
            include_str!("../../../intercom.strih-snv.toml"),
        ),
        ("strih-pp", include_str!("../../../intercom.strih-pp.toml")),
        (
            "stream-snv",
            include_str!("../../../intercom.stream-snv.toml"),
        ),
        (
            "stream-pp",
            include_str!("../../../intercom.stream-pp.toml"),
        ),
    ] {
        // The two strih boxes have a Dante network (strih-pp since its rig upgrade, intercom#32).
        let Some(d) = Matrix::from_toml(toml).unwrap().dlink else {
            assert!(
                !name.starts_with("strih-"),
                "{name} runs the hub's Dante device"
            );
            continue;
        };
        devices += 1;
        let dev = d.link_config(48_000).device().unwrap();
        assert_eq!(
            (dev.rx_port_base, dev.tx_port_base),
            (None, None),
            "{name}: no fixed base, the slot's own block"
        );
        // What dstack binds (its own function, not this test's arithmetic).
        let bases = flow_bases(dev.rx_port_base, dev.tx_port_base, dev.arc_port).unwrap();
        assert!(bases.warnings.is_empty(), "{name}: {:?}", bases.warnings);
        assert!(
            bases.slot.is_some_and(|k| k < PORT_SLOTS),
            "{name}: {bases:?}"
        );
        for base in [bases.rx, bases.tx] {
            let ports = u32::from(base)..=u32::from(base) + 31;
            assert!(
                *ports.start() >= u32::from(FLOW_PORT_FIRST)
                    && *ports.end() <= u32::from(FLOW_PORT_LAST),
                "{name}: flow ports {ports:?} leave {FLOW_PORT_FIRST}-{FLOW_PORT_LAST}"
            );
        }
        // Distinct slots: the two hubs never share a block if they ever meet on one network.
        let want = match name {
            "strih-snv" => (Some(1), 29_864, 29_896),
            "strih-pp" => (Some(2), 29_928, 29_960),
            _ => panic!("{name}: an unexpected Dante device"),
        };
        assert_eq!((bases.slot, bases.rx, bases.tx), want, "{name}");
    }
    assert_eq!(devices, 2, "both strih hubs' devices were checked");
}

// The refusal's range is exactly what `ms_to_ns` takes: both ends are accepted (intercom#30).
#[test]
fn a_latency_term_at_either_end_of_the_range_is_accepted() {
    use intercom_hub::dlink_leg::{ms_to_ns, MAX_TERM_MS, MIN_TERM_MS};
    assert_eq!(MIN_TERM_MS, 0.000001);
    assert_eq!(MAX_TERM_MS, 1000.0);
    assert_eq!(ms_to_ns(0.000001), Some(1));
    assert_eq!(ms_to_ns(0.0000011), Some(1));
    assert_eq!(ms_to_ns(999.999999), Some(999_999_999));
    assert_eq!(ms_to_ns(1000.0), Some(1_000_000_000));
    assert_eq!(ms_to_ns(0.0000009), None);
    assert_eq!(ms_to_ns(1000.000001), None);
}

// intercom#46 (dstack#381): strih-pp ran P = 4.5 ms from 25.11.2026 and had a late packet with
// network peaks up to 4.24 ms, so it went back to 13.04 ms. After the PP link fix (dstack#487),
// the 29.11 service peaked at 2362 us network latency, so P steps to 8 ms = the default 1 ms
// network latency + a 7 ms receive buffer. intercom#77 (16.12.2026, dstack v0.6.298 with the #526
// pump fixes): P steps to 6 ms = 1 ms + a 5 ms receive buffer. intercom#92 (owner 16.12.2026): strih-snv
// goes from the default 13.04 ms to P 26 ms = 1 ms + a 25 ms receive buffer (the pump ran up to 21.6 ms late).
#[test]
fn strih_pp_runs_6_ms_and_strih_snv_26_ms() {
    let pp = Matrix::from_toml(include_str!("../../../intercom.strih-pp.toml"))
        .unwrap()
        .dlink
        .unwrap();
    assert_eq!(
        (pp.network_latency_ms, pp.receive_buffer_ms),
        (None, Some(5.0))
    );
    let split = pp.link_config(48_000).split().unwrap();
    assert_eq!(split.receive_buffer_ns, 5_000_000);
    assert_eq!(
        split.latency_ns, 6_000_000,
        "P = 1 ms network + 5 ms buffer"
    );
    let snv = Matrix::from_toml(include_str!("../../../intercom.strih-snv.toml"))
        .unwrap()
        .dlink
        .unwrap();
    assert_eq!(
        (snv.network_latency_ms, snv.receive_buffer_ms),
        (None, Some(25.0)),
        "strih-snv: 1 ms network (default) + 25 ms buffer"
    );
    let split = snv.link_config(48_000).split().unwrap();
    assert_eq!(split.receive_buffer_ns, 25_000_000);
    assert_eq!(split.latency_ns, 26_000_000, "strih-snv: P = 26 ms");
}
