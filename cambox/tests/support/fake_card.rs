//! The real service on a fake card and a fake button, never shipped. All of it is in one directory:
//! - `pcm-capture` and `pcm-playback` are the two PCMs. An open one holds a lock on its file, which
//!   the kernel frees when the process closes it or ends, as it does with a real PCM.
//! - `event0` is the button: a named pipe that takes raw input events.
//! - A file named `refuse-capture`, `refuse-playback`, `stuck`, `panic-audio`, `panic-button` or
//!   `panic-dns` switches that fault on.

use std::fs::{File, OpenOptions};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::Parser;
use intercom_cambox::audio_loop::Ports;
use intercom_cambox::button_reader::{ButtonDevice, ButtonSource};
use intercom_cambox::card::{Capture, Card, CardError, Playback};
use intercom_cambox::config::Config;
use intercom_cambox::playback_stall::{CardIdentity, IdentityRead};
use intercom_cambox::service::{self, EXIT_CONFIG};

#[derive(Parser)]
struct Args {
    #[arg(long)]
    dir: PathBuf,
    #[arg(long)]
    listen: SocketAddrV4,
    #[arg(long)]
    hub_port: u16,
}

/// One frame at 48 kHz.
const FRAME: Duration = Duration::from_nanos(20_833);

struct FakeCard(PathBuf);

struct Pcm {
    dir: PathBuf,
    _lock: File,
    next: Instant,
    sample: i16,
}

fn on(dir: &Path, fault: &str) -> bool {
    dir.join(fault).exists()
}

impl FakeCard {
    fn open(&self, name: &str) -> Result<Pcm, CardError> {
        let error = |errno: i32| CardError {
            errno,
            text: std::io::Error::from_raw_os_error(errno).to_string(),
        };
        if on(&self.0, &format!("refuse-{name}")) {
            return Err(error(libc::EBUSY));
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.0.join(format!("pcm-{name}")))
            .map_err(|_| error(libc::EIO))?;
        // SAFETY: the file is open.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(error(libc::EBUSY));
        }
        Ok(Pcm {
            dir: self.0.clone(),
            _lock: file,
            next: Instant::now(),
            sample: 0,
        })
    }
}

impl Capture for Pcm {
    fn read(&mut self, buffer: &mut [i16]) -> Result<usize, CardError> {
        assert!(!on(&self.dir, "panic-audio"), "the test asked for a panic");
        while on(&self.dir, "stuck") {
            std::thread::sleep(Duration::from_millis(10));
        }
        // The card's pace: the asked frames at 48 kHz.
        self.next += FRAME * buffer.len() as u32;
        std::thread::sleep(self.next.saturating_duration_since(Instant::now()));
        for sample in buffer.iter_mut() {
            self.sample = self.sample.wrapping_add(37);
            *sample = self.sample;
        }
        Ok(buffer.len())
    }

    fn recover(&mut self, _errno: i32) -> bool {
        true
    }
}

impl Playback for Pcm {
    fn write(&mut self, samples: &[i16]) -> Result<usize, CardError> {
        Ok(samples.len() / 2)
    }

    fn recover(&mut self, _errno: i32) -> bool {
        true
    }

    fn delay(&self) -> Option<i64> {
        // The lead the service holds, so it writes every block as it is.
        Some(intercom_cambox::lead::LEAD_MARGIN_FRAMES)
    }

    fn identity(&self) -> Option<CardIdentity> {
        None
    }
}

impl Card for FakeCard {
    type Capture = Pcm;
    type Playback = Pcm;

    fn open_capture(&self) -> Result<Pcm, CardError> {
        self.open("capture")
    }

    fn open_playback(&self) -> Result<Pcm, CardError> {
        self.open("playback")
    }

    fn present(&self) -> IdentityRead {
        IdentityRead::Unknown
    }
}

struct FakeButton(PathBuf);

impl ButtonSource for FakeButton {
    fn open_all(&self) -> Result<Vec<ButtonDevice>, String> {
        // Opened for writing too, or a pipe without a writer reads as a device that is gone.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(self.0.join("event0"))
            .map_err(|e| format!("event0: {e}"))?;
        Ok(vec![ButtonDevice { number: 0, file }])
    }

    fn present(&self) -> Vec<u32> {
        assert!(!on(&self.0, "panic-button"), "the test asked for a panic");
        vec![0]
    }
}

fn main() {
    let args = Args::parse();
    tracing_subscriber::fmt().with_ansi(false).init();
    let config = match Config::load(&args.dir.join("config.toml")) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("{e:#}");
            std::process::exit(EXIT_CONFIG);
        }
    };
    let ports = Ports {
        listen: args.listen,
        hub_port: args.hub_port,
    };
    let dir = args.dir.clone();
    let lookup: intercom_cambox::resolver::Lookup = Arc::new(move |_| {
        assert!(!on(&dir, "panic-dns"), "the test asked for a panic");
        Ok(vec![Ipv4Addr::new(127, 61, 0, 200)])
    });
    let (card, button) = (FakeCard(args.dir.clone()), FakeButton(args.dir));
    std::process::exit(service::run(&config, ports, card, button, &lookup));
}
