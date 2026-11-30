//! intercom#56: what strih-snv's Dante leg does after a late pump with W = 1440 (the key unset) and
//! W = 4096, in simulated time. `support/dlink_sim.rs` says which parts are real and which are
//! modelled. The result is the model's, not strih-snv's, and W = 4096 is not a fix.
//!
//! `INTERCOM_56_MATRIX=<file.csv>` also runs every case (6 pump delays, 5 `dlink-rx` delays, 8
//! timing offsets, 120 s each; build with `--release`) and writes one row per run.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

#[path = "support/dlink_sim.rs"]
mod dlink_sim;
use dlink_sim::{run, Case, Outcome, AFTER_S, MS, SECOND};

/// W = 4096 samples at 96 kHz.
const W_4096: Option<f64> = Some(42.67);
/// The holds' timing offsets: eight different places in a device block and in a hub block.
const OFFSETS: [u64; 8] = [0, 1, 2, 3, 4, 5, 6, 7];
const OFFSET_STEP_NS: u64 = 733_000;

fn case(w: Option<f64>, pump_ms: u64, rx_ms: u64, offset: u64) -> Case {
    Case {
        work_margin_ms: w,
        pump_ns: pump_ms * MS,
        rx_ns: rx_ms * MS,
        offset_ns: offset * OFFSET_STEP_NS,
        ..Case::default()
    }
}

/// Runs the cases on up to 8 threads; the outcomes in the cases' order.
fn run_all(cases: &[Case]) -> Vec<Outcome> {
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<(usize, Outcome)>> = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(case) = cases.get(i) else { return };
                let outcome = run(case);
                done.lock().unwrap().push((i, outcome));
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, o)| o).collect()
}

/// Every case of the matrix, then the dearer blocks (400 and 800 us) with `dlink-rx` not held.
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

/// The latency of the 3rd second after the holds start, ms.
fn after_2s(o: &Outcome) -> f64 {
    o.latency_after
        .iter()
        .find(|(s, _)| *s == 2)
        .expect("2 s")
        .1
}

// What the model gives, pinned as a regression (the full matrix: `INTERCOM_56_MATRIX`). It is the
// model's result, not strih-snv's.
#[test]
fn the_model_s_late_pump_results_stay_as_measured() {
    let cases = [
        case(None, 20, 0, 0),
        case(W_4096, 20, 0, 0),
        case(None, 40, 0, 0),
        case(W_4096, 40, 0, 0),
        case(None, 46, 0, 0),
        case(W_4096, 46, 0, 0),
        case(None, 40, 100, 0),
        case(W_4096, 40, 100, 0),
    ];
    let o = run_all(&cases);
    for x in &o {
        assert!((x.latency_before - 52.62).abs() < 0.05, "{x:?}");
        assert_eq!((x.repeated, x.overruns, x.resyncs), (0, 0, 0), "{x:?}");
    }
    // 20 ms: W 1440 skips 15 device blocks and 20 ms of audio is never played, without a silence;
    // the leg's latency drops by those 20 ms. W 4096 loses nothing and keeps its latency.
    assert_eq!((o[0].missed_blocks, o[0].restarts), (15, 1));
    assert_eq!(
        (o[0].silent, o[0].never_played, o[0].underruns),
        (0, 960, 0)
    );
    assert!((after_2s(&o[0]) - 32.63).abs() < 0.05, "{:?}", o[0]);
    assert_eq!(
        (o[1].missed_blocks, o[1].silent, o[1].never_played),
        (0, 0, 0)
    );
    assert_eq!(
        (o[1].disturbed, o[1].discontinuities, o[1].underruns),
        (0, 0, 0)
    );
    assert!((after_2s(&o[1]) - 52.63).abs() < 0.05, "{:?}", o[1]);
    // 40 ms: W 1440 skips 30 blocks, 40 ms never played and 42.7 ms of silence. W 4096 skips none,
    // yet the leg runs dry once (one silent block here) and its latency stays 5.3 ms higher.
    assert_eq!(
        (o[2].missed_blocks, o[2].silent, o[2].never_played),
        (30, 2048, 1920)
    );
    assert_eq!(o[2].underruns, 1);
    assert_eq!(
        (o[3].missed_blocks, o[3].silent, o[3].underruns),
        (0, 256, 1)
    );
    assert!((after_2s(&o[3]) - 57.96).abs() < 0.05, "{:?}", o[3]);
    // 46 ms is past W 4096 too: the same loss either way, no gain.
    assert_eq!((o[4].missed_blocks, o[4].silent), (34, 2304));
    let same = |x: &Outcome| (x.missed_blocks, x.silent, x.never_played, x.ring_dropped);
    assert_eq!(same(&o[4]), same(&o[5]));
    // The pump 40 ms late and dlink-rx 100 ms: W 4096 overflows the hub's 4096-frame ring, which
    // W 1440 does not, and plays no less.
    assert_eq!((o[6].ring_dropped, o[6].ring_max), (0, 3136));
    assert!(o[7].ring_dropped > 0, "{:?}", o[7]);
    assert_eq!(o[7].ring_max, 4096);
    assert!(o[7].silent >= o[6].silent && o[7].never_played >= o[6].never_played);
}

#[test]
fn the_whole_matrix_on_request() {
    if let Ok(path) = std::env::var("INTERCOM_56_MATRIX") {
        let cases = matrix();
        std::fs::write(&path, csv(&cases, &run_all(&cases))).expect("write the matrix");
    }
}
