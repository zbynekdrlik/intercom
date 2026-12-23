//! `intercom-picture`: takes vswitcher's picture on the graphics card, encodes it as H.264 there
//! and serves it to the hub (intercom#103). A process of its own, so that a graphics driver that
//! hangs or crashes never takes the cameramen's sound with it.

mod card;
mod source;

use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use card_share::{ShareName, DEFAULT_BASE};
use clap::Parser;
use intercom_picture::server::PictureServer;
use intercom_picture::DEFAULT_SOCKET;

#[derive(Parser)]
#[command(version, about = "vswitcher's picture as H.264 for the intercom hub")]
struct Args {
    /// The picture's name in vstack's share.
    #[arg(long, default_value = "vswitcher/crew")]
    share: String,
    /// The directory the shares lie in.
    #[arg(long, default_value = DEFAULT_BASE)]
    share_base: PathBuf,
    /// The socket the hub connects to.
    #[arg(long, default_value = DEFAULT_SOCKET)]
    socket: PathBuf,
    /// Bits a second of the large stream, for the phones on the LAN.
    #[arg(long, default_value_t = 4_000_000, value_parser = clap::value_parser!(u32).range(200_000..=20_000_000))]
    rate: u32,
    /// Bits a second of the small stream, for the phones over the internet: they share the strih's
    /// uplink with the live stream.
    #[arg(long, default_value_t = 600_000, value_parser = clap::value_parser!(u32).range(200_000..=20_000_000))]
    small_rate: u32,
}

fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .init();
    let args = Args::parse();
    let name = ShareName::under(&args.share_base, &args.share)?;
    let server = PictureServer::bind(&args.socket)
        .with_context(|| format!("cannot listen on {}", args.socket.display()))?;
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        share = %name.socket().display(),
        socket = %args.socket.display(),
        rate = args.rate,
        small_rate = args.small_rate,
        "intercom-picture started"
    );
    let mut source = source::Source::new(
        card::Card::open()?,
        name,
        Arc::new(server),
        [args.rate, args.small_rate],
    );
    let watchdog = Watchdog::from_env();
    let mut fed = Instant::now();
    watchdog.say("READY=1");
    loop {
        source.step()?;
        if fed.elapsed() > Duration::from_secs(1) {
            fed = Instant::now();
            watchdog.say("WATCHDOG=1");
        }
    }
}

/// systemd's watchdog: a driver that hangs stops the loop, and the unit starts the program again.
struct Watchdog(Option<(UnixDatagram, PathBuf)>);

impl Watchdog {
    fn from_env() -> Self {
        let path = std::env::var_os("NOTIFY_SOCKET").map(PathBuf::from);
        Self(path.and_then(|p| UnixDatagram::unbound().ok().map(|s| (s, p))))
    }

    fn say(&self, what: &str) {
        if let Some((socket, path)) = &self.0 {
            if let Err(e) = socket.send_to(what.as_bytes(), path) {
                tracing::warn!(error = %e, "systemd was not told");
            }
        }
    }
}
