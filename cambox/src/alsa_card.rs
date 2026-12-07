//! The real headset card: the ALSA calls and settings of camera-box `src/intercom.rs` and
//! `src/intercom/playback_heal.rs` (MIT, dev `d15f3275e5`), and nothing else. It needs the hardware,
//! so every decision lives outside this file. It never resets a device.

use alsa::pcm::{Access, Format, HwParams, PCM};
use alsa::{Direction, ValueOr};

use crate::card::{Capture, Card, CardError, Playback, PERIOD_FRAMES, RING_FRAMES};
use crate::playback_stall::{card_index_from_link, CardIdentity, IdentityRead};
use crate::wire::SAMPLE_RATE;

/// The period: what one read or write moves, and the playback's start threshold. 128 frames
/// since intercom#55 (the sidetone): the ring stays 1024, now 8 periods.
const PERIOD: i64 = PERIOD_FRAMES as i64;
/// The ring: 1024 frames, about 21 ms.
const BUFFER: i64 = RING_FRAMES as i64;

pub struct AlsaCard {
    id: String,
}

impl AlsaCard {
    pub fn new(id: &str) -> Self {
        AlsaCard { id: id.to_string() }
    }

    fn open(&self, direction: Direction) -> alsa::Result<Stream> {
        let name = format!("hw:CARD={},DEV=0", self.id);
        let stream = Stream(PCM::new(&name, direction, false)?);
        let pcm = &stream.0;
        let (channels, start) = match direction {
            Direction::Capture => (1, 1),
            Direction::Playback => (2, PERIOD),
        };
        {
            let hw = HwParams::any(pcm)?;
            hw.set_channels(channels)?;
            hw.set_rate(SAMPLE_RATE, ValueOr::Nearest)?;
            hw.set_format(Format::s16())?;
            hw.set_access(Access::RWInterleaved)?;
            hw.set_period_size(PERIOD, ValueOr::Nearest)?;
            hw.set_buffer_size(BUFFER)?;
            pcm.hw_params(&hw)?;
        }
        {
            let sw = pcm.sw_params_current()?;
            sw.set_start_threshold(start)?;
            sw.set_avail_min(PERIOD)?;
            pcm.sw_params(&sw)?;
        }
        // What the driver really set: the sidetone rests on the 128-frame period.
        let (period, buffer) = {
            let set = pcm.hw_params_current()?;
            (set.get_period_size()?, set.get_buffer_size()?)
        };
        tracing::info!(
            "ALSA {direction:?}: {name}, {SAMPLE_RATE} Hz, {channels} channels, \
             period {period} frames (asked {PERIOD}), buffer {buffer} (asked {BUFFER})"
        );
        if period != PERIOD || buffer != BUFFER {
            tracing::warn!(
                "ALSA {direction:?}: {name} set period {period} / buffer {buffer}, not \
                 {PERIOD} / {BUFFER}: the sidetone latency differs from the documented one"
            );
        }
        Ok(stream)
    }
}

/// An open PCM. Closing it drops what is in its buffer.
pub struct Stream(PCM);

impl Drop for Stream {
    fn drop(&mut self) {
        // An error here means the stream is stopped already; the close follows either way.
        let _ = self.0.drop();
    }
}

fn error(e: alsa::Error) -> CardError {
    CardError {
        errno: e.errno(),
        text: e.to_string(),
    }
}

impl Capture for Stream {
    fn read(&mut self, buffer: &mut [i16]) -> Result<usize, CardError> {
        let io = self.0.io_i16().map_err(error)?;
        io.readi(buffer).map_err(error)
    }

    fn recover(&mut self, errno: i32) -> bool {
        self.0.recover(errno, true).is_ok()
    }
}

impl Playback for Stream {
    fn write(&mut self, samples: &[i16]) -> Result<usize, CardError> {
        let io = self.0.io_i16().map_err(error)?;
        io.writei(samples).map_err(error)
    }

    fn recover(&mut self, errno: i32) -> bool {
        self.0.recover(errno, true).is_ok()
    }

    fn delay(&self) -> Option<i64> {
        self.0.delay().ok()
    }

    fn identity(&self) -> Option<CardIdentity> {
        let card = self.0.info().ok()?.get_card();
        Some(CardIdentity {
            card,
            usbbus: usb_bus(card)?,
        })
    }
}

impl Card for AlsaCard {
    type Capture = Stream;
    type Playback = Stream;

    fn open_capture(&self) -> Result<Stream, CardError> {
        self.open(Direction::Capture).map_err(error)
    }

    fn open_playback(&self) -> Result<Stream, CardError> {
        self.open(Direction::Playback).map_err(error)
    }

    fn present(&self) -> IdentityRead {
        let target = match std::fs::read_link(format!("/proc/asound/{}", self.id)) {
            Ok(target) => target,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return IdentityRead::Gone,
            Err(_) => return IdentityRead::Unknown,
        };
        let Some(card) = target.to_str().and_then(card_index_from_link) else {
            return IdentityRead::Unknown;
        };
        match usb_bus(card) {
            Some(usbbus) => IdentityRead::Present(CardIdentity { card, usbbus }),
            None => IdentityRead::Unknown,
        }
    }
}

fn usb_bus(card: i32) -> Option<String> {
    let text = std::fs::read_to_string(format!("/proc/asound/card{card}/usbbus")).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_that_does_not_exist_is_gone_and_opens_nothing() {
        let card = AlsaCard::new("NoSuchCard55");
        assert_eq!(card.present(), IdentityRead::Gone);
        assert!(card.open_capture().is_err());
        let error = card.open_playback().err().unwrap();
        assert!(error.errno != 0 && !error.text.is_empty(), "{error:?}");
    }
}
