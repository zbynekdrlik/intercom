//! intercom#56: every case of the late-pump simulation (`hub/tests/it/support/dlink_sim.rs`) for
//! W = 1440 (the key unset) and W = 4096, one CSV row per run: 6 pump delays (16..46 ms) x 5
//! `dlink-rx` holds (none, and the pump's delay + 0 / 20 / 40 / 60 ms) at 50 us a block, plus the
//! pump delays with 400 and 800 us blocks and `dlink-rx` not held, each at 8 timing offsets: 672 runs
//! of 120 s after the hold. The model's result, not strih-snv's.
//!
//! `cargo run --release -p intercom-hub --example dlink_56_matrix -- <out.csv>` (about 7 min on
//! dev1's 16 threads).

use std::fmt::Write as _;

#[path = "../tests/it/support/dlink_sim.rs"]
mod dlink_sim;
use dlink_sim::{case, run_all, Case, Outcome, AFTER_S, MS, OFFSETS, SECOND, W_4096};

fn matrix() -> Vec<Case> {
    let mut cases = Vec::new();
    for w in [None, W_4096] {
        for pump in [16, 20, 25, 30, 40, 46] {
            for rx in [0, pump, pump + 20, pump + 40, pump + 60] {
                cases.extend(OFFSETS.map(|o| case(w, pump, rx, o)));
            }
            for cost in [400_000, 800_000] {
                cases.extend(OFFSETS.map(|o| Case {
                    block_cost_ns: cost,
                    ..case(w, pump, 0, o)
                }));
            }
        }
    }
    for c in &mut cases {
        c.tail_ns = 120 * SECOND;
        c.detector = false;
    }
    cases
}

fn csv(cases: &[Case], outcomes: &[Outcome]) -> String {
    let mut text = String::from(
        "w,pump_ms,rx_ms,block_cost_us,offset_us,missed,restarts,silent,never_played,repeated,\
         disturbed,discontinuities,ring_dropped,ring_max,underruns,overruns,resyncs,lat_before,\
         lat_low,lat_high",
    );
    for s in AFTER_S {
        let _ = write!(text, ",lat_{s}s");
    }
    for (c, o) in cases.iter().zip(outcomes) {
        let _ = write!(
            text,
            "\n{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{:.2},{:.2},{:.2}",
            o.margin,
            c.pump_ns / MS,
            c.rx_ns / MS,
            c.block_cost_ns / 1_000,
            c.offset_ns / 1_000,
            o.missed_blocks,
            o.restarts,
            o.silent,
            o.never_played,
            o.repeated,
            o.disturbed,
            o.discontinuities,
            o.ring_dropped,
            o.ring_max,
            o.underruns,
            o.overruns,
            o.resyncs,
            o.latency_before,
            o.latency_low,
            o.latency_high,
        );
        for (_, ms) in &o.latency_after {
            let _ = write!(text, ",{ms:.2}");
        }
    }
    text.push('\n');
    text
}

fn main() -> std::io::Result<()> {
    let path = std::env::args()
        .nth(1)
        .expect("usage: dlink_56_matrix <out.csv>");
    let cases = matrix();
    std::fs::write(&path, csv(&cases, &run_all(&cases)))?;
    println!("{} runs -> {path}", cases.len());
    Ok(())
}
