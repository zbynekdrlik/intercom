//! The audio thread: it owns the headset card, the VBAN port and the sending sockets, and opens
//! both PCMs itself. Ported from camera-box `src/intercom.rs` (MIT, dev `d15f3275e5`).
//!
//! **Who holds what.** A run binds UDP 6980 first and only then opens the card. When either is
//! refused, the run ends and holds neither: [`run`] waits [`RETRY`] with everything closed. A stop
//! closes playback, capture and then the port.
//!
//! **Mute.** The mic is muted whenever the card was opened, a run ended or playback was re-opened.

use std::net::SocketAddrV4;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use intercom_audio::pi_mutex::PiMutex;

use crate::audio_sched;
use crate::card::{self, Capture, Card, Playback, PERIODS_PER_BLOCK, PERIOD_FRAMES, RING_FRAMES};
use crate::config::Config;
use crate::hub::HubLink;
use crate::lead::{LeadPlan, OutputResampler, PlaybackLead};
use crate::levels::peak;
use crate::mute::Mute;
use crate::playback_stall::{
    PlaybackObservation, PlaybackStallDetector, PlaybackVerdict, ReopenBudget, StallReason,
    REOPEN_BUDGET_MAX, REOPEN_BUDGET_WINDOW_NS,
};
use crate::receiver::ReturnSocket;
use crate::return_queue::BLOCK_FRAMES;
use crate::sender::{lock, MicSender};
use crate::voice::Voice;
use crate::wire::SAMPLE_RATE;

/// How long a failed run waits, holding neither the card nor the port.
pub const RETRY: Duration = Duration::from_secs(2);

/// The playback buffer counts as full from here: 768 of its 1024 frames.
const FULL_RING_FRAMES: i64 = (RING_FRAMES - BLOCK_FRAMES) as i64;
/// One check of whether the card takes what is written.
const CHECK_WINDOW: Duration = Duration::from_secs(1);
/// Reads in a row without samples that end the run: 500 blocks (2.7 s), counted in periods.
const MAX_EMPTY_READS: u32 = 500 * PERIODS_PER_BLOCK as u32;
/// A run without any captured sample for this long ends too.
const CAPTURE_WATCH: Duration = Duration::from_secs(10);

/// Whether the service holds the card and the port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    /// It holds neither.
    Waiting,
    /// It holds both.
    Running,
}

/// What the audio thread tells the status. Everything counts since the process started.
#[derive(Default)]
pub struct AudioStats {
    pub captured_frames: AtomicU64,
    /// Frames the card took from its buffer, as far as they were measured.
    pub played_frames: AtomicU64,
    /// How long that was measured.
    pub played_ns: AtomicU64,
    pub written_frames: AtomicU64,
    pub capture_overruns: AtomicU64,
    pub playback_underruns: AtomicU64,
    pub reopens: AtomicU64,
    pub reopens_refused: AtomicU64,
    /// Writes the card took only part of (the rest is written right after).
    pub short_writes: AtomicU64,
    /// Silence [`PlaybackLead`] put in front of a block: the playback was not playing.
    pub lead_primes: AtomicU64,
    /// The output resampler's ratio off 1, in tenths of a ppm.
    pub lead_rate_ppm_tenths: AtomicI64,
    /// The highest sample written since the status last took it.
    pub output_peak: AtomicU32,
    /// `snd_pcm_delay` at the last check, plus one. 0 = not measured.
    pub playback_queue_plus_one: AtomicU64,
}

fn add(counter: &AtomicU64, n: u64) {
    counter.fetch_add(n, Ordering::Relaxed);
}

/// What the threads share.
pub struct Shared {
    pub hub: Arc<PiMutex<HubLink>>,
    pub mute: Arc<Mute>,
    pub stop: Arc<AtomicBool>,
    pub audio: AudioStats,
    /// The `audio` thread's real scheduling class (`SCHED_FIFO 10` / `SCHED_OTHER`), set once when
    /// it starts ([`audio_sched::enter_realtime`]).
    pub audio_sched: OnceLock<String>,
    run: Mutex<(RunState, Option<String>)>,
}

impl Shared {
    pub fn new(hub: HubLink) -> Self {
        Shared {
            hub: Arc::new(PiMutex::new(hub)),
            mute: Arc::default(),
            stop: Arc::default(),
            audio: AudioStats::default(),
            audio_sched: OnceLock::new(),
            run: Mutex::new((RunState::Waiting, None)),
        }
    }

    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// The state and why the last run ended or could not start.
    pub fn run_state(&self) -> (RunState, Option<String>) {
        let run = self.run.lock();
        run.unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// As if the card and the port were held (the status tests).
    #[doc(hidden)]
    pub fn set_running_for_tests(&self) {
        self.set_run(RunState::Running, None);
    }

    fn set_run(&self, state: RunState, error: Option<String>) {
        *self.run.lock().unwrap_or_else(PoisonError::into_inner) = (state, error);
    }
}

/// The UDP addresses. Only tests use other ones than the VBAN port.
#[derive(Debug, Clone, Copy)]
pub struct Ports {
    pub listen: SocketAddrV4,
    pub hub_port: u16,
}

/// The audio thread: one run after the other until the stop. It first asks for its real-time
/// class (one warning when refused, never fatal).
pub fn run<C: Card>(shared: &Shared, config: &Config, ports: Ports, card: &C) {
    let _ = shared.audio_sched.set(audio_sched::enter_realtime());
    let mut heal = Heal::new();
    let mut logged = None;
    while !shared.stopping() {
        // Everything the run opened is closed again when this returns.
        let Err(error) = run_once(shared, config, ports, card, &mut heal) else {
            break;
        };
        if logged.as_ref() != Some(&error) {
            tracing::error!("audio: {error}; trying again every {RETRY:?}, holding nothing");
        }
        shared.set_run(RunState::Waiting, Some(error.clone()));
        logged = Some(error);
        let until = Instant::now() + RETRY;
        while !shared.stopping() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    shared.set_run(RunState::Waiting, Some("stopped".to_string()));
}

/// One run. `Ok` = the stop. What it opened closes in reverse order: playback, capture, the port.
fn run_once<C: Card>(
    shared: &Shared,
    config: &Config,
    ports: Ports,
    card: &C,
    heal: &mut Heal,
) -> Result<(), String> {
    let socket = ReturnSocket::bind(ports.listen)?;
    let capture = card
        .open_capture()
        .map_err(|e| format!("cannot open the capture: {}", e.text))?;
    let playback = card
        .open_playback()
        .map_err(|e| format!("cannot open the playback: {}", e.text))?;
    shared
        .mute
        .fault("audio_restart", "muted since the card was opened");
    lock(&shared.hub).start_run();
    let receiver = socket
        .start(Arc::clone(&shared.hub), Arc::clone(&shared.mute))
        .map_err(|e| format!("cannot start receiving: {e}"))?;
    shared.set_run(RunState::Running, None);
    tracing::info!("audio: running, UDP {} and the card are open", ports.listen);

    let mut run = Run {
        shared,
        card,
        voice: Voice::new(config),
        sender: MicSender::new(ports.hub_port),
        stall: stall_detector(&playback),
        heal,
        window: Window::start(shared),
        lead: PlaybackLead::new(config.playback_lead_frames),
        output: OutputResampler::new(config.playback_lead_frames),
    };
    let result = run.play(capture, playback, || receiver.is_running());
    if let Err(error) = &result {
        shared.mute.fault("card_error", &format!("audio: {error}"));
    }
    drop(receiver);
    result
}

fn stall_detector(playback: &impl Playback) -> PlaybackStallDetector {
    PlaybackStallDetector::new(SAMPLE_RATE, FULL_RING_FRAMES, playback.identity())
}

struct Run<'a, C: Card> {
    shared: &'a Shared,
    card: &'a C,
    voice: Voice,
    sender: MicSender,
    stall: PlaybackStallDetector,
    heal: &'a mut Heal,
    window: Window,
    lead: PlaybackLead,
    /// The mixed blocks onto the card's clock, at the lead's ratio.
    output: OutputResampler,
}

/// What one stall check compares.
struct Window {
    start: Instant,
    written: u64,
    received: u64,
}

impl Window {
    fn start(shared: &Shared) -> Self {
        Window {
            start: Instant::now(),
            written: 0,
            received: lock(&shared.hub).received_total(),
        }
    }
}

impl<C: Card> Run<'_, C> {
    /// Both streams close when this returns: playback first, then capture.
    ///
    /// One network block ([`BLOCK_FRAMES`]: the return queue's block, two mic packets) is read and
    /// written in [`PERIODS_PER_BLOCK`] card periods (intercom#55: the sidetone). Each period's
    /// sidetone reaches the headset with that period's write; the mic packets leave once the
    /// whole block is read, and the return block is taken from the hub once, at its first period.
    fn play(
        &mut self,
        mut capture: C::Capture,
        mut playback: C::Playback,
        receiving: impl Fn() -> bool,
    ) -> Result<(), String> {
        let mut captured = [0i16; BLOCK_FRAMES];
        let mut out = [0i16; PERIOD_FRAMES * 2];
        let mut empty_reads = 0;
        let mut last_captured = Instant::now();
        while !self.shared.stopping() {
            if !receiving() {
                return Err("the receiver ended".to_string());
            }
            // The frames of this block read so far, and its return audio.
            let mut filled = 0;
            let mut returns = None;
            for period in 0..PERIODS_PER_BLOCK {
                let buffer = &mut captured[filled..filled + PERIOD_FRAMES];
                let frames = self.capture(&mut capture, buffer)?;
                if frames > 0 {
                    empty_reads = 0;
                    last_captured = Instant::now();
                } else {
                    empty_reads += 1;
                    if empty_reads > MAX_EMPTY_READS || last_captured.elapsed() >= CAPTURE_WATCH {
                        return Err("the capture gives no samples".to_string());
                    }
                }
                // The stop may have come while the read waited: nothing more is sent.
                if self.shared.stopping() {
                    return Ok(());
                }
                let muted = self.shared.mute.is_muted();
                if frames > 0 && !muted {
                    self.voice.sidetone(&captured[filled..filled + frames]);
                }
                filled += frames;
                if period + 1 == PERIODS_PER_BLOCK && filled > 0 && !muted {
                    for mic in self.voice.mic(&captured[..filled]) {
                        self.sender.send(&self.shared.hub, &mic, Instant::now());
                    }
                }
                let returns = returns
                    .get_or_insert_with(|| lock(&self.shared.hub).play_block(Instant::now()));
                let samples = period * PERIOD_FRAMES * 2..(period + 1) * PERIOD_FRAMES * 2;
                self.voice.headset(&returns[samples], muted, &mut out);
                playback = self.play_period(playback, &out)?;
            }
        }
        Ok(())
    }

    /// Read one period. 0 frames = nothing this time, and the stream still works.
    fn capture(&self, capture: &mut C::Capture, buffer: &mut [i16]) -> Result<usize, String> {
        match capture.read(buffer) {
            Ok(frames) => {
                add(&self.shared.audio.captured_frames, frames as u64);
                Ok(frames)
            }
            Err(e) => {
                if e.errno == libc::EPIPE {
                    add(&self.shared.audio.capture_overruns, 1);
                }
                if !capture.recover(e.errno) {
                    return Err(format!("capture error: {}", e.text));
                }
                // The capture paces this loop, so the loop lost time against the hub.
                lock(&self.shared.hub).restart_queue();
                Ok(0)
            }
        }
    }

    /// Write one period, and check once a second that the card takes what is written.
    fn play_period(
        &mut self,
        mut playback: C::Playback,
        block: &[i16],
    ) -> Result<C::Playback, String> {
        let audio = &self.shared.audio;
        let mut reopen = None;
        let mut write_failed = false;
        let plan = self.lead.plan(playback.delay());
        if matches!(plan, LeadPlan::Prime(_)) {
            add(&audio.lead_primes, 1);
        }
        let tenths = (self.lead.rate_ppm() * 10.0).round() as i64;
        audio.lead_rate_ppm_tenths.store(tenths, Ordering::Relaxed);
        let frames = self.output.frames(block, plan, self.lead.ratio());
        audio
            .output_peak
            .fetch_max(peak(block).into(), Ordering::Relaxed);
        let (written, result) = card::write_all(&mut playback, frames);
        self.window.written += written;
        add(&audio.written_frames, written);
        add(&audio.short_writes, u64::from(result.short_writes));
        match result.error {
            None => {}
            Some(e) => {
                if e.errno == libc::EPIPE {
                    add(&audio.playback_underruns, 1);
                }
                if !playback.recover(e.errno) {
                    write_failed = true;
                    reopen = Some(format!("write error: {}", e.text));
                }
            }
        }
        let elapsed = self.window.start.elapsed();
        if reopen.is_none() && elapsed >= CHECK_WINDOW {
            reopen = self.check(&playback, elapsed);
            self.window = Window::start(self.shared);
        }
        let Some(reason) = reopen else {
            return Ok(playback);
        };
        if !self.heal.allow(&reason) {
            add(&audio.reopens_refused, 1);
            if write_failed {
                return Err(format!("playback: {reason} (its re-opens are used up)"));
            }
            return Ok(playback);
        }
        add(&audio.reopens, 1);
        // The card allows one playback stream: the old one closes before the new one opens.
        drop(playback);
        self.shared.mute.fault(
            "playback_reopened",
            &format!("the playback was opened again: {reason}"),
        );
        let fresh = self
            .card
            .open_playback()
            .map_err(|e| format!("cannot open the playback again: {}", e.text))?;
        self.stall = stall_detector(&fresh);
        self.window = Window::start(self.shared);
        self.lead.restart();
        Ok(fresh)
    }

    /// Why the playback has to be opened again, if it has to.
    fn check(&mut self, playback: &C::Playback, elapsed: Duration) -> Option<String> {
        let audio = &self.shared.audio;
        let delay_frames = playback.delay();
        let queue = delay_frames.and_then(|d| u64::try_from(d).ok());
        audio
            .playback_queue_plus_one
            .store(queue.map_or(0, |d| d + 1), Ordering::Relaxed);
        let received = lock(&self.shared.hub).received_total();
        let observation = PlaybackObservation {
            elapsed_ns: elapsed.as_nanos() as u64,
            frames_written: self.window.written,
            delay_frames,
            packets_received: received.saturating_sub(self.window.received),
            identity: self.card.present(),
        };
        match self.stall.observe(&observation) {
            PlaybackVerdict::Ok { consumed } => {
                if let Some(consumed) = consumed {
                    add(&audio.played_frames, consumed);
                    add(&audio.played_ns, observation.elapsed_ns);
                }
                None
            }
            PlaybackVerdict::Reopen(reason) => Some(reason_text(&reason)),
        }
    }
}

fn reason_text(reason: &StallReason) -> String {
    match reason {
        StallReason::NotConsuming { consumed, expected } => format!(
            "the card took {consumed} of {expected} frames with a full buffer while return audio arrives"
        ),
        StallReason::CardReenumerated { opened, now } => format!(
            "the card was re-enumerated (card{} usbbus {} -> card{} usbbus {})",
            opened.card, opened.usbbus, now.card, now.usbbus
        ),
        StallReason::CardGone => "the card is gone".to_string(),
    }
}

/// How often playback may be opened again. It survives the runs.
struct Heal {
    budget: ReopenBudget,
    epoch: Instant,
    refused: u64,
}

impl Heal {
    fn new() -> Self {
        Heal {
            budget: ReopenBudget::new(REOPEN_BUDGET_MAX, REOPEN_BUDGET_WINDOW_NS),
            epoch: Instant::now(),
            refused: 0,
        }
    }

    fn allow(&mut self, reason: &str) -> bool {
        if self
            .budget
            .try_spend(self.epoch.elapsed().as_nanos() as u64)
        {
            tracing::warn!(
                "playback: opening it again ({reason}), {} refused before",
                std::mem::take(&mut self.refused)
            );
            return true;
        }
        if self.refused == 0 {
            tracing::warn!(
                "playback: {REOPEN_BUDGET_MAX} re-opens in a minute are used up ({reason})"
            );
        }
        self.refused += 1;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::CardError;
    use crate::lead::LEAD_MARGIN_FRAMES;
    use crate::mute::Cause;
    use crate::playback_stall::{CardIdentity, IdentityRead};
    use crate::wire::return_packet;
    use std::net::{Ipv4Addr, UdpSocket};

    /// The fake card's state: what is open, what happened, and what goes wrong.
    #[derive(Default)]
    struct Fake {
        log: Vec<&'static str>,
        capture_refused: bool,
        playback_refused: bool,
        gone: bool,
        read_errors: Vec<(i32, bool)>,
        write_errors: Vec<(i32, bool)>,
        no_samples: bool,
        last_block: Vec<i16>,
        blocks: usize,
        /// `snd_pcm_delay`; `None` = the lead's margin, so the blocks go as they are.
        delay: Option<i64>,
        /// Frames the card takes per write, when fewer than given.
        takes: Option<usize>,
    }

    type State = Arc<Mutex<Fake>>;

    #[derive(Clone, Default)]
    struct FakeCard(State);

    struct FakeStream {
        state: State,
        closed: &'static str,
        next: Instant,
    }

    impl FakeStream {
        fn take_error(&self, reads: bool) -> Option<CardError> {
            let mut fake = self.state.lock().unwrap();
            let errors = if reads {
                &mut fake.read_errors
            } else {
                &mut fake.write_errors
            };
            let (errno, _) = *errors.first()?;
            Some(CardError {
                errno,
                text: format!("fake error {errno}"),
            })
        }

        fn recover(&self, reads: bool) -> bool {
            let mut fake = self.state.lock().unwrap();
            let errors = if reads {
                &mut fake.read_errors
            } else {
                &mut fake.write_errors
            };
            errors.remove(0).1
        }
    }

    impl Drop for FakeStream {
        fn drop(&mut self) {
            self.state.lock().unwrap().log.push(self.closed);
        }
    }

    impl Capture for FakeStream {
        fn read(&mut self, buffer: &mut [i16]) -> Result<usize, CardError> {
            if let Some(error) = self.take_error(true) {
                return Err(error);
            }
            if self.state.lock().unwrap().no_samples {
                return Ok(0);
            }
            // The card's pace: the asked frames at 48 kHz.
            self.next += Duration::from_nanos(buffer.len() as u64 * 1_000_000_000 / 48_000);
            std::thread::sleep(self.next.saturating_duration_since(Instant::now()));
            buffer.fill(1000);
            Ok(buffer.len())
        }

        fn recover(&mut self, _errno: i32) -> bool {
            FakeStream::recover(self, true)
        }
    }

    impl Playback for FakeStream {
        fn write(&mut self, samples: &[i16]) -> Result<usize, CardError> {
            if let Some(error) = self.take_error(false) {
                return Err(error);
            }
            let mut fake = self.state.lock().unwrap();
            fake.last_block = samples.to_vec();
            fake.blocks += 1;
            Ok(fake
                .takes
                .map_or(samples.len() / 2, |t| t.min(samples.len() / 2)))
        }

        fn recover(&mut self, _errno: i32) -> bool {
            FakeStream::recover(self, false)
        }

        fn delay(&self) -> Option<i64> {
            let delay = self.state.lock().unwrap().delay;
            Some(delay.unwrap_or(LEAD_MARGIN_FRAMES))
        }

        fn identity(&self) -> Option<CardIdentity> {
            Some(identity())
        }
    }

    fn identity() -> CardIdentity {
        CardIdentity {
            card: 0,
            usbbus: "001/004".to_string(),
        }
    }

    impl FakeCard {
        fn open(&self, capture: bool) -> Result<FakeStream, CardError> {
            let mut fake = self.0.lock().unwrap();
            let (refused, opened, closed) = if capture {
                (fake.capture_refused, "open capture", "close capture")
            } else {
                (fake.playback_refused, "open playback", "close playback")
            };
            if refused {
                return Err(CardError {
                    errno: libc::EBUSY,
                    text: "busy".to_string(),
                });
            }
            fake.log.push(opened);
            Ok(FakeStream {
                state: Arc::clone(&self.0),
                closed,
                next: Instant::now(),
            })
        }

        fn change(&self, f: impl FnOnce(&mut Fake)) {
            f(&mut self.0.lock().unwrap());
        }

        fn log(&self) -> Vec<&'static str> {
            self.0.lock().unwrap().log.clone()
        }

        fn blocks(&self) -> usize {
            self.0.lock().unwrap().blocks
        }
    }

    impl Card for FakeCard {
        type Capture = FakeStream;
        type Playback = FakeStream;

        fn open_capture(&self) -> Result<FakeStream, CardError> {
            self.open(true)
        }

        fn open_playback(&self) -> Result<FakeStream, CardError> {
            self.open(false)
        }

        fn present(&self) -> IdentityRead {
            if self.0.lock().unwrap().gone {
                IdentityRead::Gone
            } else {
                IdentityRead::Present(identity())
            }
        }
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A running audio thread on its own loopback addresses: the service on `.1`, its hub on `.2`.
    struct Rig {
        card: FakeCard,
        shared: Arc<Shared>,
        listen: SocketAddrV4,
        hub: UdpSocket,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Rig {
        fn new(test: u8) -> Self {
            let me = Ipv4Addr::new(127, 57, test, 1);
            let hub_ip = Ipv4Addr::new(127, 57, test, 2);
            let port = UdpSocket::bind((me, 0))
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let hub = UdpSocket::bind((hub_ip, 0)).unwrap();
            hub.set_read_timeout(Some(Duration::from_millis(500)))
                .unwrap();
            Rig {
                card: FakeCard::default(),
                shared: Arc::new(Shared::new(HubLink::literal("cam7", hub_ip))),
                listen: SocketAddrV4::new(me, port),
                hub,
                thread: None,
            }
        }

        fn start(&mut self) {
            let text = "stream_name = \"cam7\"\nhub = \"a\"\nstatus_bind = \"127.0.0.1:1\"\n\
                        mic_gain = 1.0\nheadphone_gain = 1.0\nsidetone_gain = 0.0\nlimiter_enabled = false";
            let config = Config::parse(text).unwrap();
            let ports = Ports {
                listen: self.listen,
                hub_port: self.hub.local_addr().unwrap().port(),
            };
            let (shared, card) = (Arc::clone(&self.shared), self.card.clone());
            self.thread = Some(std::thread::spawn(move || {
                run(&shared, &config, ports, &card)
            }));
        }

        fn unmute(&self) {
            assert_eq!(
                self.shared.mute.press(self.shared.mute.epoch()),
                Some(false)
            );
        }

        fn running(&self) {
            until("it runs", || self.shared.run_state().0 == RunState::Running);
        }

        fn port_is_free(&self) -> bool {
            UdpSocket::bind(self.listen).is_ok()
        }

        /// The next mic packet's samples at the hub.
        fn mic_samples(&self) -> Option<Vec<i16>> {
            let mut data = [0u8; 2048];
            let len = self.hub.recv(&mut data).ok()?;
            let pairs = data[28..len].chunks(2);
            Some(pairs.map(|b| i16::from_le_bytes([b[0], b[1]])).collect())
        }

        fn stop(&mut self) -> Duration {
            let start = Instant::now();
            self.shared.stop.store(true, Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                thread.join().unwrap();
            }
            start.elapsed()
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                self.stop();
            }
        }
    }

    #[test]
    fn a_stop_closes_playback_then_capture_then_the_port() {
        let mut rig = Rig::new(1);
        rig.start();
        rig.running();
        assert!(!rig.port_is_free());
        let took = rig.stop();
        assert!(took < Duration::from_secs(1), "{took:?}");
        assert!(rig.port_is_free());
        let order = [
            "open capture",
            "open playback",
            "close playback",
            "close capture",
        ];
        assert_eq!(rig.card.log(), order);
    }

    #[test]
    fn a_taken_port_means_the_card_is_never_opened_and_nothing_is_held() {
        let mut rig = Rig::new(2);
        let holder = UdpSocket::bind(rig.listen).unwrap();
        rig.start();
        until("the error shows", || rig.shared.run_state().1.is_some());
        let (state, error) = rig.shared.run_state();
        assert_eq!(state, RunState::Waiting);
        assert!(error.unwrap().contains("cannot bind"));
        assert_eq!(rig.card.log(), [""; 0]);
        drop(holder);
        rig.running();
    }

    #[test]
    fn a_card_that_does_not_open_frees_the_port_for_the_whole_wait() {
        for (test, capture) in [(3, true), (4, false)] {
            let mut rig = Rig::new(test);
            rig.card.change(|fake| {
                fake.capture_refused = capture;
                fake.playback_refused = !capture;
            });
            rig.start();
            until("the error shows", || rig.shared.run_state().1.is_some());
            for _ in 0..10 {
                assert!(rig.port_is_free(), "nothing is held during the wait");
                std::thread::sleep(Duration::from_millis(100));
            }
            let log = rig.card.log();
            assert_eq!(
                log.iter().filter(|l| l.starts_with("open")).count(),
                log.len() / 2
            );
            rig.card.change(|fake| {
                fake.capture_refused = false;
                fake.playback_refused = false;
            });
            rig.running();
        }
    }

    #[test]
    fn the_mic_reaches_a_hub_only_unmuted_and_audio_only_after_its_return_stream() {
        let mut rig = Rig::new(5);
        rig.start();
        rig.running();
        assert_eq!(rig.mic_samples(), None, "muted: nothing is sent");
        rig.unmute();
        for _ in 0..50 {
            let samples = rig.mic_samples().unwrap();
            assert!(samples.len() == 256 && samples.iter().all(|&s| s == 0));
        }
        for n in 0..8 {
            rig.hub
                .send_to(&return_packet("cam7", n, 400), rig.listen)
                .unwrap();
        }
        until("real audio arrives", || {
            rig.mic_samples()
                .is_some_and(|s| s.iter().all(|&s| s == 1000))
        });
        rig.shared.mute.fault("test", "test");
        until("muted again: nothing is sent", || {
            rig.mic_samples().is_none()
        });
    }

    #[test]
    fn return_audio_reaches_the_card() {
        let mut rig = Rig::new(6);
        rig.start();
        rig.running();
        let mut n = 0;
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.card.0.lock().unwrap().last_block != [400; PERIOD_FRAMES * 2] {
            assert!(Instant::now() < deadline);
            rig.hub
                .send_to(&return_packet("cam7", n, 400), rig.listen)
                .unwrap();
            n += 1;
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(rig.shared.audio.output_peak.load(Ordering::Relaxed) >= 400);
    }

    #[test]
    fn recovered_errors_are_counted_and_the_run_goes_on() {
        let mut rig = Rig::new(7);
        rig.start();
        rig.running();
        rig.unmute();
        rig.card.change(|fake| {
            fake.read_errors = vec![(libc::EPIPE, true)];
            fake.write_errors = vec![(libc::EPIPE, true)];
        });
        let audio = &rig.shared.audio;
        until("both are counted", || {
            audio.capture_overruns.load(Ordering::Relaxed) == 1
                && audio.playback_underruns.load(Ordering::Relaxed) == 1
        });
        let blocks = rig.card.blocks();
        until("it goes on", || rig.card.blocks() > blocks + 10);
        assert!(!rig.shared.mute.is_muted(), "an overrun is no fault");
        assert_eq!(rig.card.log(), ["open capture", "open playback"]);
    }

    #[test]
    fn a_capture_that_fails_ends_the_run_muted_and_the_next_run_starts_muted() {
        let mut rig = Rig::new(8);
        rig.start();
        rig.running();
        rig.unmute();
        rig.card
            .change(|fake| fake.read_errors = vec![(libc::ENODEV, false)]);
        until("the run ended", || {
            rig.shared.run_state().0 == RunState::Waiting
        });
        let (muted, reason) = rig.shared.mute.status();
        assert!(
            muted && reason.contains("capture error: fake error 19"),
            "{reason}"
        );
        assert_eq!(rig.shared.mute.cause(), Cause::Fault("card_error"));
        assert!(rig.port_is_free());
        // A press while no card is open does not carry over into the next run.
        rig.unmute();
        rig.running();
        assert!(rig.shared.mute.is_muted());
    }

    #[test]
    fn a_capture_without_samples_ends_the_run() {
        let mut rig = Rig::new(9);
        rig.card.change(|fake| fake.no_samples = true);
        rig.start();
        until("the run ended", || {
            let error = rig.shared.run_state().1;
            error.is_some_and(|e| e.contains("no samples"))
        });
    }

    #[test]
    fn a_failed_write_reopens_only_the_playback_mutes_and_stops_at_the_budget() {
        let mut rig = Rig::new(10);
        rig.start();
        rig.running();
        for n in 1..=3 {
            rig.unmute();
            rig.card
                .change(|fake| fake.write_errors = vec![(libc::EIO, false)]);
            let reopens = &rig.shared.audio.reopens;
            until("it is opened again", || {
                reopens.load(Ordering::Relaxed) == n
            });
            until("and muted", || rig.shared.mute.is_muted());
            let blocks = rig.card.blocks();
            until("and plays", || rig.card.blocks() > blocks);
        }
        assert!(!rig.card.log().contains(&"close capture"));
        rig.card
            .change(|fake| fake.write_errors = vec![(libc::EIO, false)]);
        until("the fourth failure ends the run", || {
            let error = rig.shared.run_state().1;
            error.is_some_and(|e| e.contains("used up"))
        });
        assert_eq!(rig.shared.audio.reopens_refused.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_card_that_goes_away_is_found_by_the_check() {
        let mut rig = Rig::new(11);
        rig.start();
        rig.running();
        until("a check measured the card", || {
            rig.shared.audio.played_frames.load(Ordering::Relaxed) > 0
        });
        assert_eq!(
            rig.shared
                .audio
                .playback_queue_plus_one
                .load(Ordering::Relaxed),
            LEAD_MARGIN_FRAMES as u64 + 1
        );
        rig.unmute();
        rig.card.change(|fake| {
            fake.gone = true;
            fake.playback_refused = true;
        });
        until("the run ended", || {
            let error = rig.shared.run_state().1;
            error.is_some_and(|e| e.contains("playback again"))
        });
        assert!(rig.shared.mute.is_muted());
    }

    /// intercom#55: the playback is written just ahead of the card, whatever the start left, and
    /// a write the card takes only part of is finished.
    #[test]
    fn the_lead_primes_a_stopped_playback_and_steers_a_deep_or_shallow_one() {
        let mut rig = Rig::new(12);
        rig.card.change(|fake| fake.delay = Some(0));
        rig.start();
        rig.running();
        let audio = &rig.shared.audio;
        until("a stopped playback is primed", || {
            audio.lead_primes.load(Ordering::Relaxed) > 0
        });
        let margin = LEAD_MARGIN_FRAMES as usize * 2;
        until("with the margin of silence in front", || {
            let block = rig.card.0.lock().unwrap().last_block.clone();
            block.len() > margin && block[..margin].iter().all(|&s| s == 0)
        });
        let rate = || audio.lead_rate_ppm_tenths.load(Ordering::Relaxed);
        rig.card.change(|fake| fake.delay = Some(576));
        until("a deep lead raises the ratio", || rate() > 0);
        rig.card.change(|fake| fake.delay = Some(40));
        until("a shallow one lowers it", || rate() < 0);
        rig.card.change(|fake| {
            fake.delay = None;
            fake.takes = Some(100);
        });
        until("a short write is counted", || {
            audio.short_writes.load(Ordering::Relaxed) > 0
        });
        // Every block is still written whole (three writes of at most 100 frames), so the card
        // gets what was captured, not 100 of every 256 frames.
        let (written, captured) = (
            audio.written_frames.load(Ordering::Relaxed),
            audio.captured_frames.load(Ordering::Relaxed),
        );
        std::thread::sleep(Duration::from_millis(300));
        let more = audio.written_frames.load(Ordering::Relaxed) - written;
        let read = audio.captured_frames.load(Ordering::Relaxed) - captured;
        assert!(
            more + 2 * BLOCK_FRAMES as u64 >= read && read > 0,
            "{more} of {read}"
        );
        assert_eq!(
            audio.reopens.load(Ordering::Relaxed),
            0,
            "none of it is a fault"
        );
    }
}
