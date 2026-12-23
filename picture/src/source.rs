//! From vswitcher's picture on the graphics card to two streams of H.264 (vstack's `card-share`
//! and `card-encode`). Nothing of a picture comes to the CPU but the finished packets.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, ensure, Context};
use card_encode::vulkan::{CardEncoder, EncodeError, OwnPicture, Packets};
use card_encode::{FrameRate, Profile, Settings, Use};
use card_share::vulkan::CardPictures;
use card_share::{Event, Reconnecting, ShareName, ShareSpec};
use intercom_picture::server::PictureServer;
use intercom_picture::wire::{Picture, Status, Stream};

use crate::card::{Card, Images};

/// vswitcher writes on every step of the grid, 30 a second, also when nothing moves. No new number
/// for this long = it stopped (its answer on intercom#103).
const STOPPED_AFTER: Duration = Duration::from_millis(200);
/// How long the card may take to finish a picture that was offered.
const FINISH_WITHIN: Duration = Duration::from_millis(20);
const STATUS_EVERY: Duration = Duration::from_secs(1);
const RECONNECT_AFTER: Duration = Duration::from_millis(500);
/// How long an encoder may take to read a picture. Past it the driver hangs.
const READ_WITHIN: Duration = Duration::from_secs(2);

/// The size of a stream of `spec`'s pictures. Half of each side is an exact 2:1, so writing in the
/// picture stays clean; the encoder needs even sides.
pub fn size(stream: Stream, spec: &ShareSpec) -> (u32, u32) {
    match stream {
        Stream::Large => (spec.width, spec.height),
        Stream::Small => ((spec.width / 2) & !1, (spec.height / 2) & !1),
    }
}

/// One stream while somebody watches it.
struct Running {
    /// Before `images`: its drop waits for the work that reads them.
    encoder: CardEncoder,
    images: Images,
    /// The encoder's timeline value after which `images` are free.
    read: u64,
}

impl Running {
    fn wait_free(&self) -> anyhow::Result<()> {
        let free = self.encoder.wait_read(self.read, READ_WITHIN)?;
        ensure!(free, "the encoder does not finish a picture");
        Ok(())
    }
}

/// The share and what is made from it.
pub struct Source {
    card: Card,
    server: Arc<PictureServer>,
    share: Reconnecting,
    pictures: Option<CardPictures>,
    running: [Option<Running>; 2],
    /// The last picture taken, and when a new one came.
    last: u64,
    fresh_at: Option<Instant>,
    status: Status,
    said_at: Option<Instant>,
}

impl Source {
    pub fn new(card: Card, name: ShareName, server: Arc<PictureServer>, rates: [u32; 2]) -> Self {
        Self {
            card,
            server,
            share: Reconnecting::new(name, RECONNECT_AFTER),
            pictures: None,
            running: [None, None],
            last: 0,
            fresh_at: None,
            status: Status {
                rates,
                reason: Some("vswitcher's picture is not there yet".into()),
                ..Status::default()
            },
            said_at: None,
        }
    }

    /// One step: wait for a picture, at most a moment, and encode what somebody watches. An error
    /// means the card or its driver: the process ends and its unit starts it again.
    pub fn step(&mut self) -> anyhow::Result<()> {
        match self.share.wait(Duration::from_millis(100)) {
            Event::Connected => self.connected(),
            Event::Fresh => self.fresh().context("encoding on the card failed")?,
            // only here: making an encoder takes longer than this limit
            Event::Quiet if self.fresh_at.is_some_and(|t| t.elapsed() > STOPPED_AFTER) => {
                self.fresh_at = None;
                self.no_picture("vswitcher sends no new picture".into());
            }
            Event::Quiet => {}
            Event::Down(why) => {
                self.forget();
                self.no_picture(format!("vswitcher's picture is not there: {why}"));
            }
        }
        if self.said_at.is_none_or(|t| t.elapsed() >= STATUS_EVERY) {
            self.say();
        }
        Ok(())
    }

    /// Nothing of the last connection is of use to the next one.
    fn forget(&mut self) {
        self.running = [None, None];
        self.pictures = None;
        self.last = 0;
        self.fresh_at = None;
    }

    fn say(&mut self) {
        self.said_at = Some(Instant::now());
        self.server.status(&self.status);
    }

    /// Logged when it changes, not on every attempt.
    fn no_picture(&mut self, why: String) {
        if self.status.reason.as_ref() == Some(&why) {
            return;
        }
        tracing::warn!(reason = %why, "no picture");
        self.status.source_live = false;
        self.status.reason = Some(why);
        self.say();
    }

    fn connected(&mut self) {
        self.forget();
        let Some(reader) = self.share.reader_mut() else {
            return;
        };
        let spec = reader.spec();
        tracing::info!(width = spec.width, height = spec.height, format = ?spec.format, "vswitcher's picture is there");
        (self.status.width, self.status.height) = (spec.width, spec.height);
        match CardPictures::open(&self.card.share, reader) {
            Ok(pictures) => self.pictures = Some(pictures),
            Err(e) => {
                self.share.connect_again();
                self.no_picture(format!("vswitcher's picture cannot be opened: {e}"));
            }
        }
    }

    fn fresh(&mut self) -> anyhow::Result<()> {
        let (Some(reader), Some(pictures)) = (self.share.reader(), &self.pictures) else {
            return Ok(());
        };
        let newest = pictures.newest_finished(reader, FINISH_WITHIN)?;
        let Some(picture) = newest.filter(|p| p.number > self.last) else {
            return Ok(());
        };
        self.last = picture.number;
        self.fresh_at = Some(Instant::now());
        if !self.status.source_live {
            tracing::info!("vswitcher's pictures come");
            self.status.source_live = true;
            self.status.reason = None;
            self.said_at = None;
        }
        for stream in Stream::ALL {
            let slot = &mut self.running[stream.index()];
            if !self.server.watched(stream) {
                if slot.take().is_some() {
                    tracing::info!(?stream, "nobody watches it: its encoder is closed");
                }
            } else if slot.is_none() {
                let rate = self.status.rates[stream.index()];
                *slot = Some(start(
                    &self.card,
                    stream,
                    reader.spec(),
                    rate,
                    &self.server,
                )?);
            }
        }
        let mut to = Vec::new();
        for running in self.running.iter_mut().flatten() {
            running.wait_free()?;
            to.push(&mut running.images);
        }
        if to.is_empty() {
            return Ok(());
        }
        // SAFETY: `pictures` were opened on this card, each number is taken once and acquired only
        // here, and the encoders have read the last copies.
        if !unsafe { self.card.copy(pictures, reader, &picture, &mut to)? } {
            return Ok(()); // the next one is there already
        }
        for stream in Stream::ALL {
            let slot = &mut self.running[stream.index()];
            let Some(running) = slot else { continue };
            let own = OwnPicture {
                planes: &running.images.planes,
                after: None,
            };
            let key = self.server.take_key(stream);
            // SAFETY: images of this device in GENERAL, written on this queue family, and written
            // again only after `wait_free`.
            match unsafe { running.encoder.encode(own, picture.grid_ns, key) } {
                Ok(submitted) => running.read = submitted.read,
                Err(EncodeError::Library(why)) => {
                    tracing::warn!(?stream, %why, "a picture was not encoded; a new encoder is made");
                    *slot = None;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

/// An encoder for one stream, and a thread that hands its packets to the hub.
fn start(
    card: &Card,
    stream: Stream,
    spec: &ShareSpec,
    rate: u32,
    server: &Arc<PictureServer>,
) -> anyhow::Result<Running> {
    let (width, height) = size(stream, spec);
    let settings = Settings {
        profile: Profile::H264ConstrainedBaseline,
        input: spec.format,
        width,
        height,
        frame_rate: FrameRate {
            pictures: 30,
            seconds: 1,
        },
        rate,
        highest_rate: rate,
        purpose: Use::Live,
    };
    let (encoder, packets) = CardEncoder::new(&card.encode, settings)
        .map_err(|e| anyhow!("no encoder for the {stream:?} stream: {e}"))?;
    let images = card.images(spec.format, width, height)?;
    tracing::info!(
        ?stream,
        width,
        height,
        rate,
        "somebody watches it: its encoder runs"
    );
    let server = server.clone();
    std::thread::Builder::new()
        .name("packets".into())
        .spawn(move || hand_over(stream, packets, &server))?;
    Ok(Running {
        encoder,
        images,
        read: 0,
    })
}

/// Until the encoder's end. A packet that was not written leaves a gap, which only a key picture
/// closes.
fn hand_over(stream: Stream, mut packets: Packets, server: &PictureServer) {
    loop {
        match packets.next_packet(Duration::from_secs(1)) {
            Ok(Some(p)) => server.picture(Picture {
                stream,
                key: p.key,
                number: p.number,
                grid_ns: p.grid_ns,
                data: p.data,
            }),
            Ok(None) => {}
            Err(EncodeError::Ended) => return,
            Err(EncodeError::Library(why)) => {
                tracing::warn!(?stream, %why, "a packet was not written");
                server.want_key(stream);
            }
            Err(e) => {
                // the encoder's own calls report it too, and end the process
                tracing::error!(?stream, error = %e, "the encoder's packets ended");
                return;
            }
        }
    }
}
