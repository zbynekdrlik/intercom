//! Reads the power button's devices and applies the decisions to the mic. The devices come from a
//! [`ButtonSource`], so the tests drive this loop over pipes; `evdev.rs` is the real one.
//!
//! On any loss ALL devices are closed and opened again. The quiet time counts from the moment they
//! are all open (amendment 1 D, rules 6 and 7).

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::button::{ButtonEvent, Classifier, Decision};
use crate::mute::Mute;

/// The size of a 64-bit `struct input_event`.
pub const EVENT_LEN: usize = 24;
/// The most events read from one device in one pass.
const MAX_EVENTS_PER_PASS: usize = 256;
/// How often the list of devices is compared, and how long a failed open waits.
pub const RESCAN: Duration = Duration::from_secs(1);
/// The pass interval while something has to be decided, and otherwise.
const BUSY_PASS: Duration = Duration::from_millis(10);
const IDLE_PASS: Duration = Duration::from_millis(100);

/// One open button device: non-blocking, its events timed with CLOCK_MONOTONIC.
pub struct ButtonDevice {
    /// The N of `/dev/input/eventN`.
    pub number: u32,
    pub file: File,
}

pub trait ButtonSource: Send + 'static {
    /// Open every button device. `Err` when there is none, or when one cannot be used.
    fn open_all(&self) -> Result<Vec<ButtonDevice>, String>;
    /// The numbers of the input devices that exist now. A change means one appeared or went.
    fn present(&self) -> Vec<u32>;
}

/// What the status shows of the button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ButtonStatus {
    /// `button = false` in the config.
    Off,
    Unusable(String),
    Readable(Vec<u32>),
}

/// Shared with the status and the watchdog.
pub struct ButtonShared {
    status: Mutex<ButtonStatus>,
    /// The reader's last pass ([`monotonic_us`]).
    last_pass_us: AtomicU64,
}

impl ButtonShared {
    pub fn new(enabled: bool) -> Self {
        let status = if enabled {
            ButtonStatus::Unusable("not opened yet".to_string())
        } else {
            ButtonStatus::Off
        };
        ButtonShared {
            status: Mutex::new(status),
            last_pass_us: AtomicU64::new(monotonic_us()),
        }
    }

    pub fn status(&self) -> ButtonStatus {
        let status = self.status.lock();
        let status = status.unwrap_or_else(PoisonError::into_inner).clone();
        // Devices that are open and that nobody reads.
        if matches!(status, ButtonStatus::Readable(_)) && self.last_pass_age() > READER_STUCK {
            return ButtonStatus::Unusable("its reader is stuck".to_string());
        }
        status
    }

    fn set(&self, new: ButtonStatus) {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = new;
    }

    /// How long ago the reader ran its last pass.
    pub fn last_pass_age(&self) -> Duration {
        let last = self.last_pass_us.load(Ordering::Relaxed);
        Duration::from_micros(monotonic_us().saturating_sub(last))
    }
}

/// CLOCK_MONOTONIC in microseconds: the clock of the events.
pub fn monotonic_us() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid timespec for the kernel to fill.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1_000
}

/// Read one `struct input_event` (two 64-bit times, then type, code and value).
pub fn parse_event(device: u32, raw: &[u8; EVENT_LEN]) -> ButtonEvent {
    let i64_at = |i: usize| {
        i64::from_ne_bytes(std::array::from_fn(|k| raw[i + k]))
            .try_into()
            .unwrap_or(0u64)
    };
    ButtonEvent {
        time_us: i64_at(0)
            .saturating_mul(1_000_000)
            .saturating_add(i64_at(8)),
        device,
        kind: u16::from_ne_bytes([raw[16], raw[17]]),
        code: u16::from_ne_bytes([raw[18], raw[19]]),
        value: i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]),
    }
}

/// Read what is queued on every device. False when one of them hit the limit first.
fn drain(devices: &mut [ButtonDevice], events: &mut Vec<ButtonEvent>) -> Result<bool, String> {
    let mut drained = true;
    for device in devices {
        let mut empty = false;
        for _ in 0..MAX_EVENTS_PER_PASS {
            let mut raw = [0u8; EVENT_LEN];
            match device.file.read(&mut raw) {
                Ok(EVENT_LEN) => events.push(parse_event(device.number, &raw)),
                Ok(0) => return Err(format!("event{} is gone", device.number)),
                Ok(n) => return Err(format!("event{} gave {n} bytes", device.number)),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    empty = true;
                    break;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("event{} cannot be read: {e}", device.number)),
            }
        }
        drained &= empty;
    }
    Ok(drained)
}

/// Wait until a device has something to read, at most `limit`.
fn wait_readable(devices: &[ButtonDevice], limit: Duration) {
    let mut fds: Vec<libc::pollfd> = devices
        .iter()
        .map(|d| libc::pollfd {
            fd: d.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    // SAFETY: `fds` is a valid array of that length, and its fds stay open during the call. Any
    // result is fine: the next pass reads the devices and finds the error.
    unsafe {
        libc::poll(
            fds.as_mut_ptr(),
            fds.len() as libc::nfds_t,
            limit.as_millis() as libc::c_int,
        )
    };
}

/// The button thread: run until `stop`.
pub fn run(source: &impl ButtonSource, mute: &Mute, shared: &ButtonShared, stop: &AtomicBool) {
    let mut classifier = Classifier::default();
    let mut last_reason: Option<String> = None;
    while !stop.load(Ordering::SeqCst) {
        shared.last_pass_us.store(monotonic_us(), Ordering::Relaxed);
        let present = source.present();
        let devices = match source.open_all() {
            Ok(devices) => devices,
            Err(reason) => {
                // Nothing can unmute while no device is open: mute and log once per reason.
                if last_reason.as_ref() != Some(&reason) {
                    lost(
                        &mut classifier,
                        mute,
                        shared,
                        &reason,
                        Some(open_code(&reason)),
                    );
                    last_reason = Some(reason);
                }
                std::thread::sleep(RESCAN);
                continue;
            }
        };
        // Every press from now on belongs to this epoch.
        let epoch = mute.epoch();
        let opened = Instant::now();
        classifier.all_open(monotonic_us());
        let numbers: Vec<u32> = devices.iter().map(|d| d.number).collect();
        if last_reason.is_some() || shared.status() != ButtonStatus::Readable(numbers.clone()) {
            tracing::info!(devices = ?numbers, "power button: reading its devices");
        }
        shared.set(ButtonStatus::Readable(numbers));
        let open = Open {
            devices,
            present,
            epoch,
        };
        let Some(loss) = read_until_loss(source, &mut classifier, open, mute, shared, stop) else {
            return;
        };
        let reason = loss.reason();
        // Another fault already muted the mic and said why: keep its reason.
        let code = loss.code();
        let repeated = last_reason.as_ref() == Some(&reason);
        if !repeated {
            lost(&mut classifier, mute, shared, &reason, code);
        } else {
            classifier.loss();
            if let Some(code) = code {
                mute.fault(code, &format!("power button: {reason}"));
            }
        }
        last_reason = Some(reason);
        // A device that fails right after each open must not spin the re-opens.
        if opened.elapsed() < RESCAN {
            std::thread::sleep(RESCAN);
        }
    }
}

/// Why the devices were closed again.
enum Loss {
    /// Events may be missing (`button_lost`).
    Button(String),
    /// A device appeared or went (`button_device_changed`).
    Devices,
    /// Another fault moved the epoch on. The mic is muted with that fault's reason already.
    OtherFault,
}

impl Loss {
    fn reason(&self) -> String {
        match self {
            Loss::Button(reason) => reason.clone(),
            Loss::Devices => "an input device appeared or disappeared".to_string(),
            Loss::OtherFault => "another fault muted the mic".to_string(),
        }
    }

    /// The mute code, `None` when the mic is muted already for another fault.
    fn code(&self) -> Option<&'static str> {
        match self {
            Loss::Button(_) => Some("button_lost"),
            Loss::Devices => Some("button_device_changed"),
            Loss::OtherFault => None,
        }
    }
}

fn lost(
    classifier: &mut Classifier,
    mute: &Mute,
    shared: &ButtonShared,
    reason: &str,
    code: Option<&'static str>,
) {
    classifier.loss();
    if let Some(code) = code {
        mute.fault(code, &format!("power button: {reason}"));
        tracing::warn!("power button: {reason}; the mic is muted");
    } else {
        tracing::info!("power button: {reason}; its devices are opened again");
    }
    shared.set(ButtonStatus::Unusable(reason.to_string()));
}

/// The devices of one open, with what belongs to it.
struct Open {
    devices: Vec<ButtonDevice>,
    present: Vec<u32>,
    epoch: u64,
}

/// Read until events may have been lost or `stop` is set (`None`). Dropping `open`
/// closes every device.
fn read_until_loss(
    source: &impl ButtonSource,
    classifier: &mut Classifier,
    mut open: Open,
    mute: &Mute,
    shared: &ButtonShared,
    stop: &AtomicBool,
) -> Option<Loss> {
    let mut events = Vec::new();
    let mut last_scan = monotonic_us();
    while !stop.load(Ordering::SeqCst) {
        // `now` is read before the devices (rule 1).
        let now = monotonic_us();
        shared.last_pass_us.store(now, Ordering::Relaxed);
        events.clear();
        let drained = match drain(&mut open.devices, &mut events) {
            Ok(drained) => drained,
            Err(reason) => return Some(Loss::Button(reason)),
        };
        if mute.epoch() != open.epoch {
            return Some(Loss::OtherFault);
        }
        for decision in classifier.pass(now, &events, drained) {
            match decision {
                Decision::Single => match mute.press(open.epoch) {
                    Some(true) => tracing::info!("microphone MUTED (single press)"),
                    Some(false) => tracing::info!("microphone UNMUTED (single press)"),
                    None => return Some(Loss::OtherFault),
                },
                Decision::Double => {
                    tracing::info!("double press: the preview switch, not the microphone")
                }
                Decision::Loss => {
                    return Some(Loss::Button("events may have been lost".to_string()))
                }
            }
        }
        // Everything that waited is read and decided: he left the mic open (intercom#119).
        if drained && classifier.idle() && mute.runs_again(now) {
            tracing::info!("power button: its reader runs again; the mic is open as before");
        }
        if now.saturating_sub(last_scan) >= RESCAN.as_micros() as u64 {
            last_scan = now;
            if source.present() != open.present {
                return Some(Loss::Devices);
            }
        }
        if drained {
            let wait = if classifier.idle() {
                IDLE_PASS
            } else {
                BUSY_PASS
            };
            if classifier.idle() {
                wait_readable(&open.devices, wait);
            } else {
                // A held key repeats: poll would return at once each time.
                std::thread::sleep(wait);
            }
        }
    }
    None
}

/// What `evdev.rs` says when a device cannot time its events with CLOCK_MONOTONIC.
pub const NO_CLOCK: &str = "cannot use CLOCK_MONOTONIC";

/// The mute code of a device that could not be opened.
fn open_code(reason: &str) -> &'static str {
    if reason.contains(NO_CLOCK) {
        "no_clock_monotonic"
    } else {
        "button_unreadable"
    }
}

/// Mute while the reader has not run for a while: the cameraman cannot mute himself.
pub const READER_STUCK: Duration = Duration::from_secs(3);

pub fn mute_if_stuck(mute: &Mute, shared: &ButtonShared) {
    let stuck = shared.status() != ButtonStatus::Off && shared.last_pass_age() > READER_STUCK;
    if stuck && mute.stuck(monotonic_us()) {
        tracing::error!("power button: its reader is stuck; the mic is muted until it runs again");
    }
}

/// Start [`run`] on its own thread.
pub fn spawn(
    source: impl ButtonSource,
    mute: Arc<Mute>,
    shared: Arc<ButtonShared>,
    stop: Arc<AtomicBool>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("button".to_string())
        .spawn(move || run(&source, &mute, &shared, &stop))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::button::{EV_KEY, EV_SYN, KEY_POWER, SYN_DROPPED, WINDOW_US};
    use crate::mute::Cause;
    use std::io::Write;
    use std::os::fd::FromRawFd;
    use std::time::Instant;

    /// One non-blocking pipe per device. Each `open_all` makes new ones, as a re-open does.
    #[derive(Clone)]
    struct Pipes(Arc<Mutex<Fake>>);

    struct Fake {
        numbers: Vec<u32>,
        error: Option<String>,
        writers: Vec<(u32, File)>,
        opens: usize,
    }

    fn raw_event(time_us: u64, kind: u16, code: u16, value: i32) -> Vec<u8> {
        let mut raw = Vec::new();
        raw.extend(((time_us / 1_000_000) as i64).to_ne_bytes());
        raw.extend(((time_us % 1_000_000) as i64).to_ne_bytes());
        raw.extend(kind.to_ne_bytes());
        raw.extend(code.to_ne_bytes());
        raw.extend(value.to_ne_bytes());
        raw
    }

    impl Pipes {
        fn new(numbers: &[u32]) -> Self {
            Pipes(Arc::new(Mutex::new(Fake {
                numbers: numbers.to_vec(),
                error: None,
                writers: Vec::new(),
                opens: 0,
            })))
        }

        fn change(&self, f: impl FnOnce(&mut Fake)) {
            f(&mut self.0.lock().unwrap());
        }

        fn opens(&self) -> usize {
            self.0.lock().unwrap().opens
        }

        fn send(&self, device: u32, time_us: u64, kind: u16, code: u16, value: i32) {
            let raw = raw_event(time_us, kind, code, value);
            let mut fake = self.0.lock().unwrap();
            let writer = fake.writers.iter_mut().find(|(n, _)| *n == device);
            writer.unwrap().1.write_all(&raw).unwrap();
        }

        fn press(&self, device: u32) {
            self.send(device, monotonic_us(), EV_KEY, KEY_POWER, 1);
        }
    }

    impl ButtonSource for Pipes {
        fn open_all(&self) -> Result<Vec<ButtonDevice>, String> {
            let mut fake = self.0.lock().unwrap();
            if let Some(error) = &fake.error {
                return Err(error.clone());
            }
            fake.opens += 1;
            fake.writers.clear();
            let mut devices = Vec::new();
            for number in fake.numbers.clone() {
                let mut fds = [0; 2];
                // SAFETY: pipe2 fills two new fds, each owned by one File from here on.
                let (read, write) = unsafe {
                    assert_eq!(libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK), 0);
                    (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1]))
                };
                fake.writers.push((number, write));
                devices.push(ButtonDevice { number, file: read });
            }
            Ok(devices)
        }

        fn present(&self) -> Vec<u32> {
            self.0.lock().unwrap().numbers.clone()
        }
    }

    struct Reader {
        pipes: Pipes,
        mute: Arc<Mute>,
        shared: Arc<ButtonShared>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Reader {
        fn start(pipes: Pipes) -> Self {
            let mute = Arc::new(Mute::default());
            let shared = Arc::new(ButtonShared::new(true));
            let stop = Arc::new(AtomicBool::new(false));
            let thread = spawn(
                pipes.clone(),
                Arc::clone(&mute),
                Arc::clone(&shared),
                Arc::clone(&stop),
            );
            Reader {
                pipes,
                mute,
                shared,
                stop,
                thread: Some(thread.unwrap()),
            }
        }

        /// Wait for the `n`th open, then until its quiet time is over.
        fn ready(&self, n: usize) {
            until("the devices are open", || self.pipes.opens() >= n);
            let readable = || matches!(self.shared.status(), ButtonStatus::Readable(_));
            until("the button is readable", readable);
            std::thread::sleep(Duration::from_micros(WINDOW_US + 20_000));
        }

        fn unmute(&self) {
            self.pipes.press(0);
            until("the press unmutes", || !self.mute.is_muted());
        }
    }

    impl Drop for Reader {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                let joined = thread.join();
                assert!(joined.is_ok() || std::thread::panicking());
            }
        }
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Long enough for a press to be decided.
    fn decided() {
        std::thread::sleep(Duration::from_millis(700));
    }

    #[test]
    fn a_single_press_toggles_a_double_does_not_and_an_echo_counts_once() {
        let r = Reader::start(Pipes::new(&[0, 3]));
        r.ready(1);
        assert_eq!(r.shared.status(), ButtonStatus::Readable(vec![0, 3]));
        let at = monotonic_us();
        r.pipes.send(3, at + 10_000, EV_KEY, KEY_POWER, 1);
        r.pipes.send(0, at, EV_KEY, KEY_POWER, 1);
        until("one press, counted once", || !r.mute.is_muted());
        let at = monotonic_us();
        r.pipes.send(0, at, EV_KEY, KEY_POWER, 1);
        r.pipes.send(0, at + 100_000, EV_KEY, KEY_POWER, 1);
        decided();
        assert!(!r.mute.is_muted(), "a double press leaves the mic alone");
        r.pipes.press(0);
        until("the next single mutes", || r.mute.is_muted());
    }

    #[test]
    fn lost_events_mute_and_every_device_is_opened_again() {
        let r = Reader::start(Pipes::new(&[0, 3]));
        r.ready(1);
        r.unmute();
        r.pipes.press(3);
        r.pipes.send(0, monotonic_us(), EV_SYN, SYN_DROPPED, 0);
        until("the loss mutes", || r.mute.is_muted());
        assert_eq!(r.mute.cause(), Cause::Fault("button_lost"));
        until("the devices are opened again", || r.pipes.opens() == 2);
        decided();
        assert!(
            r.mute.is_muted(),
            "the press from before the loss never acts"
        );
        r.ready(2);
        r.unmute();
    }

    #[test]
    fn a_device_that_goes_or_appears_mutes() {
        let r = Reader::start(Pipes::new(&[0, 3]));
        r.ready(1);
        r.unmute();
        // Its writer closes, so the read ends: the device is gone.
        r.pipes.change(|fake| {
            fake.numbers = vec![0];
            fake.writers.retain(|(n, _)| *n == 0);
        });
        until("a lost device mutes", || r.mute.is_muted());
        r.ready(2);
        r.unmute();
        r.pipes.change(|fake| fake.numbers = vec![0, 7]);
        until("a new device mutes", || r.mute.is_muted());
        assert_eq!(r.mute.cause(), Cause::Fault("button_device_changed"));
        r.ready(3);
        assert_eq!(r.shared.status(), ButtonStatus::Readable(vec![0, 7]));
    }

    #[test]
    fn an_unusable_button_mutes_says_why_and_is_tried_again() {
        let pipes = Pipes::new(&[0]);
        let reason = format!("event0 {NO_CLOCK}: Invalid argument");
        pipes.change(|fake| fake.error = Some(reason.clone()));
        let r = Reader::start(pipes);
        let unusable = ButtonStatus::Unusable(reason.clone());
        until("the status says why", || r.shared.status() == unusable);
        assert_eq!(r.mute.status(), (true, "muted since the start".into()));
        assert_eq!(r.mute.cause(), Cause::Start, "it was muted already");
        assert_eq!(open_code(&reason), "no_clock_monotonic");
        assert_eq!(
            open_code("no input device reports KEY_POWER"),
            "button_unreadable"
        );
        r.pipes.change(|fake| fake.error = None);
        r.ready(1);
        r.unmute();
    }

    #[test]
    fn a_press_from_before_another_fault_never_unmutes() {
        let r = Reader::start(Pipes::new(&[0]));
        r.ready(1);
        // Pending while the fault comes: decided later, it would unmute.
        r.pipes.press(0);
        std::thread::sleep(Duration::from_millis(100));
        r.mute.fault("card_error", "the card is gone");
        decided();
        assert!(r.mute.is_muted());
        r.ready(2);
        r.unmute();
    }

    /// The card fails while the mic is open; the button thread re-opens its devices and the
    /// card's reason stays the one shown.
    #[test]
    fn another_faults_reason_survives_the_button_reopen() {
        let r = Reader::start(Pipes::new(&[0]));
        r.ready(1);
        r.unmute();
        r.mute.fault("card_error", "the card is gone");
        until("the devices are opened again", || r.pipes.opens() == 2);
        r.ready(2);
        assert_eq!(r.mute.status(), (true, "the card is gone".to_string()));
        assert_eq!(r.mute.cause(), Cause::Fault("card_error"));
        r.unmute();
    }

    #[test]
    fn a_device_that_fails_at_once_is_opened_again_once_a_second() {
        let r = Reader::start(Pipes::new(&[0]));
        r.ready(1);
        let start = Instant::now();
        // Every open from now on finds a short event at once.
        for _ in 0..30 {
            r.pipes.change(|fake| {
                if let Some((_, writer)) = fake.writers.first_mut() {
                    let _ = writer.write_all(&[1; 5]);
                }
            });
            std::thread::sleep(Duration::from_millis(100));
        }
        let opens = r.pipes.opens();
        assert!(opens <= 5, "{opens} opens in {:?}", start.elapsed());
        assert!(r.mute.is_muted());
    }

    #[test]
    fn a_pass_stops_at_its_limit_and_a_short_read_is_a_fault() {
        let pipes = Pipes::new(&[0]);
        let mut devices = pipes.open_all().unwrap();
        for _ in 0..MAX_EVENTS_PER_PASS + 1 {
            pipes.press(0);
        }
        let mut events = Vec::new();
        assert_eq!(drain(&mut devices, &mut events), Ok(false));
        assert_eq!(events.len(), MAX_EVENTS_PER_PASS);
        assert_eq!(drain(&mut devices, &mut events), Ok(true));
        assert_eq!(events.len(), MAX_EVENTS_PER_PASS + 1);
        pipes.change(|fake| fake.writers[0].1.write_all(&[1; 5]).unwrap());
        let error = drain(&mut devices, &mut events).unwrap_err();
        assert_eq!(error, "event0 gave 5 bytes");
    }

    #[test]
    fn a_stuck_reader_mutes_an_open_mic() {
        let mute = Mute::default();
        let shared = ButtonShared::new(true);
        mute.press(0);
        mute_if_stuck(&mute, &shared);
        assert!(!mute.is_muted());
        let old = monotonic_us() - 4_000_000;
        shared.last_pass_us.store(old, Ordering::Relaxed);
        mute_if_stuck(&mute, &shared);
        assert!(mute.is_muted());
        assert_eq!(mute.cause().code(), "button_stuck");
    }

    /// Stands still for real: its look at the list of devices waits for the lock this holds.
    /// `meanwhile` writes to device 0 as the kernel would, and sees the mic muted.
    fn stand_still(r: &Reader, meanwhile: impl FnOnce(&mut File)) {
        let mut fake = r.pipes.0.lock().unwrap();
        until("the stuck reader mutes", || {
            mute_if_stuck(&r.mute, &r.shared);
            r.mute.is_muted()
        });
        assert_eq!(r.mute.cause().code(), "button_stuck");
        meanwhile(&mut fake.writers[0].1);
    }

    /// cam5, 23.12.2026: the box stood still for 3.5 s, and the mic stayed off for 12 hours.
    #[test]
    fn an_open_mic_is_open_again_when_the_stuck_reader_runs_119() {
        let r = Reader::start(Pipes::new(&[0]));
        r.ready(1);
        r.unmute();
        stand_still(&r, |_| {});
        until("the mic is open again", || !r.mute.is_muted());
        assert_eq!(r.mute.cause(), Cause::User);
        assert_eq!(r.pipes.opens(), 1, "nothing was lost");
        r.pipes.press(0);
        until("the next press mutes", || r.mute.is_muted());
    }

    /// He knew it open, so his press means off, whatever the watchdog did meanwhile.
    #[test]
    fn a_press_while_the_reader_stood_still_mutes_119() {
        let r = Reader::start(Pipes::new(&[0]));
        r.ready(1);
        r.unmute();
        stand_still(&r, |device| {
            let press = raw_event(monotonic_us(), EV_KEY, KEY_POWER, 1);
            device.write_all(&press).unwrap();
        });
        until("the press counts", || r.mute.cause() == Cause::User);
        assert!(r.mute.is_muted());
        decided();
        assert!(r.mute.is_muted());
    }

    /// Both switched it off: his press must not open what the cutter closed.
    #[test]
    fn his_press_and_the_cutters_mute_in_one_stall_leave_it_muted_119() {
        let r = Reader::start(Pipes::new(&[0]));
        r.ready(1);
        r.unmute();
        stand_still(&r, |device| {
            let press = raw_event(monotonic_us(), EV_KEY, KEY_POWER, 1);
            device.write_all(&press).unwrap();
            r.mute.remote();
        });
        for _ in 0..200 {
            assert!(r.mute.is_muted());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(r.mute.cause(), Cause::Cutter);
        r.ready(2);
        r.unmute();
    }

    /// Whoever muted it: a button nobody reads is a fault to see.
    #[test]
    fn the_status_says_that_the_reader_is_stuck_119() {
        let shared = ButtonShared::new(true);
        shared.set(ButtonStatus::Readable(vec![0]));
        assert_eq!(shared.status(), ButtonStatus::Readable(vec![0]));
        let old = monotonic_us() - 4_000_000;
        shared.last_pass_us.store(old, Ordering::Relaxed);
        let stuck = ButtonStatus::Unusable("its reader is stuck".to_string());
        assert_eq!(shared.status(), stuck);
    }

    #[test]
    fn events_lost_while_the_reader_stood_still_keep_the_mic_muted_119() {
        let r = Reader::start(Pipes::new(&[0]));
        r.ready(1);
        r.unmute();
        stand_still(&r, |device| {
            let lost = raw_event(monotonic_us(), EV_SYN, SYN_DROPPED, 0);
            device.write_all(&lost).unwrap();
        });
        until("the loss takes over", || {
            r.mute.cause() == Cause::Fault("button_lost")
        });
        r.ready(2);
        assert!(r.mute.is_muted());
        r.unmute();
    }
}
