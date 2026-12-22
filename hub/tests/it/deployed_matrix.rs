//! The checked-in strih-snv matrix must LOAD through the same `Matrix::from_toml` the daemon runs
//! (issue 1345 M1, review F2). The Python converter pytest pins byte-for-byte parity + parses the
//! TOML with `tomllib`, but it does NOT exercise the Rust role/adapter/channel-range/self-route
//! rules — so a future converter/XML change could produce a syntactically-valid TOML the daemon
//! REJECTS at rig startup. This closes that Tier-0 gap: CI loads the real deployed matrix here.

use intercom_hub::matrix::{Matrix, ADAPTER_ALSA, ADAPTER_VBAN, PROGRAM_OUT_ROLE};
use intercom_hub::webrtc_signal::TurnMode;

const DEPLOYED_TOML: &str = include_str!("../../../intercom.strih-snv.toml");

#[test]
fn deployed_strih_lx_matrix_loads_and_has_the_expected_shape() {
    let m = Matrix::from_toml(DEPLOYED_TOML)
        .expect("the deployed intercom.strih-snv.toml must load through Matrix::from_toml");

    // issue 1439 phase 2: the VB-Matrix grid minus VASIO8 (the old OBS program capture) and its 4 points.
    assert_eq!(
        m.participants.len(),
        12,
        "expected 11 participants + the dlink device (intercom#5; the dead VBAN fohabl, lv1 and mbc legs dropped, #69)"
    );
    assert_eq!(
        m.points.len(),
        208,
        "expected the 216-point VB-Matrix grid minus VASIO8's 4 and the dead lv1 leg's 4 (#69)"
    );
    // intercom#34: the cutters' level sliders (the points they trim: tests/it/levels_34.rs); since
    // intercom#38 one per source plus the master (tests/it/levels_38.rs), not the four groups.
    let sliders: Vec<&str> = m.levels.specs().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        sliders,
        [
            "foh", "click", "cam1", "cam2", "cam3", "cam4", "cam5", "cam6", "cam7", "telefony",
            "master"
        ]
    );

    // intercom#5: the four declared FOH subscriptions reach dstack's device config.
    let dev = m
        .dlink
        .as_ref()
        .expect("strih-snv carries the Dante device")
        .link_config(48_000)
        .device()
        .expect("dstack accepts the deployed [dlink]");
    // intercom#5: the FOH Dante sources run at 96 kHz; a Dante flow needs both ends at one rate
    // (dstack 3.11.2026), so the device runs at 96 kHz and dlink halves it to the hub's 48 kHz.
    assert_eq!(dev.sample_rate, 96_000);
    // The live subscriptions since dcontroller's FOH rename of 20.12.2026 (intercom#91).
    let subs: Vec<_> = dev
        .subscribe
        .iter()
        .map(|s| (s.rx, s.tx_channel.as_str(), s.tx_device.as_str()))
        .collect();
    assert_eq!(
        subs,
        vec![
            (1, "PA 0DB L", "foh-abl-yamaha-accelerator"),
            (2, "PA 0DB R", "foh-abl-yamaha-accelerator"),
            (3, "CLICK BEAT 3", "band-asio-dante"),
            (4, "GUIDE IEM", "band-asio-dante")
        ]
    );

    // 7 VBAN inputs and 7 active VBAN outputs (cam1..7; the dead lv1/mbc legs dropped, #69).
    let vban_in = m
        .participants
        .iter()
        .filter(|p| p.adapter == ADAPTER_VBAN && p.in_stream.is_some())
        .count();
    let vban_out = m.vban_outputs().len();
    assert_eq!(vban_in, 7, "expected 7 VBAN inputs");
    assert_eq!(vban_out, 7, "expected 7 active VBAN outputs");

    // The mix-minus invariant is upheld structurally (from_toml would have refused a self-route).
    assert!(
        m.points.iter().all(|pt| pt.src != pt.dst),
        "no self-route point may survive load"
    );

    // Spot-check the −8 dB FOH program ref into the cutters survived into the resolved matrix. Since
    // the intercom#5 cut-over the FOH feed is the Dante device, which took every fohabl point.
    let fohabl = m.id_of("foh_dante").expect("foh_dante participant");
    // intercom#69: the dead VBAN fohabl leg is not declared at all (no permanent warn on the Map).
    assert!(
        m.id_of("fohabl").is_none(),
        "the dead VBAN fohabl leg is not shipped"
    );
    // intercom#69: lv1 and mbc sent 0 packets over the 13.12.2026 SNV service: not shipped either,
    // and no point names them.
    for dead in ["lv1", "mbc"] {
        assert!(
            m.id_of(dead).is_none(),
            "the dead VBAN {dead} leg is not shipped"
        );
    }
    let cutters = m.id_of("cutters").expect("cutters participant");
    let cams: Vec<usize> = (1..=7)
        .filter_map(|i| m.id_of(&format!("cam{i}")))
        .collect();
    assert_eq!(cams.len(), 7);
    let fohabl_cutters: Vec<_> = m
        .points
        .iter()
        .filter(|pt| pt.src == fohabl && pt.dst == cutters && pt.in_ch == 1)
        .collect();
    assert!(
        !fohabl_cutters.is_empty(),
        "the FOH program in1 must route to the cutters"
    );
    assert!(
        fohabl_cutters
            .iter()
            .all(|pt| (pt.gain_db - (-8.0)).abs() < 1e-6),
        "the FOH program ref must stay at -8 dB"
    );
    // A program reference must NEVER reach a cambox output.
    assert!(
        !m.points
            .iter()
            .any(|pt| pt.src == fohabl && cams.contains(&pt.dst)),
        "program references must never reach a cambox output"
    );

    // intercom#42 phase 4: strih-snv's phones are the hub's own WebRTC leg, with the
    // hub's Cloudflare TURN relay for the phones on mobile data (the venue uplink is CGNAT).
    let phones = m
        .webrtc_participant()
        .expect("a webrtc participant (phones) is present");
    assert_eq!(m.participants[phones].name, "phones");
    assert_eq!(m.participants[phones].role, "phones");
    let w = m.webrtc.as_ref().expect("the [webrtc] table is present");
    assert_eq!(w.validate(), Ok("0.0.0.0:6992".parse().unwrap()));
    assert_eq!(w.turn_mode(), TurnMode::Cloudflare);
    // The default host candidates: the box's LAN addresses minus the Dante leg, which the hub
    // knows from the [dlink] iface (the Dante guard), so no explicit host_ips is needed.
    assert!(
        w.host_ips.is_empty(),
        "host_ips stays the hub's LAN-only default"
    );
    assert_eq!(w.max_phones, 16);
    assert_eq!(
        m.dlink.as_ref().map(|d| d.iface.as_str()),
        Some("enp7s0.70"),
        "the Dante NIC the default host candidates exclude"
    );

    // Janus was removed in 1.9.43 (intercom#42): the deployed TOML no longer carries its [janus]
    // table (the hub would refuse it).
    assert!(
        !DEPLOYED_TOML.contains("\n[janus]"),
        "the strih-snv TOML has no [janus] table"
    );

    // issue 1439 phase 2 (owner ROZHODNUTE 22.10.2026): the hub is the intercom only and forwards nothing
    // into the strih OBS, which receives the console's VBAN program itself (the obs-vban source).
    assert!(
        m.program_out().is_none(),
        "the strih-snv hub must declare no program_out sink"
    );
    assert!(
        !m.participants.iter().any(|p| p.role == PROGRAM_OUT_ROLE),
        "no program_out participant"
    );
    assert!(
        m.id_of("program_monitor").is_none(),
        "VASIO8 is not carried into the hub at all"
    );

    // issue 1438: the cutters open the MiniFuse 4 directly through ALSA (card ID M4), no PipeWire
    // capture or playback node is left in the matrix.
    assert!(
        m.local_inputs().is_empty(),
        "no pipewire capture input is left (the cutters record through arecord)"
    );
    let cards = m.alsa_cards();
    assert_eq!(cards.len(), 1, "one card leg (the cutters)");
    let c = &cards[0];
    assert_eq!(m.participants[c.participant].name, "cutters");
    assert_eq!(m.participants[c.participant].adapter, ADAPTER_ALSA);
    assert_eq!(
        c.card, "M4",
        "the MiniFuse 4 by its ALSA card ID, never an index"
    );
    assert_eq!(c.device, 0);
    assert_eq!(c.in_channels, 2, "two cutter mics");
    assert_eq!(c.hw_in_channels, 6, "the MiniFuse captures 6 channels");
    assert_eq!(c.in_map, [0, 1], "the mics are hw inputs 1 and 2");
}

#[test]
fn deployed_matrix_plays_the_cutters_mix_to_the_minifuse_with_talkback_gain() {
    // issue 1345 (24.9.2026): the operator heard nothing because the cutters were capture-only.
    // issue 1438: the cutters' 4 outputs play on the MiniFuse's hw outputs 1-4 of 6 through aplay.
    let m = Matrix::from_toml(DEPLOYED_TOML).expect("the deployed matrix loads");
    let cutters = m.id_of("cutters").expect("cutters");
    assert!(
        m.local_outputs().is_empty(),
        "no pipewire playback egress is left"
    );
    let cards = m.alsa_cards();
    assert_eq!(cards.len(), 1);
    let c = &cards[0];
    assert_eq!(c.participant, cutters);
    assert_eq!(
        c.out_channels, 4,
        "the 4 MiniFuse outputs the VB-Matrix fed"
    );
    assert_eq!(c.hw_out_channels, 6, "the MiniFuse plays 6 channels");
    assert_eq!(c.out_map, [0, 1, 2, 3]);
    assert_eq!(c.period_frames, 256, "one hub block");

    // Owner ruling 24.9.2026: no hub makeup gain on the talkback -- every cutters -> phones / camN
    // point is unity (the level is set on the MiniFuse preamp).
    let talkback: Vec<_> = m.points.iter().filter(|p| p.src == cutters).collect();
    assert!(!talkback.is_empty());
    assert!(talkback.iter().all(|p| p.gain_db.abs() < 1e-6));
}
