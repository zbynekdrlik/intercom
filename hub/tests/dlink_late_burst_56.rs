//! intercom#56: what strih-snv's Dante leg does after a late pump with W = 1440 (the key unset) and
//! W = 4096, in simulated time. `support/dlink_sim.rs` says which parts are real and which are
//! modelled. The result is the model's, not strih-snv's, and W = 4096 is not a fix. The whole
//! matrix: `cargo run --release -p intercom-hub --example dlink_56_matrix -- <out.csv>`.

#[path = "support/dlink_sim.rs"]
mod dlink_sim;
use dlink_sim::{case, marked, read_back, run_all, Outcome, W_4096};

/// The latency of the 3rd second after the holds start, ms.
fn after_2s(o: &Outcome) -> f64 {
    o.latency_after
        .iter()
        .find(|(s, _)| *s == 2)
        .expect("2 s")
        .1
}

// What the model gives, pinned as a regression. It is the model's result, not strih-snv's.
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
    // 40 ms: W 1440 skips 30 blocks, 40 ms never played (+3 zero frames of dlink's converter restart
    // in place of audio) and 42.7 ms of silence. W 4096 skips none,
    // yet the leg runs dry once (one silent block here) and its latency stays 5.3 ms higher.
    assert_eq!(
        (o[2].missed_blocks, o[2].silent, o[2].never_played),
        (30, 2048, 1923)
    );
    assert_eq!(o[2].underruns, 1);
    assert_eq!(
        (o[3].missed_blocks, o[3].silent, o[3].underruns),
        (0, 256, 1)
    );
    assert_eq!(o[3].never_played, 0, "{:?}", o[3]);
    assert!((after_2s(&o[3]) - 57.96).abs() < 0.05, "{:?}", o[3]);
    // 46 ms is past W 4096 too: the same loss either way, no gain.
    assert_eq!((o[4].missed_blocks, o[4].silent), (34, 2304));
    let same = |x: &Outcome| (x.missed_blocks, x.silent, x.never_played, x.ring_dropped);
    assert_eq!(same(&o[4]), same(&o[5]));
    // The pump 40 ms late and dlink-rx 100 ms: W 4096 overflows the hub's 4096-frame ring, which
    // W 1440 does not, and loses more.
    assert_eq!((o[6].ring_dropped, o[6].ring_max), (0, 3136));
    assert!(o[7].ring_dropped > 0, "{:?}", o[7]);
    assert_eq!(o[7].ring_max, 4096);
    assert!(o[7].silent >= o[6].silent && o[7].never_played > o[6].never_played);
}

// --- the reader of the marked signal, on output with known faults ------------------------------

/// `n` frames of the marked signal from source place `from`.
fn clean(from: f64, n: usize) -> Vec<(i16, i16)> {
    (0..n).map(|i| marked(from + i as f64)).collect()
}

/// The counts the reader gives: silent, never played, repeated, disturbed, discontinuities.
fn counts(frames: &[(i16, i16)]) -> (u64, u64, u64, u64, u64) {
    let o = read_back(frames);
    (
        o.silent,
        o.never_played,
        o.repeated,
        o.disturbed,
        o.discontinuities,
    )
}

#[test]
fn the_reader_measures_known_faults() {
    let run = |parts: &[Vec<(i16, i16)>]| counts(&parts.concat());
    let zeros = |n: usize| vec![(0, 0); n];
    // Clean: nothing.
    assert_eq!(run(&[clean(0.0, 20_000)]), (0, 0, 0, 0, 0));
    // 960 source frames skipped.
    assert_eq!(
        run(&[clean(0.0, 5_000), clean(5_960.0, 5_000)]),
        (0, 960, 0, 0, 1)
    );
    // 512 zeros inserted: a silence that only delays, nothing lost.
    assert_eq!(
        run(&[clean(0.0, 5_000), zeros(512), clean(5_000.0, 5_000)]),
        (512, 0, 0, 0, 1)
    );
    // 512 zeros in place of 512 source frames.
    assert_eq!(
        run(&[clean(0.0, 5_000), zeros(512), clean(5_512.0, 5_000)]),
        (512, 512, 0, 0, 1)
    );
    // A short run of zeros (under a block) that only delays: disturbed, never counted as repeated
    // (review round 1: it used to count as sounding).
    assert_eq!(
        run(&[clean(0.0, 5_000), zeros(255), clean(5_000.0, 5_000)]),
        (0, 0, 0, 255, 1)
    );
    // 300 source frames played twice.
    assert_eq!(
        run(&[clean(0.0, 5_000), clean(4_700.0, 5_000)]),
        (0, 0, 300, 0, 1)
    );
    // 40 frames off the signal (a converter's restart) in place of 40 source frames: disturbed,
    // nothing never played; the same 40 inserted (delaying the audio): 40 repeated.
    let off = vec![(1_000, 1_000); 40];
    assert_eq!(
        run(&[clean(0.0, 5_000), off.clone(), clean(5_040.0, 5_000)]),
        (0, 0, 0, 40, 1)
    );
    assert_eq!(
        run(&[clean(0.0, 5_000), off, clean(5_000.0, 5_000)]),
        (0, 0, 40, 40, 1)
    );
    // A loss of 2 frames is under the reader's tolerance; of 3 it counts.
    assert_eq!(run(&[clean(0.0, 5_000), clean(5_002.0, 5_000)]).1, 0);
    assert_eq!(run(&[clean(0.0, 5_000), clean(5_003.0, 5_000)]).1, 3);
}

#[test]
#[should_panic(expected = "past the reader's range")]
fn the_reader_refuses_a_jump_it_cannot_tell_apart() {
    // A jump of a third of a turn (10923 frames) could be read the other way round: refused.
    read_back(&[clean(0.0, 1_000), clean(11_923.0, 1_000)].concat());
}
