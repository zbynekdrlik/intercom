//! intercom#56: the log-only measurement of late `dlink-rx` passes (`LatePasses`). A pure function
//! of the pass starts, so every test uses made-up times and never sleeps. It says that a pass was
//! late, never why.
//!
//! A program of its own, not a module of `it/` (intercom#104): it replaces the global allocator to
//! count allocations, and a program has only one.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::{Duration, Instant};

use intercom_hub::dlink_leg::{
    check_late_pass, LatePassReport, LatePasses, DRAIN_INTERVAL, LATE_PASS_GAP, LATE_PASS_LOG_FLOOR,
};

/// Counts this thread's heap allocations (each test runs on its own thread).
struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // `try_with`: the thread's own teardown may still allocate.
        let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// The detector and the time of its last pass.
struct Run {
    late: LatePasses,
    now: Instant,
}

impl Run {
    /// A detector that saw its first pass.
    fn new() -> Run {
        let (mut late, now) = (LatePasses::default(), Instant::now());
        assert_eq!(late.observe(now), None, "the first pass has no gap");
        Run { late, now }
    }

    /// The next pass, `gap` after the last one.
    fn pass(&mut self, gap: Duration) -> Option<LatePassReport> {
        self.now += gap;
        self.late.observe(self.now)
    }

    /// Normal 1 ms passes for `d`; what they reported.
    fn normal(&mut self, d: Duration) -> Vec<(Instant, LatePassReport)> {
        (0..d.as_millis())
            .filter_map(|_| self.pass(DRAIN_INTERVAL).map(|r| (self.now, r)))
            .collect()
    }
}

fn report(late_wakes: u64, max_gap: Duration, total: u64) -> Option<LatePassReport> {
    Some(LatePassReport {
        late_wakes,
        max_gap,
        total,
    })
}

#[test]
fn the_threshold_is_10_ms_and_the_log_floor_10_s() {
    assert_eq!(LATE_PASS_GAP, ms(10));
    assert_eq!(LATE_PASS_LOG_FLOOR, Duration::from_secs(10));
}

#[test]
fn a_gap_below_the_threshold_is_not_late_and_one_at_or_above_it_is() {
    let ns = Duration::from_nanos(1);
    assert_eq!(Run::new().pass(LATE_PASS_GAP - ns), None);
    assert_eq!(Run::new().pass(LATE_PASS_GAP), report(1, ms(10), 1));
    assert_eq!(Run::new().pass(ms(46)), report(1, ms(46), 1));
    // A pass at the same time as the last one (the clock did not move) is no gap.
    assert_eq!(Run::new().pass(Duration::ZERO), None);
}

#[test]
fn normal_1_ms_passes_report_nothing() {
    let mut run = Run::new();
    assert_eq!(run.normal(Duration::from_secs(60)), vec![]);
}

#[test]
fn several_late_passes_in_one_interval_are_one_report_with_their_maximum() {
    let mut run = Run::new();
    // The first one reports at once.
    assert_eq!(run.pass(ms(12)), report(1, ms(12), 1));
    let first = run.now;
    // Three more within the next 10 s: no line.
    assert_eq!(run.normal(ms(100)), vec![]);
    assert_eq!(run.pass(ms(20)), None);
    assert_eq!(run.pass(ms(46)), None, "two late passes in a row");
    assert_eq!(run.normal(ms(500)), vec![]);
    assert_eq!(run.pass(ms(11)), None);
    // They are written, once, at the first pass 10 s after the last line, late or not: a late pass
    // is never held back until another one comes.
    let reports = run.normal(Duration::from_secs(30));
    assert_eq!(
        reports,
        vec![(
            first + LATE_PASS_LOG_FLOOR,
            report(3, ms(46), 4).expect("a report")
        )]
    );
    // Reported once: the next late pass starts its own count and maximum, the total goes on.
    assert_eq!(run.pass(ms(13)), report(1, ms(13), 5));
}

#[test]
fn a_late_pass_just_inside_the_floor_waits_for_it() {
    let mut run = Run::new();
    assert_eq!(run.pass(ms(15)), report(1, ms(15), 1));
    assert_eq!(run.pass(ms(30)), None);
    // 1 ns before the floor: still nothing.
    let rest = LATE_PASS_LOG_FLOOR - ms(30) - Duration::from_nanos(1);
    assert_eq!(run.pass(rest), None, "a late pass inside the floor waits");
    assert_eq!(run.pass(Duration::from_nanos(1)), report(2, rest, 3));
}

#[test]
fn constant_late_passes_give_at_most_one_report_per_10_s_and_lose_none() {
    let mut run = Run::new();
    let mut reports: Vec<(Instant, LatePassReport)> = Vec::new();
    for _ in 0..4_000 {
        if let Some(r) = run.pass(ms(25)) {
            reports.push((run.now, r));
        }
    }
    // 100 s of passes 25 ms apart: one at the start, then one each 10 s.
    assert_eq!(reports.len(), 10, "{reports:?}");
    for pair in reports.windows(2) {
        assert!(pair[1].0 - pair[0].0 >= LATE_PASS_LOG_FLOOR);
    }
    let counted: u64 = reports.iter().map(|(_, r)| r.late_wakes).sum();
    assert_eq!(counted, reports.last().unwrap().1.total, "none lost");
    assert!(reports.iter().all(|(_, r)| r.max_gap == ms(25)));
}

#[test]
fn a_pass_that_writes_no_line_allocates_nothing() {
    let mut run = Run::new();
    // The first late pass may write its line; the rest of the 10 s may not.
    assert!(run.pass(ms(40)).is_some());
    let (late, mut now) = (&mut run.late, run.now);
    let before = ALLOCATIONS.with(Cell::get);
    for i in 0..5_000u64 {
        // A late pass every 100: counted, no line (5000 ms + 50 x 19 ms is inside the 10 s).
        now += if i % 100 == 0 { ms(20) } else { DRAIN_INTERVAL };
        check_late_pass(late, now, "foh_dante");
    }
    let after = ALLOCATIONS.with(Cell::get);
    assert_eq!(after - before, 0, "heap allocations in 5000 passes");
    // The counter counts (the test's own control).
    let v = std::hint::black_box(vec![0u8; 64]);
    assert!(ALLOCATIONS.with(Cell::get) > after, "{}", v.len());
}

// --- what the line says --------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Journal(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Journal {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_line_is_one_warning_with_the_counts_and_no_cause() {
    let journal = Journal::default();
    let writer = journal.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let (mut late, mut now) = (LatePasses::default(), Instant::now());
        for gap in [
            Duration::ZERO,
            DRAIN_INTERVAL,
            Duration::from_micros(25_340),
        ] {
            now += gap;
            check_late_pass(&mut late, now, "foh_dante");
        }
    });
    let text = String::from_utf8(journal.0.lock().unwrap().clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    for part in [
        " WARN ",
        "dlink: dlink-rx passes were late",
        "participant=foh_dante",
        "late_wakes=1",
        "max_gap_ms=25.34 ",
        "total=1",
    ] {
        assert!(text.contains(part), "'{part}' is missing: {text}");
    }
    let lower = text.to_lowercase();
    for cause in ["preempt", "cpu", "starv", "sched", "because"] {
        assert!(!lower.contains(cause), "the line names a cause: {text}");
    }
}

#[test]
fn dlink_rx_takes_the_pass_start_before_its_drain_and_logs_after_it() {
    // The thread is not unit-testable: pin the order in its loop, so the line never holds back a
    // late pass's blocks and the gap is still measured from the pass's start.
    let src = include_str!("../src/dlink_leg.rs");
    let at = |needle: &str| {
        assert_eq!(src.matches(needle).count(), 1, "{needle}");
        src.find(needle).unwrap()
    };
    let start = at("let pass_start = Instant::now();");
    let drain = at("let n = drain_blocks(&ring, block, &name, pid, &jitter);");
    let check = at("check_late_pass(&mut late, pass_start, &name);");
    assert!(start < drain && drain < check);
}
