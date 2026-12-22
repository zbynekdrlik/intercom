//! intercom#56: strih-snv's Dante leg in simulated time, for `dlink_late_burst_56.rs`. Nothing
//! sleeps and nothing reads the machine's clock except one time origin, so a run always gives the
//! same result.
//!
//! **Real code** (dstack / dlink v0.6.215 and this hub):
//! - `dstack::stream::Blocks` and `Timing::of` the device config of the shipped strih-snv TOML (B,
//!   P, W, the hand-off lead): which block runs, when the schedule restarts, what it skips; with
//!   `dstack::clock::to_samples` and `dstack::media::tx::ns_of`;
//! - `dlink::Rated`, the 96 -> 48 kHz converter, and its reset at a discontinuity;
//! - the hub's `RxProcessor`, `SampleRing` (`RING_FRAMES`), `drain_blocks_at` (what `drain_blocks`
//!   runs, with the simulated arrival time), `check_late_pass`, and the `JitterBuffer` that
//!   `input_buffers` gives the leg (target 2048, cap 8192, resampler, `push_at` / `pop_block_at`).
//!
//! **Modelled** (dstack paths are `crates/dstack/src/...` at v0.6.215, commit 83b6766):
//! - the pump thread's loop. Media now is read once a wake (`stream/thread.rs:94-100`) and every
//!   block due then runs at that one time, the wake loop of `stream.rs:718-745`; it sleeps to the
//!   next due time (`stream/thread.rs:108`). A bootstrap and a restart set the discontinuity
//!   (`stream.rs:709-711`, `:740-743`) that the processor gets before its next block
//!   (`stream.rs:872-873`). On time, a wake has no lateness at all. Each block costs
//!   [`Case::block_cost_ns`] and reaches the ring at its end. A held thread does nothing until its
//!   hold ends;
//! - the sockets, the drain and the RX rings: every sample that a block asks for is there. The
//!   ring read at `stream.rs:792` is modelled with a flow delay of 0 (`self.rx.delay(rx)`). The
//!   socket buffers never overflow, whatever the box grants of the 4 MiB (`media/rx.rs:149`), and
//!   the 65536-slot rings (`media/ring.rs:69`) hold far more than W. A delay inside the drain is not
//!   modelled;
//! - the `dlink-rx` loop: a pass every [`RX_PASS_NS`] (the 1 ms sleep and 60 us) that takes no time,
//!   the jitter lock always free;
//! - hub-mix: one pop exactly every 256 / 48000 s, never late, never lost;
//! - the clocks: media, the hub's and the Dante sender's run at one rate. The sender's 24-bit
//!   samples are f64.
//!
//! **The marked signal:** channel 1 / 2 carry the cosine / sine of one slow turn ([`TURN`] frames),
//! channels 3 / 4 the same. The angle of an output frame is its place in the source, so audio that
//! was never played is measured, not inferred from silence. One frame turns the angle by about six
//! i16 steps, so a place is read to a fraction of a frame.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dlink::Process;
use dstack::clock::to_samples;
use dstack::media::tx::ns_of;
use dstack::stream::{Blocks, Due, Timing};
use intercom_hub::dlink_leg::{
    check_late_pass, drain_blocks_at, DlinkConfig, LatePasses, RxProcessor, SampleRing, RING_FRAMES,
};
use intercom_hub::inputs::input_buffers;
use intercom_hub::matrix::Matrix;
use intercom_hub::vban_io::{BufferKind, JitterBuffer};

pub const SNV: &str = include_str!("../../../../intercom.strih-snv.toml");

pub const DEVICE_RATE: u32 = 96_000;
pub const HUB_RATE: u64 = 48_000;
pub const HUB_BLOCK: usize = 256;
const CHANNELS: usize = 4;
/// Media time at simulated time 0: a whole second, far from 0.
const MEDIA_0_NS: u64 = 1_000_000_000_000;
pub const MS: u64 = 1_000_000;
pub const SECOND: u64 = 1_000 * MS;
/// One `dlink-rx` pass after another.
pub const RX_PASS_NS: u64 = 1_060_000;
/// When the holds start: the leg has primed and its first rate fit is in.
pub const HOLD_AT_NS: u64 = 12 * SECOND;

/// One turn of the marked signal, hub frames (0.68 s), so a place is unambiguous within 0.34 s.
const TURN: usize = 32_768;
const AMPLITUDE: f64 = 30_000.0;
/// An output frame this far (i16 steps) off the amplitude is disturbed.
const DISTURBED: f64 = 150.0;
/// A silence is at least this many frames (one hub block); a shorter one counts as disturbed (the
/// converter's first frames after its reset).
const SILENCE: u64 = HUB_BLOCK as u64;
/// Faults this close together are one discontinuity (the resampler's and the converter's taps).
const ONE_FAULT: u64 = 128;

/// One simulated run.
#[derive(Debug, Clone, Copy)]
pub struct Case {
    /// `work_margin_ms`; `None` = the key unset (dlink's default W, 1440 samples).
    pub work_margin_ms: Option<f64>,
    /// How long the pump is held (0 = never).
    pub pump_ns: u64,
    /// How long `dlink-rx` is held, from the same moment (0 = never).
    pub rx_ns: u64,
    /// The holds start this much after [`HOLD_AT_NS`].
    pub offset_ns: u64,
    /// What one block costs the pump.
    pub block_cost_ns: u64,
    /// Simulated time after the holds start.
    pub tail_ns: u64,
    /// The late-pass check runs, as in the `dlink-rx` thread.
    pub detector: bool,
}

impl Default for Case {
    fn default() -> Self {
        Case {
            work_margin_ms: None,
            pump_ns: 0,
            rx_ns: 0,
            offset_ns: 0,
            block_cost_ns: 50_000,
            tail_ns: 5 * SECOND,
            detector: true,
        }
    }
}

/// What a run measured. Frames are hub frames (48 kHz).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Outcome {
    /// W, samples at the device's rate.
    pub margin: u64,
    /// Device blocks the pump skipped, and its schedule's restarts (the start not counted).
    pub missed_blocks: u64,
    pub restarts: u64,
    /// From the first played frame on: silence, source audio never played, source audio played
    /// twice, frames off the signal, discontinuities.
    pub silent: u64,
    pub never_played: u64,
    pub repeated: u64,
    pub disturbed: u64,
    pub discontinuities: u64,
    /// The hub's own counters.
    pub ring_dropped: u64,
    pub ring_max: usize,
    pub underruns: u64,
    pub overruns: u64,
    pub resyncs: u64,
    pub blocks_pushed: u64,
    /// The source stamp to the hub-mix pop (ms): the mean of the second before the holds; the
    /// lowest and highest from their start to 2 s after the longer hold; the mean of the second
    /// that starts this many seconds after the holds start.
    pub latency_before: f64,
    pub latency_low: f64,
    pub latency_high: f64,
    pub latency_after: Vec<(u64, f64)>,
}

/// The seconds after the holds at which the latency is read.
pub const AFTER_S: [u64; 6] = [2, 10, 30, 60, 90, 119];

/// The receive buffer strih-snv ships since intercom#92 (P 26 ms).
const SNV_BUFFER: &str = "receive_buffer_ms = 25.0\n";

/// The pump margin strih-snv ships since intercom#92 (18.12.2026); the model sets W itself.
const SNV_W: &str = "work_margin_ms = 42.67\n";

/// strih-snv's `[dlink]` table with the key set or unset, loaded by the hub's own loader. The model's
/// results were measured at the DEFAULT latency terms (P 13.04 ms, intercom#56, before intercom#92
/// raised strih-snv to P 26 ms), so the shipped receive buffer is taken out: the pinned numbers and
/// the matrix in `.claude/rules/strih-intercom-dlink.md` stay the ones measured.
pub fn snv(work_margin_ms: Option<f64>) -> (Matrix, DlinkConfig, usize) {
    let at = "network_rate = 96000\n";
    assert_eq!(SNV.matches(at).count(), 1, "one [dlink] network_rate line");
    assert_eq!(
        SNV.matches(SNV_BUFFER).count(),
        1,
        "one shipped receive_buffer_ms line"
    );
    assert_eq!(
        SNV.matches(SNV_W).count(),
        1,
        "one shipped work_margin_ms line"
    );
    let base = SNV.replace(SNV_BUFFER, "").replace(SNV_W, "");
    let text = match work_margin_ms {
        Some(ms) => base.replace(at, &format!("{at}work_margin_ms = {ms:?}\n")),
        None => base,
    };
    let m = Matrix::from_toml(&text).expect("strih-snv's TOML loads");
    let (d, id) = m.dlink_participant().expect("its Dante device");
    let d = d.clone();
    (m, d, id)
}

/// The pump: the real schedule, converter and processor in the modelled loop.
struct Pump {
    timing: Timing,
    blocks: Option<Blocks>,
    rated: dlink::Rated<RxProcessor>,
    /// Media now of the wake whose due blocks run, samples.
    wake: Option<u64>,
    /// The block that runs now and is handed over at its end.
    running: Option<u64>,
    discontinuity: bool,
    next_ns: u64,
    cost_ns: u64,
    missed: u64,
    restarts: u64,
    /// The marked signal, two turns' worth of device samples a turn: (cosine, sine).
    turn: Vec<(f64, f64)>,
    input: Vec<f64>,
}

impl Pump {
    fn step(&mut self, t: u64) {
        if let Some(start) = self.running.take() {
            self.hand_over(start);
        }
        let now = *self
            .wake
            .get_or_insert_with(|| to_samples(MEDIA_0_NS + t, DEVICE_RATE));
        let blocks = self.blocks.get_or_insert_with(|| {
            self.discontinuity = true;
            Blocks::bootstrap(now, self.timing)
        });
        loop {
            match blocks.next(now) {
                Due::Run { start, .. } => {
                    self.running = Some(start);
                    self.next_ns = t + self.cost_ns;
                    return;
                }
                Due::Wait { until } => {
                    self.wake = None;
                    self.next_ns = (ns_of(until, DEVICE_RATE) - MEDIA_0_NS).max(t + 1);
                    return;
                }
                Due::Rebootstrap { skipped, .. } => {
                    self.missed += skipped;
                    self.restarts += 1;
                    self.discontinuity = true;
                }
            }
        }
    }

    fn hand_over(&mut self, start: u64) {
        if std::mem::take(&mut self.discontinuity) {
            self.rated.discontinuity();
        }
        let frames = self.input.len() / CHANNELS;
        for (ch, samples) in self.input.chunks_exact_mut(frames).enumerate() {
            for (i, x) in samples.iter_mut().enumerate() {
                let (cos, sin) = self.turn[(start as usize + i) % self.turn.len()];
                *x = if ch % 2 == 0 { cos } else { sin };
            }
        }
        let mut block = dlink::Block::new(frames, &self.input, &mut []).at(start);
        self.rated.process(&mut block);
    }
}

/// Reads the marked signal back, frame by frame.
#[derive(Default)]
struct Reader {
    /// The last clean frame: its output index and place.
    clean: Option<(u64, f64)>,
    /// An open fault: the clean frame before it, the source frames passed and the frames that
    /// were neither silent nor missing since, the index of its last odd frame.
    fault: Option<Fault>,
    /// Frames in a row of (0, 0).
    zeros: u64,
    out: Outcome,
}

struct Fault {
    passed: f64,
    sounding: u64,
    last_odd: u64,
}

impl Reader {
    fn fault(&mut self, at: u64) -> &mut Fault {
        let f = self.fault.get_or_insert(Fault {
            passed: 0.0,
            sounding: 0,
            last_odd: at,
        });
        f.last_odd = at;
        f
    }

    /// The zeros before frame `at` end: a silence, or (a short run) disturbed frames. Either way
    /// they carry no source audio, so they never count as sounding: zeros that only delay the
    /// audio lose nothing, zeros in place of audio count that audio as never played.
    fn end_zeros(&mut self, at: u64) {
        let n = std::mem::take(&mut self.zeros);
        if n == 0 || self.clean.is_none() {
            return;
        }
        if n >= SILENCE {
            self.out.silent += n;
        } else {
            self.out.disturbed += n;
        }
        self.fault(at);
    }

    /// Output frame `at`; its place in the source (a fraction of a turn's frames) when it is clean.
    fn frame(&mut self, at: u64, x: i16, y: i16) -> Option<f64> {
        if (x, y) == (0, 0) {
            self.zeros += 1;
            return None;
        }
        self.end_zeros(at);
        let (x, y) = (f64::from(x), f64::from(y));
        if (x.hypot(y) - AMPLITUDE).abs() > DISTURBED {
            if self.clean.is_some() {
                self.out.disturbed += 1;
                self.fault(at).sounding += 1;
            }
            return None;
        }
        let turn = TURN as f64;
        let place = (y.atan2(x) / std::f64::consts::TAU * turn).rem_euclid(turn);
        if let Some((_, before)) = self.clean.replace((at, place)) {
            let step = (place - before + turn / 2.0).rem_euclid(turn) - turn / 2.0;
            // A jump past half a turn would read as one the other way: no case comes near it.
            assert!(
                step.abs() < turn / 4.0,
                "a jump of {step} frames: past the reader's range"
            );
            if self.fault.is_some() || (step - 1.0).abs() > 1.5 {
                if (step - 1.0).abs() > 1.5 {
                    self.fault(at);
                }
                let f = self.fault.as_mut().expect("open");
                f.passed += step;
                f.sounding += 1;
                if at - f.last_odd >= ONE_FAULT {
                    self.close();
                }
            }
        }
        Some(place)
    }

    /// The open fault is over: the source frames it passed against the frames that sounded.
    fn close(&mut self) {
        if let Some(f) = self.fault.take() {
            self.out.discontinuities += 1;
            let net = (f.passed - f.sounding as f64).round();
            // Two frames of reading error at most: a fault that lost 2 frames or fewer counts
            // none (the reader's tolerance per fault).
            if net > 2.0 {
                self.out.never_played += net as u64;
            } else if net < -2.0 {
                self.out.repeated += -net as u64;
            }
        }
    }
}

/// The marked signal at a place in the source (frames, any real number): channel 1 / 2 as the
/// hub outputs them.
pub fn marked(place: f64) -> (i16, i16) {
    let a = place / TURN as f64 * std::f64::consts::TAU;
    (
        (a.cos() * AMPLITUDE).round() as i16,
        (a.sin() * AMPLITUDE).round() as i16,
    )
}

/// What the reader measures in `frames` (channel 1 / 2 of the output): the fault counts only.
pub fn read_back(frames: &[(i16, i16)]) -> Outcome {
    let mut reader = Reader::default();
    for (at, &(x, y)) in frames.iter().enumerate() {
        reader.frame(at as u64, x, y);
    }
    reader.end_zeros(frames.len() as u64);
    reader.close();
    reader.out
}

/// The cases on up to 8 threads; the outcomes in the cases' order.
pub fn run_all(cases: &[Case]) -> Vec<Outcome> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done: Mutex<Vec<(usize, Outcome)>> = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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

/// W = 4096 samples at 96 kHz.
pub const W_4096: Option<f64> = Some(42.67);
/// The holds' timing offsets: eight different places in a device block and in a hub block.
pub const OFFSETS: [u64; 8] = [0, 1, 2, 3, 4, 5, 6, 7];
pub const OFFSET_STEP_NS: u64 = 733_000;

/// A case: W, the pump held `pump_ms`, `dlink-rx` held `rx_ms` (0 = not held), offset number `offset`.
pub fn case(w: Option<f64>, pump_ms: u64, rx_ms: u64, offset: u64) -> Case {
    Case {
        work_margin_ms: w,
        pump_ns: pump_ms * MS,
        rx_ns: rx_ms * MS,
        offset_ns: offset * OFFSET_STEP_NS,
        ..Case::default()
    }
}

/// Sums a latency over one window.
#[derive(Default, Clone, Copy)]
struct Mean(f64, u64);

impl Mean {
    fn add(&mut self, x: f64) {
        self.0 += x;
        self.1 += 1;
    }

    /// NaN without a clean frame.
    fn get(self) -> f64 {
        self.0 / self.1 as f64
    }
}

/// Runs one case.
pub fn run(case: &Case) -> Outcome {
    let (matrix, config, id) = snv(case.work_margin_ms);
    let device = config.link_config(48_000).device().expect("the device");
    let timing = Timing::of(&device);
    let frames = usize::try_from(device.block).unwrap();
    assert_eq!((device.sample_rate, frames), (DEVICE_RATE, 128));
    assert_eq!(config.rx.len(), CHANNELS);

    let leg = input_buffers(&matrix).swap_remove(id);
    assert_eq!(leg.kind(), BufferKind::CardCapture);
    assert_eq!(leg.network_stats().unwrap().target_frames, 2048);
    let jitter = Mutex::new(vec![leg]);
    let ring = Arc::new(SampleRing::new(RING_FRAMES, CHANNELS));
    let turn = 2 * TURN;
    let mut pump = Pump {
        timing,
        blocks: None,
        rated: dlink::Rated::new(
            RxProcessor::new(ring.clone()),
            DEVICE_RATE,
            48_000,
            frames,
            CHANNELS,
            0,
        )
        .expect("the converter"),
        wake: None,
        running: None,
        discontinuity: false,
        next_ns: 0,
        cost_ns: case.block_cost_ns,
        missed: 0,
        restarts: 0,
        turn: (0..turn)
            .map(|i| {
                let a = i as f64 / turn as f64 * std::f64::consts::TAU;
                let full = AMPLITUDE / 32_768.0;
                (a.cos() * full, a.sin() * full)
            })
            .collect(),
        input: vec![0.0; CHANNELS * frames],
    };

    let origin = Instant::now();
    let at = |t: u64| origin + Duration::from_nanos(t);
    let hold = HOLD_AT_NS + case.offset_ns;
    let held = |t: u64, len: u64| {
        if t >= hold && t < hold + len {
            hold + len
        } else {
            t
        }
    };
    let end = hold + case.tail_ns;
    let during = hold..hold + case.pump_ns.max(case.rx_ns) + 2 * SECOND;

    let mut late = LatePasses::default();
    let mut rx_next = 300_000u64;
    let mut pops = 0u64;
    let mut reader = Reader::default();
    let mut before = Mean::default();
    let mut after = [Mean::default(); AFTER_S.len()];
    let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut pushed = 0u64;
    let mut ring_max = 0usize;

    loop {
        // Each thread's next event; at one time the pump goes first, then dlink-rx, then hub-mix.
        let pump_at = held(pump.next_ns, case.pump_ns);
        let rx_at = held(rx_next, case.rx_ns);
        let pop_at = pops * HUB_BLOCK as u64 * SECOND / HUB_RATE;
        let t = pump_at.min(rx_at).min(pop_at);
        if t >= end {
            break;
        }
        if t == pump_at {
            pump.step(t);
            ring_max = ring_max.max(ring.frames_queued());
        } else if t == rx_at {
            pushed += drain_blocks_at(&ring, HUB_BLOCK, "foh_dante", 0, &jitter, || at(t));
            if case.detector {
                check_late_pass(&mut late, at(t), "foh_dante");
            }
            rx_next = t + RX_PASS_NS;
        } else {
            let block = jitter.lock().unwrap()[0].pop_block_at(HUB_BLOCK, at(t));
            for k in 0..HUB_BLOCK {
                let sample = |ch: usize| block.get(ch).map_or(0, |c| c[k]);
                let n = pops * HUB_BLOCK as u64 + k as u64;
                let Some(place) = reader.frame(n, sample(0), sample(1)) else {
                    continue;
                };
                // The place's source time is the latest one at that angle: the latency is far
                // under one turn.
                let media_0 = MEDIA_0_NS as f64 * 1e-9 * HUB_RATE as f64;
                let frames_late = (media_0 + n as f64 - place).rem_euclid(TURN as f64);
                let latency = frames_late * 1000.0 / HUB_RATE as f64;
                if t >= hold - SECOND && t < hold {
                    before.add(latency);
                }
                if during.contains(&t) && reader.fault.is_none() {
                    low = low.min(latency);
                    high = high.max(latency);
                }
                for (mean, s) in after.iter_mut().zip(AFTER_S) {
                    if t >= hold + s * SECOND && t < hold + (s + 1) * SECOND {
                        mean.add(latency);
                    }
                }
            }
            pops += 1;
        }
    }
    reader.end_zeros(pops * HUB_BLOCK as u64);
    reader.close();

    let legs = jitter.into_inner().unwrap();
    let leg: &JitterBuffer = &legs[0];
    Outcome {
        margin: device.work_margin,
        missed_blocks: pump.missed,
        restarts: pump.restarts,
        ring_dropped: ring.dropped_frames(),
        ring_max,
        underruns: leg.underruns,
        overruns: leg.overruns,
        resyncs: leg.network_stats().unwrap().resyncs,
        blocks_pushed: pushed,
        latency_before: before.get(),
        latency_low: low,
        latency_high: high,
        latency_after: AFTER_S
            .into_iter()
            .zip(after)
            .filter(|(_, m)| m.1 > 0)
            .map(|(s, m)| (s, m.get()))
            .collect(),
        ..reader.out
    }
}
