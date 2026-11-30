//! intercom#56: the late-pass detector changes no audio, shown in the simulation of
//! `support/dlink_sim.rs`: the same input and the same simulated pass times, with and without the
//! detector, give bit-identical hub output and the same counters. What this does NOT show: the one
//! clock read the detector adds to each real pass moves that pass's real time a little, and the
//! real thread's timing is not simulated. The cost on dev1 is measured on request
//! (`INTERCOM_56_COST=1`, a release build); it is dev1's number, not strih-snv's.

use std::time::{Duration, Instant};

use intercom_hub::dlink_leg::{check_late_pass, LatePasses};

#[path = "support/dlink_sim.rs"]
mod dlink_sim;
use dlink_sim::{run, Case, MS, SECOND};

#[test]
fn the_detector_changes_no_audio_and_no_counter() {
    // W unset (the shipped default) and set; dlink-rx held 30 ms past a 20 ms pump delay, so the
    // detector sees late passes and writes its line.
    for w in [None, Some(42.67)] {
        let case = Case {
            work_margin_ms: w,
            pump_ns: 20 * MS,
            rx_ns: 50 * MS,
            tail_ns: 4 * SECOND,
            keep_output: true,
            ..Case::default()
        };
        let with = run(&case);
        let without = run(&Case {
            detector: false,
            ..case
        });
        assert!(with.output.len() > 1_000_000, "{w:?}: the output was kept");
        assert!(with.output.iter().any(|&s| s != 0));
        assert_eq!(with.output, without.output, "{w:?}: bit-identical output");
        assert_eq!(with, without, "{w:?}: the same counters");
    }
}

#[test]
fn the_cost_on_dev1_on_request() {
    if std::env::var("INTERCOM_56_COST").is_err() {
        return;
    }
    let passes = 10_000_000u32;
    // A normal pass: the start time is read and checked, no line.
    let (mut late, t0) = (LatePasses::default(), Instant::now());
    let began = Instant::now();
    for _ in 0..passes {
        check_late_pass(&mut late, std::hint::black_box(Instant::now()), "foh_dante");
    }
    let normal = began.elapsed() / passes;
    // The check alone, on made-up 1 ms passes (no clock read).
    let mut late = LatePasses::default();
    let began = Instant::now();
    for i in 0..passes {
        let at = t0 + Duration::from_millis(u64::from(i));
        check_late_pass(&mut late, std::hint::black_box(at), "foh_dante");
    }
    let check = began.elapsed() / passes;
    // A pass that writes the WARN, formatted by the hub's subscriber shape into a sink (the
    // journal's own cost not included).
    let subscriber = tracing_subscriber::fmt()
        .with_writer(std::io::sink)
        .finish();
    let lines = 100_000u32;
    let warn = tracing::subscriber::with_default(subscriber, || {
        let began = Instant::now();
        for i in 0..lines {
            // A new detector each time: its first late pass always writes.
            let mut late = LatePasses::default();
            check_late_pass(&mut late, t0, "foh_dante");
            let at = t0 + Duration::from_millis(20 + u64::from(i % 7));
            check_late_pass(&mut late, std::hint::black_box(at), "foh_dante");
        }
        began.elapsed() / lines
    });
    println!(
        "dev1 (not strih-snv): a normal pass {normal:?} (clock read + check), the check alone \
         {check:?}, a pass that writes the WARN {warn:?} (into a sink)"
    );
}
