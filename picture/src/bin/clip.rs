//! `intercom-picture-clip <socket> <file.h264>`: serves a recorded H.264 file as `intercom-picture`
//! serves the card's pictures, 30 a second, round and round. For the page's E2E and tests on a
//! machine without vswitcher; it is not in the release.

use std::time::{Duration, Instant};

use anyhow::{ensure, Context};
use intercom_picture::annexb::units;
use intercom_picture::server::PictureServer;
use intercom_picture::wire::{Picture, Status};

const EVERY: Duration = Duration::from_nanos(1_000_000_000 / 30);

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [socket, file] = &args[..] else {
        anyhow::bail!("intercom-picture-clip <socket> <file.h264>");
    };
    let clip = units(&std::fs::read(file).with_context(|| file.clone())?);
    ensure!(
        clip.first().is_some_and(|u| u.key),
        "{file} does not start with a key picture"
    );
    let server = PictureServer::bind(socket.as_ref()).with_context(|| socket.clone())?;
    let status = Status {
        source_live: true,
        ..Status::default()
    };
    let (mut at, mut number) = (0, 0u64);
    let mut due = Instant::now();
    loop {
        due += EVERY;
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        if number.is_multiple_of(30) {
            server.status(&status);
        }
        number += 1;
        if !server.watched() {
            continue;
        }
        if server.take_key() {
            // the next key picture of the file, round its end if need be
            at = (at..clip.len()).find(|i| clip[*i].key).unwrap_or(0);
        }
        let unit = &clip[at];
        server.picture(Picture {
            key: unit.key,
            number,
            grid_ns: number as i64 * EVERY.as_nanos() as i64,
            data: unit.data.clone(),
        });
        at = (at + 1) % clip.len();
    }
}
