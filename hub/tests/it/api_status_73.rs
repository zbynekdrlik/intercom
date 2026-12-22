//! intercom#73: each `/api/status` link carries its one-way latency as the number `latency_ms`
//! (airuleset `rules/av-rig-services.md` item 6, airuleset#1453), not as text inside `detail`.
//! Absent = the hub measures none for that leg.

use std::time::Instant;

use intercom_hub::matrix::Matrix;
use intercom_hub::state::{HubState, JitterFacet, RuntimeStats};
use intercom_hub::status::{hub_status, HubStatus, Link, StatusWatch};

const SNV: &str = include_str!("../../../intercom.strih-snv.toml");

fn status(s: &HubState) -> HubStatus {
    hub_status(s, "run", &mut StatusWatch::new(), Instant::now())
}

fn link<'a>(st: &'a HubStatus, id: &str) -> &'a Link {
    st.links
        .iter()
        .find(|l| l.id == id)
        .unwrap_or_else(|| panic!("no link {id} in {:?}", st.links))
}

fn jitter(target_frames: usize) -> JitterFacet {
    JitterFacet {
        target_frames,
        depth_frames: 0,
        depth_min_frames: 0,
        rate_ppm: 0.0,
        rate_fit_ppm: None,
        asrc_phase_frames: 0.0,
        resyncs: 0,
        stalls: 0,
        primed: true,
    }
}

fn snv() -> HubState {
    let m = Matrix::from_toml(SNV).unwrap();
    let live = RuntimeStats {
        last_rx_age_ms: Some(1),
        ..Default::default()
    };
    let stats = vec![live; m.participants.len()];
    HubState::snapshot(&m, "v", &stats)
}

#[test]
fn a_resampler_leg_carries_its_receive_buffer_as_latency_ms_and_not_in_detail() {
    let mut s = snv();
    let cam1 = s
        .participants
        .iter_mut()
        .find(|p| p.name == "cam1")
        .unwrap();
    cam1.jitter = Some(jitter(768)); // 768 frames at 48 kHz

    // intercom#69: the program feeds left strih-snv's VBAN legs, so cam2 carries the program
    // feed's 1792-frame target to pin the 0.01 ms rounding.
    let cam2 = s
        .participants
        .iter_mut()
        .find(|p| p.name == "cam2")
        .unwrap();
    cam2.jitter = Some(jitter(1792)); // 37.333… ms
    let st = status(&s);
    assert_eq!(link(&st, "cam1").latency_ms, Some(16.0));
    assert_eq!(
        link(&st, "cam2").latency_ms,
        Some(37.33),
        "rounded to 0.01 ms"
    );
    for id in ["cam1", "cam2"] {
        let d = &link(&st, id).detail;
        assert!(!d.ends_with(" ms"), "{id}: the latency left detail: {d}");
    }
}

#[test]
fn a_dante_edge_carries_the_device_latency() {
    let mut s = snv();
    let p = s
        .participants
        .iter_mut()
        .find(|p| p.adapter == "dlink")
        .unwrap();
    let want = p.dlink.as_ref().unwrap().latency.unwrap().latency_ns as f64 / 1e6;
    p.dlink.as_mut().unwrap().facet.running = true;
    let st = status(&s);
    let dante: Vec<&Link> = st.links.iter().filter(|l| l.kind == "dante").collect();
    assert!(!dante.is_empty());
    for l in dante {
        assert_eq!(
            l.latency_ms,
            Some((want * 100.0).round() / 100.0),
            "{}",
            l.id
        );
        assert!(!l.detail.ends_with(" ms"), "{}", l.detail);
    }
}

#[test]
fn an_unknown_latency_is_absent_from_the_json() {
    let s = snv();
    let st = status(&s);
    // No jitter facet on cam1 yet: the hub measures no latency for it.
    assert_eq!(link(&st, "cam1").latency_ms, None);
    let v = serde_json::to_value(&st).unwrap();
    let cam1 = v["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"] == "cam1")
        .unwrap();
    assert!(cam1.get("latency_ms").is_none(), "{cam1}");

    let mut s = snv();
    s.participants
        .iter_mut()
        .find(|p| p.name == "cam1")
        .unwrap()
        .jitter = Some(jitter(768));
    let v = serde_json::to_value(status(&s)).unwrap();
    let cam1 = v["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"] == "cam1")
        .unwrap();
    assert_eq!(cam1["latency_ms"], 16.0);
}
