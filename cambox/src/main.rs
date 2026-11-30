//! `intercom-cambox`: the camera box's intercom (intercom#55).

use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;

use clap::Parser;
use intercom_cambox::alsa_card::AlsaCard;
use intercom_cambox::audio_loop::Ports;
use intercom_cambox::config::Config;
use intercom_cambox::evdev::Evdev;
use intercom_cambox::resolver::system_lookup;
use intercom_cambox::service::{self, EXIT_CONFIG};
use intercom_vban::VBAN_PORT;
use tracing_subscriber::EnvFilter;

/// The version and the commit, so a test build is never taken for the release.
const VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("INTERCOM_GIT_COMMIT"),
    ")"
);

#[derive(Parser)]
#[command(name = "intercom-cambox", version = VERSION, about = "The camera box intercom service")]
struct Args {
    #[arg(long, default_value = "/etc/intercom-cambox/config.toml")]
    config: PathBuf,
    /// Only check the config: exit 0, or 1 with the reason. Touches no card, port or network.
    #[arg(long)]
    check_config: bool,
}

fn main() {
    let args = Args::parse();
    let config = match Config::load(&args.config) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("intercom-cambox: {e:#}");
            std::process::exit(if args.check_config { 1 } else { EXIT_CONFIG });
        }
    };
    if args.check_config {
        println!("{} is valid", args.config.display());
        return;
    }
    // Bounded and lossy: a blocked journal costs log lines, never audio.
    let (writer, guard) = tracing_appender::non_blocking::NonBlockingBuilder::default()
        .lossy(true)
        .buffered_lines_limit(1024)
        .thread_name("log")
        .finish(std::io::stdout());
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_ansi(false)
        .init();
    tracing::info!("intercom-cambox {VERSION}, stream {}", config.stream_name);

    let ports = Ports {
        listen: SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, VBAN_PORT),
        hub_port: VBAN_PORT,
    };
    let card = AlsaCard::new(&config.card);
    let code = service::run(&config, ports, card, Evdev::default(), &system_lookup());
    drop(guard); // writes what is still queued
    std::process::exit(code);
}
