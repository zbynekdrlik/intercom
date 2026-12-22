//! intercom#56: the optional `[dlink] work_margin_ms` (dlink's pump margin W), prepared for an
//! opt-in experiment of dstack#526. It is off by default and is not a fix: unset must give exactly
//! the config and the latency split the hub had before the key. dlink alone decides the limits
//! (`Config::device` / `Config::split`); the hub checks only the ms format its other terms share.

use intercom_hub::dlink_leg::DlinkConfig;
use intercom_hub::matrix::Matrix;
use intercom_hub::state::{HubState, RuntimeStats};

const SNV: &str = include_str!("../../../intercom.strih-snv.toml");
const PP: &str = include_str!("../../../intercom.strih-pp.toml");

/// The W strih-snv ships since intercom#92 (owner 18.12.2026).
const SNV_W: &str = "work_margin_ms = 42.67\n";

/// strih-snv's shipped TOML without its W line: the key's own behaviour is tested from "unset".
fn snv_unset() -> String {
    assert_eq!(
        SNV.matches(SNV_W).count(),
        1,
        "one shipped work_margin_ms line"
    );
    SNV.replace(SNV_W, "")
}

/// strih-snv's shipped TOML with `lines` added to its `[dlink]` table.
fn snv_with(lines: &str) -> anyhow::Result<Matrix> {
    let at = "network_rate = 96000\n";
    let snv = snv_unset();
    assert_eq!(snv.matches(at).count(), 1, "one [dlink] network_rate line");
    Matrix::from_toml(&snv.replace(at, &format!("{at}{lines}\n")))
}

fn refusal(value: &str) -> String {
    let m = snv_with(&format!("work_margin_ms = {value}"));
    format!("{:#}", m.expect_err(&format!("{value} must be refused")))
}

/// The device the hub started before the key existed, built by hand with dlink's API: nothing here
/// calls `work_margin_ns`.
fn before_the_key(d: &DlinkConfig) -> dlink::Config {
    let mut c = dlink::Config::new(d.name.clone(), d.state_file.clone())
        .rx(d.rx.iter().cloned())
        .sample_rate(48_000)
        .product("newlevel", "intercom-hub")
        .ports(dlink::Ports {
            arc: d.arc_port.unwrap(),
            cmc: d.cmc_port.unwrap(),
            flows: d.flows_port.unwrap(),
        })
        .process_id(d.process_id.unwrap())
        .network_rate(96_000);
    if let Some(ms) = d.receive_buffer_ms {
        // strih-pp 5 ms (intercom#77), strih-snv 25 ms (intercom#92): whole ms in both TOMLs.
        c = c.receive_buffer_ns(ms as u64 * 1_000_000);
    }
    for sub in &d.subscribe {
        let i = d.rx.iter().position(|r| *r == sub.rx).unwrap();
        c = c.subscribe(i + 1, sub.tx_channel.clone(), sub.tx_device.clone());
    }
    c
}

#[test]
fn unset_the_key_keeps_the_config_and_split_it_had_before() {
    // (TOML, P, the receive buffer, the hand-off lead H in samples, the RX path): the numbers of
    // 1.9.38 (dlink v0.6.215; strih-pp P 6 ms since 1.9.61, intercom#77; strih-snv P 26 ms since
    // 1.9.63, intercom#92), W 1440 samples = 15 ms on
    // both. strih-snv ships W 42.67 ms since intercom#92: its line is taken out here.
    let snv = snv_unset();
    for (name, toml, p, buffer, lead, path) in [
        (
            "strih-snv",
            snv.as_str(),
            26_000_000,
            25_000_000,
            748,
            27_958_333,
        ),
        ("strih-pp", PP, 6_000_000, 5_000_000, 172, 7_958_333),
    ] {
        assert!(!toml.contains("work_margin"), "{name}: unset");
        let d = Matrix::from_toml(toml).unwrap().dlink.unwrap();
        let c = d.link_config(48_000);
        assert_eq!(c, before_the_key(&d), "{name}: the same dlink config");
        let device = c.device().unwrap();
        assert_eq!(device, before_the_key(&d).device().unwrap(), "{name}");
        assert_eq!(
            (device.block, device.sample_rate, device.work_margin),
            (128, 96_000, 1440),
            "{name}"
        );
        let s = c.split().unwrap();
        assert_eq!(
            (s.network_latency_ns, s.receive_buffer_ns, s.latency_ns),
            (1_000_000, buffer, p),
            "{name}"
        );
        assert_eq!((s.margin, s.work_margin_ns), (1440, 15_000_000), "{name}");
        assert_eq!(s.handoff_lead, lead, "{name}");
        assert_eq!(
            (s.block_ns, s.rx_convert_ns, s.rx_handoff_ns, s.rx_path_ns),
            (1_333_333, 625_000, 1_958_333, path),
            "{name}"
        );
        assert_eq!(d.latency.unwrap().work_margin_ns, 15_000_000, "{name}");
    }
}

#[test]
fn strih_snv_ships_w_42_67_ms_and_strih_pp_keeps_the_default() {
    // intercom#92 (owner 18.12.2026, "zvys"): under service load the pump ran 15-32 ms late in 90 %
    // of the seconds that lost blocks; W 4096 samples holds those. strih-pp keeps dlink's default.
    let shipped = |toml: &str| {
        let d = Matrix::from_toml(toml).unwrap().dlink.unwrap();
        let c = d.link_config(48_000);
        (d.work_margin_ms, c.split().unwrap().margin)
    };
    assert_eq!(shipped(SNV), (Some(42.67), 4096), "strih-snv");
    assert_eq!(shipped(PP), (None, 1440), "strih-pp");
}

#[test]
fn w_42_67_ms_is_exactly_4096_samples_and_moves_nothing_else() {
    let m = snv_with("work_margin_ms = 42.67").unwrap();
    let (d, id) = m.dlink_participant().unwrap();
    let c = d.link_config(48_000);
    // Only W differs from the config without the key.
    let unset = Matrix::from_toml(&snv_unset()).unwrap().dlink.unwrap();
    assert_eq!(c, before_the_key(&unset).work_margin_ns(42_670_000));
    assert_eq!(c.split().unwrap().margin, 4096);
    assert_eq!(c.device().unwrap().work_margin, 4096);
    let mut want = unset.link_config(48_000).split().unwrap();
    let got = c.split().unwrap();
    // An RX-only device has no TX path: its two TX figures only carry W.
    let more_w = got.work_margin_ns - want.work_margin_ns;
    want.margin = 4096;
    want.work_margin_ns = 42_666_666;
    want.tx_handoff_ns += more_w;
    want.tx_path_ns += more_w;
    assert_eq!(got, want, "P, the RX path and the lead stay");
    // The W actually used (whole samples, not the key's 42.67) on the field `/api/state` had before.
    let mut stats = vec![RuntimeStats::default(); m.participants.len()];
    stats[id].dlink = Some(Default::default());
    let with = serde_json::to_value(HubState::snapshot(&m, "test", &stats)).unwrap();
    let latency = &with["participants"][id]["dlink"]["latency"];
    assert_eq!(latency["work_margin_ns"], 42_666_666);
    // The key adds no field anywhere: the same snapshot but for that one number.
    let m0 = Matrix::from_toml(&snv_unset()).unwrap();
    let mut without = serde_json::to_value(HubState::snapshot(&m0, "test", &stats)).unwrap();
    without["participants"][id]["dlink"]["latency"]["work_margin_ns"] = 42_666_666.into();
    assert_eq!(with, without);
}

#[test]
fn dlink_s_rounding_decides_the_samples_around_4096_and_at_the_least_margin() {
    // Samples at 96 kHz, rounded to the nearest: 4095.5 up to (not with) 4096.5 is 4096.
    for (ms, samples) in [
        ("42.661458", 4095),
        ("42.661459", 4096),
        ("42.666666", 4096),
        ("42.666667", 4096),
        ("42.67", 4096),
        ("42.671874", 4096),
        ("1.994792", 192),
        ("2.0", 192),
        ("15.0", 1440),
    ] {
        let m = snv_with(&format!("work_margin_ms = {ms}")).expect(ms);
        let s = m.dlink.unwrap().split(48_000).unwrap();
        assert_eq!(s.margin, samples, "{ms} ms");
    }
    // At each edge (a half sample rounds away from W's range: 4096.5 up, 191.49 down) dlink
    // refuses, in its own words.
    for (ms, samples) in [("42.671875", 4097), ("1.994791", 191)] {
        let e = refusal(ms);
        assert!(
            e.contains(&format!("is {samples} samples at 96000 Hz; 192 to 4096")),
            "{ms}: {e}"
        );
    }
}

#[test]
fn an_invalid_margin_fails_the_load() {
    // Out of dlink's limits: dlink's own error, not a copy of its limits in the hub.
    for bad in ["0.5", "1.9", "43", "100", "1000"] {
        let e = refusal(bad);
        assert!(e.starts_with("dlink: work_margin_ns: "), "{bad}: {e}");
        assert!(e.contains("192 to 4096"), "{bad}: {e}");
    }
    // No ns value at all: the format check the hub's other ms terms have.
    for bad in [
        "0",
        "0.0",
        "-1.5",
        "0.0000009",
        "1001",
        "nan",
        "inf",
        "-inf",
    ] {
        let e = refusal(bad);
        assert!(
            e.contains("work_margin_ms: ms from 0.000001 to 1000"),
            "{bad}: {e}"
        );
    }
    assert!(refusal("\"42.67\"").contains("work_margin_ms"));
}

#[test]
fn an_unknown_key_is_still_refused() {
    for key in ["work_margin", "work_margin_ns", "work_margn_ms"] {
        let e = format!("{:#}", snv_with(&format!("{key} = 15.0")).unwrap_err());
        assert!(e.contains(&format!("unknown field `{key}`")), "{key}: {e}");
    }
}

#[test]
fn the_start_log_shows_the_configured_key_and_the_split() {
    // main is not unit-testable: pin that its one start line carries both (`latency` is the split,
    // whose `work_margin_ns` is the W used).
    let main = include_str!("../../src/main.rs");
    let end = main
        .find("\"dlink: the hub's Dante device enabled\"")
        .expect("the start line");
    let start = main[..end].rfind("tracing::info!(").expect("its macro");
    let line = &main[start..end];
    assert!(
        line.contains("work_margin_ms = ?d.work_margin_ms"),
        "{line}"
    );
    assert!(line.contains("latency = ?d.latency"), "{line}");
}

#[test]
fn the_clock_back_limit_follows_w_in_dstack_s_own_schedule() {
    // dstack::stream::Blocks::next (v0.6.215): a block due more than W + B ahead of media now is
    // the clock gone back, and the schedule starts again. Real schedule, the device's own Timing;
    // the PTP clock's re-anchor path around it is not run here.
    use dstack::stream::{Blocks, Cause, Due, Timing};
    for (w, margin, limit_us) in [(None, 1440, 16_333), (Some(42.67), 4096, 44_000)] {
        let lines = w.map_or(String::new(), |ms| format!("work_margin_ms = {ms}"));
        let device = snv_with(&lines)
            .unwrap()
            .dlink
            .unwrap()
            .link_config(48_000)
            .device()
            .unwrap();
        let timing = Timing::of(&device);
        assert_eq!((timing.margin, timing.block), (margin, 128));
        let fresh = Blocks::bootstrap(1_000_000_000, timing);
        let due = fresh.due();
        let mut b = fresh;
        let wait = due - margin - 128;
        assert_eq!(b.next(wait), Due::Wait { until: due }, "{w:?}");
        let mut b = fresh;
        assert_eq!(
            b.next(wait - 1),
            Due::Rebootstrap {
                skipped: 0,
                cause: Cause::ClockBack
            },
            "{w:?}"
        );
        // W + B in time: the largest wait a schedule may hold (a clock step back of W + 1 to W + B
        // samples restarts it, by where the step falls in the block).
        let limit = dstack::media::tx::ns_of(due - wait, 96_000) / 1_000;
        assert_eq!(limit, limit_us, "{w:?}");
    }
}
