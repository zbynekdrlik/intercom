//! issue 1412: the Poprad matrices must LOAD through the same `Matrix::from_toml` the daemon runs.
//! stream-pp is program-only (lv1's VBAN `stream` -> the `strih-program` sink); strih-pp carries the
//! camera intercom (ROZHODNUTE 13.10.2026). Since issue 1439 reached strih-pp (24.10.2026, design
//! 6385519443) its hub forwards nothing into OBS: lv1 sends `strih-obs` straight into the OBS obs-vban
//! source, so the strih-pp matrix has no `program_out` and no pipewire participant.

use intercom_hub::matrix::{Matrix, ADAPTER_PIPEWIRE, ADAPTER_VBAN, PROGRAM_OUT_ROLE};

const PP_TOML: &str = include_str!("../../../intercom.strih-pp.toml");
const STREAM_PP_TOML: &str = include_str!("../../../intercom.stream-pp.toml");

/// ROZHODNUTE 13.10.2026 (owner: "prehod to"): the Poprad camera intercom runs on the strih-pp hub,
/// the SNV shape for cam1/4/6/7 + the phones + the cutters. Issue 1439 (24.10.2026): no program path
/// into OBS any more, and nothing on the hub needs PipeWire (issue 1440).
#[test]
fn strih_pp_matrix_loads_as_the_camera_intercom_without_a_program_out() {
    let m = Matrix::from_toml(PP_TOML).expect("the PP matrix must load through Matrix::from_toml");
    assert!(
        m.id_of("program_out").is_none(),
        "no program_out participant"
    );
    assert!(
        m.program_out().is_none(),
        "the hub forwards nothing into OBS"
    );
    assert!(
        m.participants.iter().all(|p| p.adapter != ADAPTER_PIPEWIRE),
        "no pipewire participant on strih-pp"
    );
    // issue 1431: every camera cam1-7 (a joint event brings the SNV cameras here too);
    // intercom#32: + the Dante participant, which took lv1's four points (lv1 routed nowhere);
    // intercom#85: - the vestibule and its two points (dstack's dlisten plays HDMI-1 now);
    // intercom#69: - the dead lv1 leg, which had no point left.
    assert_eq!((m.participants.len(), m.points.len()), (10, 162));
    // intercom#34: the cutters' level sliders (no click at PP; tests/it/levels_34.rs); since
    // intercom#38 one per source plus the master (tests/it/levels_38.rs), not the three groups.
    let sliders: Vec<&str> = m.levels.specs().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        sliders,
        ["program", "cam1", "cam2", "cam3", "cam4", "cam5", "cam6", "cam7", "telefony", "master"]
    );
    assert!(m.webrtc_participant().is_some(), "the phones leg");
    assert_eq!(
        m.video.as_ref().map(|v| v.socket.to_str().unwrap()),
        Some("/run/intercom-picture/picture.sock")
    );
    let mut sent: Vec<String> = m
        .vban_outputs()
        .iter()
        .map(|(id, _, _)| m.participants[*id].name.clone())
        .collect();
    sent.sort();
    assert_eq!(
        sent,
        ["cam1", "cam2", "cam3", "cam4", "cam5", "cam6", "cam7"]
    );
}

/// issue 1412 slice B: the Linux stream box takes its program audio as VBAN `stream` from lv1
/// (owner ROZHODNUTE 11.10.2026).
#[test]
fn stream_pp_matrix_loads_as_a_program_only_hub() {
    assert_program_only(STREAM_PP_TOML, "stream");
}

fn assert_program_only(toml: &str, stream: &str) {
    let m = Matrix::from_toml(toml).expect("the PP matrix must load through Matrix::from_toml");
    assert_eq!(m.participants.len(), 2, "lv1 + program_out only");
    // The program mix is SUMMED through the matrix points; `source_streams` only names the
    // streams. Without the two points the hub received lv1 and wrote silence to the OBS sink
    // (live on strih-pp + stream-pp, 11.10.2026).
    let src_id = m.id_of("lv1").expect("lv1");
    let out_id = m.id_of("program_out").expect("program_out");
    let mut routes: Vec<(usize, usize, usize, usize, f32)> = m
        .points
        .iter()
        .map(|p| (p.src, p.in_ch, p.dst, p.out_ch, p.gain_db))
        .collect();
    routes.sort_by_key(|r| r.1);
    assert_eq!(
        routes,
        [(src_id, 1, out_id, 1, 0.0), (src_id, 2, out_id, 2, 0.0)],
        "exactly lv1 ch1 -> program_out ch1 and ch2 -> ch2 at unity, nothing else"
    );
    assert!(m.webrtc_participant().is_none(), "no phones leg in PP yet");
    assert!(m.video.is_none(), "no Interkom picture in PP yet");
    assert!(
        m.vban_outputs().is_empty(),
        "the PP hub must never SEND VBAN (no cambox participant)"
    );

    let src = &m.participants[m.id_of("lv1").expect("lv1")];
    assert_eq!(src.adapter, ADAPTER_VBAN);
    assert_eq!(src.role, "program_ref");
    assert_eq!(src.in_stream.as_deref(), Some(stream));
    assert_eq!(src.in_channels, 2);

    let (id, target, streams) = m.program_out().expect("a program_out sink");
    assert_eq!(m.participants[id].role, PROGRAM_OUT_ROLE);
    assert_eq!(m.participants[id].adapter, ADAPTER_PIPEWIRE);
    assert_eq!(target, "strih-program");
    assert_eq!(streams, [stream.to_string()]);
}

/// intercom#85 (owner 14.12.2026 + 18.12.2026): the PP vestibule TV's program audio left the hub;
/// dstack's dlisten plays dsg's Dante stream onto HDMI-1. The PP matrix has no `vestibule`
/// participant, no `program_monitor` and no point into anything but the cutters from the program.
#[test]
fn strih_pp_has_no_vestibule_and_no_hdmi_leg() {
    let m = Matrix::from_toml(PP_TOML).expect("the PP matrix must load through Matrix::from_toml");
    assert!(
        m.id_of("vestibule").is_none(),
        "the vestibule is on dlisten"
    );
    assert!(
        m.participants
            .iter()
            .all(|p| p.adapter != "alsa_hdmi" && p.role != "program_monitor"),
        "no participant is on the removed HDMI leg"
    );
    assert!(
        !PP_TOML.lines().any(|l| {
            let l = l.trim_start();
            !l.starts_with('#') && (l.contains("alsa_hdmi") || l.contains("hdmi_connector"))
        }),
        "no TOML line (outside comments) names the HDMI leg"
    );
    // The header says where the vestibule audio went and how to roll back (dlisten holds the PCM).
    let header: String = PP_TOML
        .lines()
        .take_while(|l| !l.starts_with('['))
        .collect::<Vec<_>>()
        .join("\n");
    for want in [
        "18.12.2026 (intercom#85",
        "dlisten",
        "v1.9.67",
        "stop + disable dlisten.service",
    ] {
        assert!(header.contains(want), "the header note names {want:?}");
    }
}

/// intercom#85: a TOML that still names the removed HDMI leg fails the load loudly, naming the
/// release that removed it and the pin that keeps it, like a `[janus]` table (never a hub that
/// silently drops the vestibule). The shape is the old strih-pp `vestibule` participant.
#[test]
fn a_toml_with_the_removed_alsa_hdmi_adapter_is_refused_with_a_clear_error() {
    use intercom_hub::matrix::ALSA_HDMI_REMOVED;
    let old = format!(
        "{PP_TOML}\n[[participant]]\nname = \"vestibule\"\nrole = \"program_monitor\"\n\
         adapter = \"alsa_hdmi\"\nhdmi_connector = \"HDMI-1\"\nin_channels = 0\nout_channels = 2\n"
    );
    let err = format!(
        "{:#}",
        Matrix::from_toml(&old).expect_err("alsa_hdmi must be refused")
    );
    assert!(
        err.contains("participant 'vestibule': adapter 'alsa_hdmi' is no longer supported"),
        "{err}"
    );
    assert!(err.contains(ALSA_HDMI_REMOVED), "{err}");
    assert!(ALSA_HDMI_REMOVED.contains("pin intercom v1.9.67"));
    assert!(ALSA_HDMI_REMOVED.contains("stop and disable dlisten.service"));
    assert!(ALSA_HDMI_REMOVED.contains("dlisten"));
    // The leg's keys alone are refused too, on any adapter, never silently ignored.
    for (key, line) in [
        ("hdmi_connector", "hdmi_connector = \"HDMI-1\""),
        ("hdmi_delay_ms", "hdmi_delay_ms = 0"),
    ] {
        let stray = PP_TOML.replacen(
            "name = \"cutters\"\n",
            &format!("name = \"cutters\"\n{line}\n"),
            1,
        );
        assert_ne!(stray, PP_TOML, "the cutters block is where the key goes");
        let err = format!("{:#}", Matrix::from_toml(&stray).expect_err(line));
        let want = format!("participant 'cutters': {key} is no longer supported");
        assert!(err.contains(&want), "{line}: {err}");
        assert!(err.contains(ALSA_HDMI_REMOVED), "{line}: {err}");
    }
}

/// issue 1438: the PP cutters open the Yamaha MG-XU directly through ALSA by its card ID `MGXU`
/// (2 in / 2 out, its hw channels 1 and 2), so a card that leaves USB is the leg DOWN, never a
/// PipeWire fallback into the program sink (22.10.2026).
#[test]
fn strih_pp_cutters_open_the_mg_xu_by_card_id_1438() {
    use intercom_hub::matrix::ADAPTER_ALSA;
    let m = Matrix::from_toml(PP_TOML).expect("the PP matrix must load through Matrix::from_toml");
    let cutters = m.id_of("cutters").expect("cutters");
    assert_eq!(m.participants[cutters].adapter, ADAPTER_ALSA);
    assert!(
        m.local_inputs().is_empty() && m.local_outputs().is_empty(),
        "no pipewire node is left on the cutters"
    );
    let cards = m.alsa_cards();
    assert_eq!(cards.len(), 1);
    let c = &cards[0];
    assert_eq!(
        (c.participant, c.card.as_str(), c.device),
        (cutters, "MGXU", 0)
    );
    assert_eq!((c.in_channels, c.hw_in_channels), (2, 2));
    assert_eq!((c.out_channels, c.hw_out_channels), (2, 2));
    assert_eq!(c.in_map, [0, 1]);
    assert_eq!(c.out_map, [0, 1]);
    // Issue 1439 (24.10.2026): no program sink either; OBS takes lv1's `strih-obs` itself.
    assert!(m.program_out().is_none());
}

/// intercom#32 (owner 18.11.2026, the PP rig upgrade: "PP on the SNV level"): the strih-pp hub is
/// its own Dante device, the strih-snv shape: dsg's stream master L/R at 96 kHz. It took every
/// point lv1's VBAN had (the SNV cut-over pattern): the cans at -8 dB (the vestibule's unity pair
/// went to dstack's dlisten, intercom#85); the
/// dead lv1 leg is not shipped any more (intercom#69), so the program never sounds twice.
#[test]
fn strih_pp_hears_dsg_s_stream_master_over_its_own_dante_device() {
    let m = Matrix::from_toml(PP_TOML).expect("the PP matrix must load");
    let d = m
        .dlink
        .as_ref()
        .expect("strih-pp runs the hub's Dante device");
    assert_eq!(d.name, "strih-pp-intercom");
    assert_eq!(
        d.iface, "enp5s0f1.70",
        "camera-box: the Dante VLAN on the X520 rig port"
    );
    assert_eq!(d.network_rate, Some(96_000), "dsg runs 96 kHz");
    assert_eq!(d.rx, ["STREAM L", "STREAM R"]);
    let subs: Vec<(&str, &str, &str)> = d
        .subscribe
        .iter()
        .map(|s| (s.rx.as_str(), s.tx_channel.as_str(), s.tx_device.as_str()))
        .collect();
    assert_eq!(
        subs,
        [
            ("STREAM L", "STREAM master L", "soundgrid-pp"),
            ("STREAM R", "STREAM master R", "soundgrid-pp"),
        ]
    );
    let dante = m.id_of("dsg_dante").expect("the dlink participant");
    let name = |id: usize| m.participants[id].name.as_str();
    let mut from_dante: Vec<(&str, usize, usize, f32)> = m
        .points
        .iter()
        .filter(|p| p.src == dante)
        .map(|p| (name(p.dst), p.in_ch, p.out_ch, p.gain_db))
        .collect();
    from_dante.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert_eq!(
        from_dante,
        [("cutters", 1, 1, -8.0), ("cutters", 2, 2, -8.0),]
    );
    assert!(
        m.id_of("lv1").is_none(),
        "the dead VBAN lv1 leg is not shipped (intercom#69)"
    );
}
