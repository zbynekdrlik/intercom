//! One phone: the call of the hub's page, without a page (`ui/src/phone/`).

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context};
use str0m::change::SdpAnswer;
use str0m::media::{Direction, Frequency, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc, RtcConfig};
use tokio::net::UdpSocket;
use tokio::sync::watch;

use crate::count::Count;
use crate::hub::Hub;

/// No sound for this long = the call is dead, and the phone makes a new one, as the page does.
const SOUND_STALL: Duration = Duration::from_secs(4);
/// The page's wait before each new try.
const TRY_AGAIN: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
/// How often the page reads the hub's state.
const STATE_EVERY: Duration = Duration::from_secs(3);
const FRAME: Duration = Duration::from_millis(20);
/// 20 ms of silence in Opus: the page's microphone while it is off.
const SILENCE: [u8; 3] = [0xf8, 0xff, 0xfe];

/// One phone until `stop`. `Err` when it has no picture `first_picture` after its start.
pub async fn phone(
    hub: Hub,
    name: String,
    first_picture: Duration,
    mut stop: watch::Receiver<bool>,
    count: &mut Count,
) -> anyhow::Result<()> {
    let give_up = Instant::now() + first_picture;
    let mut last: Option<String> = None;
    let mut tries = 0;
    loop {
        let before = count.pictures;
        let mut call = Call {
            hub: &hub,
            name: &name,
            count: &mut *count,
            give_up,
        };
        let ended = tokio::select! {
            ended = call.run(&mut last) => ended,
            _ = stop.changed() => Ok(()),
        };
        count.call_ended();
        let Err(why) = ended else {
            if let Some(id) = last {
                hub.leave(&id).await;
            }
            return Ok(());
        };
        if count.pictures == 0 && Instant::now() >= give_up {
            bail!(
                "{name}: no picture within {} s: {why:#}",
                first_picture.as_secs()
            );
        }
        if count.pictures > before {
            tries = 0;
        }
        let wait = TRY_AGAIN[tries.min(TRY_AGAIN.len() - 1)];
        tries += 1;
        tracing::warn!("{name}: {why:#}; a new call in {} s", wait.as_secs());
        count.reconnects += 1;
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            _ = stop.changed() => return Ok(()),
        }
    }
}

struct Call<'a> {
    hub: &'a Hub,
    name: &'a str,
    count: &'a mut Count,
    /// Without any picture until then the phone has failed.
    give_up: Instant,
}

impl Call<'_> {
    /// Until it breaks; that is always an `Err`. `last` = the id of the call before, then of this one.
    async fn run(&mut self, last: &mut Option<String>) -> anyhow::Result<()> {
        let socket = UdpSocket::bind((self.hub.my_address()?, 0)).await?;
        let local = socket.local_addr()?;
        let mut rtc: Rtc = RtcConfig::new()
            .clear_codecs()
            .enable_opus(true, false)
            .enable_h264(true)
            .build(Instant::now());
        rtc.add_local_candidate(Candidate::host(local, "udp")?);
        let mut api = rtc.sdp_api();
        let sound = api.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        let (offer, pending) = api.apply().context("no offer")?;
        let offer = offer.to_sdp_string();
        let answer = self.hub.offer(&offer, self.name, last.as_deref());
        let (id, sdp) = tokio::time::timeout_at(self.give_up_at(), answer)
            .await
            .context("the hub does not answer")??;
        *last = Some(id);
        rtc.sdp_api()
            .accept_answer(pending, SdpAnswer::from_sdp_string(&sdp)?)?;
        self.talk(rtc, &socket, local, sound).await
    }

    /// The end of the wait for the hub's answer.
    fn give_up_at(&self) -> tokio::time::Instant {
        let at = if self.count.pictures == 0 {
            self.give_up
        } else {
            Instant::now() + Duration::from_secs(10)
        };
        at.into()
    }

    async fn talk(
        &mut self,
        mut rtc: Rtc,
        socket: &UdpSocket,
        local: SocketAddr,
        sound: Mid,
    ) -> anyhow::Result<()> {
        let mut buf = vec![0u8; 2048];
        // when the silence began, and its frames so far
        let mut silence: Option<(Instant, u32)> = None;
        let mut heard = Instant::now();
        let mut whole = true;
        let mut state_at = Instant::now();
        loop {
            let now = Instant::now();
            if let Some((from, frames)) = &mut silence {
                while *from + FRAME * *frames <= now {
                    say_nothing(&mut rtc, sound, *frames)?;
                    *frames += 1;
                }
            }
            let mut wake = loop {
                match rtc.poll_output()? {
                    Output::Timeout(at) => break at,
                    Output::Transmit(t) => {
                        // a full or unreachable network loses packets; the call notices by itself
                        let _ = socket.send_to(&t.contents, t.destination).await;
                    }
                    Output::Event(Event::Connected) => {
                        tracing::info!("{}: connected", self.name);
                        silence = Some((Instant::now(), 0));
                        heard = Instant::now();
                    }
                    Output::Event(Event::MediaData(d)) if d.mid == sound => {
                        heard = Instant::now();
                        self.count.sound += 1;
                    }
                    Output::Event(Event::MediaData(d)) => {
                        let at = Instant::now();
                        if self.count.pictures == 0 {
                            tracing::info!("{}: the first picture", self.name);
                        }
                        // the first one of a call has nothing before it
                        self.count.picture(
                            at,
                            d.data.len(),
                            d.contiguous || std::mem::take(&mut whole),
                        );
                        whole = false;
                    }
                    Output::Event(_) => {}
                }
            };
            ensure!(rtc.is_alive(), "the call is over");
            let now = Instant::now();
            ensure!(
                self.count.pictures > 0 || now < self.give_up,
                "{}",
                if silence.is_some() {
                    "connected, and no picture comes"
                } else {
                    "the call does not connect"
                }
            );
            ensure!(now - heard < SOUND_STALL, "no sound for 4 s");
            if now >= state_at {
                state_at = now + STATE_EVERY;
                self.hub.read_state();
            }
            if let Some((from, frames)) = silence {
                wake = wake.min(from + FRAME * frames);
            }
            // the checks above, also when nothing comes
            wake = wake.min(now + Duration::from_millis(100));
            tokio::select! {
                got = socket.recv_from(&mut buf) => match got {
                    Ok((n, source)) => {
                        let data = &buf[..n];
                        self.count.datagram(data);
                        if let Ok(contents) = data.try_into() {
                            let receive = Receive {
                                proto: Protocol::Udp,
                                source,
                                destination: local,
                                contents,
                            };
                            rtc.handle_input(Input::Receive(Instant::now(), receive))?;
                        }
                    }
                    // the hub's port is closed for a moment: the sound's stall decides
                    Err(e) => tracing::debug!("{}: {e}", self.name),
                },
                () = tokio::time::sleep_until(wake.into()) => {
                    rtc.handle_input(Input::Timeout(Instant::now()))?;
                }
            }
        }
    }
}

fn say_nothing(rtc: &mut Rtc, sound: Mid, frame: u32) -> anyhow::Result<()> {
    let writer = rtc.writer(sound).context("no line for the sound")?;
    let codec = writer.payload_params().next().map(|p| p.pt());
    let at = MediaTime::new(u64::from(frame) * 960, Frequency::FORTY_EIGHT_KHZ);
    writer.write(
        codec.context("no Opus in the answer")?,
        Instant::now(),
        at,
        SILENCE.to_vec(),
    )?;
    Ok(())
}
