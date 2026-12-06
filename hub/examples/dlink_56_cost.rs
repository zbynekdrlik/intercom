//! intercom#56: what the late `dlink-rx` pass check costs on THIS machine (a release build): a
//! normal pass (the clock read + the check), the check alone, and a pass that formats the WARN with
//! the hub's subscriber shape into a sink (the journal's own write not included). Its numbers are
//! the machine's own, never strih-snv's.
//!
//! `cargo run --release -p intercom-hub --example dlink_56_cost`

use std::time::{Duration, Instant};

use intercom_hub::dlink_leg::{check_late_pass, LatePasses};

fn main() {
    let passes = 10_000_000u32;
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
        "this machine: a normal pass {normal:?} (clock read + check), the check alone {check:?}, \
         a pass that writes the WARN {warn:?} (into a sink)"
    );
}
