//! `intercom-phone`: the load of the crew's phones on the hub, without a browser (intercom#121).
//! Each phone makes the call of the hub's page, takes the sound and the picture and sends silence.
//! Nothing is decoded; the packets are counted and thrown away. For the rig's own network: no TURN.

mod call;
mod count;
mod hub;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context};
use clap::Parser;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::watch;

use count::Count;
use hub::Hub;

#[derive(Parser)]
#[command(
    name = "intercom-phone",
    version,
    about = "Phones for the intercom hub without a browser: they load it as the crew does",
    after_help = "Ends with 0 after --seconds or on TERM when each phone has had a picture, with 1 at \
                  once when a phone has none 5 s after its start. One line for each phone on stdout, \
                  the log on stderr. lost_packets: lost on the wire, also those sent again; skipped: \
                  times the picture had a hole."
)]
struct Args {
    /// The hub, for example http://strih-snv.lan:8790
    #[arg(long)]
    hub: reqwest::Url,
    /// The hub ends the oldest call when one machine has more than 8.
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u8).range(1..=8))]
    phones: u8,
    #[arg(long, default_value_t = 900)]
    seconds: u64,
    /// What the cutter reads on the strih
    #[arg(long, default_value = "test")]
    name: String,
    /// Keeps this machine's key, so that the cutter approves it once.
    #[arg(long, default_value_os_t = key_file())]
    key_file: PathBuf,
}

/// Between the phones' starts: the hub lets at most 4 calls of one address wait to connect.
const NEXT_PHONE: Duration = Duration::from_millis(250);
const APPROVAL: Duration = Duration::from_secs(60);

fn key_file() -> PathBuf {
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    state
        .filter(|s| s.is_absolute())
        .or_else(|| std::env::home_dir().map(|h| h.join(".local/state")))
        .unwrap_or_default()
        .join("intercom-phone/key")
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("intercom_phone=info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let join = async {
        let mut hub = Hub::new(args.hub, &args.key_file).await?;
        hub.join(&args.name, &args.key_file, APPROVAL).await?;
        anyhow::Ok(hub)
    };
    let hub = tokio::select! {
        joined = join => joined?,
        _ = term.recv() => bail!("stopped before the cutter approved it"),
        _ = int.recv() => bail!("stopped before the cutter approved it"),
    };

    let (stop, stopped) = watch::channel(false);
    let mut phones = tokio::task::JoinSet::new();
    for n in 1..=usize::from(args.phones) {
        let (hub, stopped) = (hub.clone(), stopped.clone());
        let name = args.name.clone();
        phones.spawn(async move {
            let mut count = Count::default();
            let start = NEXT_PHONE * (n as u32 - 1);
            let ended = call::phone(hub, n, name, start, stopped, &mut count).await;
            (n, count.line(n), ended)
        });
    }
    let mut lines = Vec::new();
    let mut failed = None;
    let over = tokio::time::sleep(Duration::from_secs(args.seconds));
    tokio::pin!(over);
    let mut running = true;
    while !phones.is_empty() {
        tokio::select! {
            Some(phone) = phones.join_next() => {
                let ended = phone.context("a phone's task broke").and_then(|(n, line, ended)| {
                    lines.push((n, line));
                    ended
                });
                if let Err(why) = ended {
                    failed.get_or_insert(why);
                    running = false;
                }
            }
            () = &mut over, if running => running = false,
            _ = term.recv(), if running => running = false,
            _ = int.recv(), if running => running = false,
        }
        if !running {
            stop.send_replace(true);
        }
    }
    lines.sort();
    for (_, line) in lines {
        println!("{line}");
    }
    failed.map_or(Ok(()), Err)
}
