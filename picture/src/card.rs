//! From vswitcher's picture on the graphics card to H.264 (vstack's `card-share` and
//! `card-encode`). Nothing of a picture comes to the CPU but the finished packets.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context};
use card_encode::vulkan::{CardEncoder, EncodeDevice, EncodeError, Packets, Requirements};
use card_encode::{FrameRate, Profile, Settings, Use};
use card_share::vulkan::ash::{self, vk};
use card_share::vulkan::{CardDevice, CardPictures, REQUIRED_EXTENSIONS};
use card_share::{Event, Reconnecting, ShareName, ShareReader};
use intercom_picture::server::PictureServer;
use intercom_picture::wire::{Picture, Status};

/// vswitcher writes on every step of the grid, 30 a second, also when nothing moves. No new number
/// for this long = it stopped (its answer on intercom#103).
const STOPPED_AFTER: Duration = Duration::from_millis(200);
/// How long the card may take to finish a picture that was offered.
const FINISH_WITHIN: Duration = Duration::from_millis(20);
const STATUS_EVERY: Duration = Duration::from_secs(1);
const RECONNECT_AFTER: Duration = Duration::from_millis(500);

/// The program's Vulkan device. It lives until the process ends.
pub struct Card {
    share: CardDevice,
    encode: EncodeDevice,
    _device: ash::Device,
    _instance: ash::Instance,
    _entry: ash::Entry,
}

impl Card {
    /// The first card that writes H.264.
    pub fn open() -> anyhow::Result<Self> {
        // SAFETY: the system's Vulkan loader; every handle below comes from the call before, and
        // all of them live in the returned value, which `main` never drops before its streams.
        unsafe {
            let entry = ash::Entry::load().context("no Vulkan on this machine (libvulkan.so.1)")?;
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_2);
            let info = vk::InstanceCreateInfo::default().application_info(&app);
            let instance = entry
                .create_instance(&info, None)
                .context("no Vulkan driver")?;
            let mut why = anyhow!("no graphics card");
            for physical in instance.enumerate_physical_devices()? {
                let needs = match Requirements::of(&instance, physical) {
                    Ok(needs) => needs,
                    Err(e) => {
                        why = anyhow!("no card that encodes: {e}");
                        continue;
                    }
                };
                let device = device(&instance, physical, &needs)?;
                let share = CardDevice::new(&instance, physical, &device)?;
                let encode = EncodeDevice::new(&instance, physical, &device, 0)?;
                let name = instance.get_physical_device_properties(physical);
                let name = name.device_name_as_c_str().unwrap_or(c"?").to_owned();
                tracing::info!(card = ?name, "the card encodes");
                return Ok(Self {
                    share,
                    encode,
                    _device: device,
                    _instance: instance,
                    _entry: entry,
                });
            }
            Err(why)
        }
    }
}

/// # Safety
/// `physical` is a card of `instance` and `needs` is its.
unsafe fn device(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    needs: &Requirements,
) -> anyhow::Result<ash::Device> {
    let mut names: Vec<_> = needs.extensions.iter().map(|e| e.as_ptr()).collect();
    for e in REQUIRED_EXTENSIONS {
        if !needs.extensions.contains(&e) {
            names.push(e.as_ptr());
        }
    }
    let one = [1.0];
    let mut families = vec![needs.copy_family, needs.encode_family];
    families.dedup();
    let queues: Vec<_> = families
        .iter()
        .map(|family| {
            vk::DeviceQueueCreateInfo::default()
                .queue_family_index(*family)
                .queue_priorities(&one)
        })
        .collect();
    let mut timeline =
        vk::PhysicalDeviceTimelineSemaphoreFeatures::default().timeline_semaphore(true);
    let mut sync = vk::PhysicalDeviceSynchronization2Features::default().synchronization2(true);
    let mut ycbcr =
        vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default().sampler_ycbcr_conversion(true);
    let mut full =
        vk::PhysicalDeviceYcbcr2Plane444FormatsFeaturesEXT::default().ycbcr2plane444_formats(true);
    let info = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queues)
        .enabled_extension_names(&names)
        .push_next(&mut timeline)
        .push_next(&mut sync)
        .push_next(&mut ycbcr)
        .push_next(&mut full);
    // SAFETY: the caller's contract; everything named here is what the two crates ask for.
    unsafe { instance.create_device(physical, &info, None) }.context("the card's device")
}

/// The share and what is made from it.
pub struct Source {
    card: Card,
    server: Arc<PictureServer>,
    share: Reconnecting,
    rate: u32,
    pictures: Option<CardPictures>,
    encoder: Option<CardEncoder>,
    /// The last picture taken, and when a new one came.
    last: u64,
    fresh_at: Option<Instant>,
    status: Status,
    said_at: Option<Instant>,
}

impl Source {
    pub fn new(card: Card, name: ShareName, server: Arc<PictureServer>, rate: u32) -> Self {
        Self {
            card,
            server,
            share: Reconnecting::new(name, RECONNECT_AFTER),
            rate,
            pictures: None,
            encoder: None,
            last: 0,
            fresh_at: None,
            status: Status {
                rate,
                reason: Some("vswitcher's picture is not there yet".into()),
                ..Status::default()
            },
            said_at: None,
        }
    }

    /// One step: wait for a picture, at most a moment, and encode it when somebody watches. An
    /// error means the card or its driver: the process ends and its unit starts it again.
    pub fn step(&mut self) -> anyhow::Result<()> {
        match self.share.wait(Duration::from_millis(100)) {
            Event::Connected => self.connected(),
            Event::Fresh => {
                if let Err(e) = self.fresh() {
                    return Err(anyhow!("encoding on the card failed: {e}"));
                }
            }
            // only here: making an encoder takes longer than this limit
            Event::Quiet if self.fresh_at.is_some_and(|t| t.elapsed() > STOPPED_AFTER) => {
                self.fresh_at = None;
                self.no_picture("vswitcher sends no new picture".into());
            }
            Event::Quiet => {}
            Event::Down(why) => {
                self.encoder = None;
                self.pictures = None;
                self.fresh_at = None;
                self.no_picture(format!("vswitcher's picture is not there: {why}"));
            }
        }
        if self.said_at.is_none_or(|t| t.elapsed() >= STATUS_EVERY) {
            self.say();
        }
        Ok(())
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
        self.encoder = None;
        self.pictures = None;
        self.last = 0;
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

    fn fresh(&mut self) -> Result<(), EncodeError> {
        let (Some(reader), Some(pictures)) = (self.share.reader(), &self.pictures) else {
            return Ok(());
        };
        let newest = pictures.newest_finished(reader, FINISH_WITHIN);
        let picture = newest.map_err(|e| EncodeError::Library(e.to_string()))?;
        let Some(picture) = picture.filter(|p| p.number > self.last) else {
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
        if !self.server.watched() {
            if self.encoder.take().is_some() {
                tracing::info!("nobody watches: the encoder is closed");
            }
            return Ok(());
        }
        if self.encoder.is_none() {
            self.encoder = Some(encoder(&self.card.encode, reader, self.rate, &self.server)?);
        }
        let Some(encoder) = &mut self.encoder else {
            return Ok(());
        };
        let key = self.server.take_key();
        // SAFETY: `pictures` were opened on this encoder's device, and each number is taken once.
        let made = unsafe { encoder.encode_shared(pictures, reader, &picture, key) };
        match made {
            Ok(Some(_)) => {}
            // the writer came round first: the next picture carries the wish
            Ok(None) if key => self.server.want_key(),
            Ok(None) => {}
            Err(EncodeError::Library(why)) => {
                tracing::warn!(%why, "a picture was not encoded; a new encoder is made");
                self.encoder = None;
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }
}

/// An encoder for the share's pictures, and a thread that hands its packets to the hub.
fn encoder(
    device: &EncodeDevice,
    reader: &ShareReader,
    rate: u32,
    server: &Arc<PictureServer>,
) -> Result<CardEncoder, EncodeError> {
    let spec = reader.spec();
    let settings = Settings {
        profile: Profile::H264ConstrainedBaseline,
        input: spec.format,
        width: spec.width,
        height: spec.height,
        frame_rate: FrameRate {
            pictures: 30,
            seconds: 1,
        },
        rate,
        highest_rate: rate,
        purpose: Use::Live,
    };
    let (encoder, packets) = CardEncoder::new(device, settings)?;
    tracing::info!(rate, "somebody watches: the encoder runs");
    let server = server.clone();
    std::thread::Builder::new()
        .name("packets".into())
        .spawn(move || hand_over(packets, &server))
        .map_err(|e| EncodeError::Library(e.to_string()))?;
    Ok(encoder)
}

/// Until the encoder's end. A packet that was not written leaves a gap, which only a key picture
/// closes.
fn hand_over(mut packets: Packets, server: &PictureServer) {
    loop {
        match packets.next_packet(Duration::from_secs(1)) {
            Ok(Some(p)) => server.picture(Picture {
                key: p.key,
                number: p.number,
                grid_ns: p.grid_ns,
                data: p.data,
            }),
            Ok(None) => {}
            Err(EncodeError::Ended) => return,
            Err(EncodeError::Library(why)) => {
                tracing::warn!(%why, "a packet was not written");
                server.want_key();
            }
            Err(e) => {
                // the encoder's own calls report it too, and end the process
                tracing::error!(error = %e, "the encoder's packets ended");
                return;
            }
        }
    }
}
