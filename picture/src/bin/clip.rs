//! `intercom-picture-clip <socket> <large.h264> <small.h264>`: serves two recorded H.264 files as
//! `intercom-picture` serves the card's pictures, 30 a second, round and round. For the page's E2E
//! and for a machine without vswitcher; it is not in the release.

use std::time::{Duration, Instant};

use anyhow::{ensure, Context};
use intercom_picture::annexb::{units, Unit};
use intercom_picture::server::PictureServer;
use intercom_picture::wire::{Picture, Status, Stream};

const EVERY: Duration = Duration::from_nanos(1_000_000_000 / 30);

struct Clip {
    stream: Stream,
    units: Vec<Unit>,
    at: usize,
    number: u64,
}

impl Clip {
    fn open(stream: Stream, file: &str) -> anyhow::Result<Self> {
        let units = units(&std::fs::read(file).with_context(|| file.to_string())?);
        ensure!(
            units.first().is_some_and(|u| u.key),
            "{file} does not start with a key picture"
        );
        Ok(Self {
            stream,
            units,
            at: 0,
            number: 0,
        })
    }

    fn step(&mut self, server: &PictureServer, grid_ns: i64) {
        if !server.watched(self.stream) {
            return;
        }
        if server.take_key(self.stream) {
            // the next key picture of the file, round its end if need be
            let next = (self.at..self.units.len()).find(|i| self.units[*i].key);
            self.at = next.unwrap_or(0);
        }
        self.number += 1;
        let unit = &self.units[self.at];
        server.picture(Picture {
            stream: self.stream,
            key: unit.key,
            number: self.number,
            grid_ns,
            data: unit.data.clone(),
        });
        self.at = (self.at + 1) % self.units.len();
    }

    /// Bits a second.
    fn rate(&self) -> u32 {
        let bytes: usize = self.units.iter().map(|u| u.data.len()).sum();
        (bytes * 8 * 30 / self.units.len()) as u32
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [socket, large, small] = &args[..] else {
        anyhow::bail!("intercom-picture-clip <socket> <large.h264> <small.h264>");
    };
    let mut clips = [
        Clip::open(Stream::Large, large)?,
        Clip::open(Stream::Small, small)?,
    ];
    let server = PictureServer::bind(socket.as_ref()).with_context(|| socket.clone())?;
    let status = Status {
        source_live: true,
        rates: [clips[0].rate(), clips[1].rate()],
        ..Status::default()
    };
    let mut due = Instant::now();
    let mut n = 0i64;
    loop {
        due += EVERY;
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        if n % 30 == 0 {
            server.status(&status);
        }
        for clip in &mut clips {
            clip.step(&server, n * EVERY.as_nanos() as i64);
        }
        n += 1;
    }
}
