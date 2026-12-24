//! One phone: the call of the hub's page, without a page (`ui/src/phone/`).

use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context};
use str0m::change::SdpAnswer;
use str0m::media::{Direction, Frequency, KeyframeRequestKind, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc, RtcConfig};
use tokio::net::UdpSocket;
use tokio::sync::watch;

use crate::count::Count;
use crate::hub::Hub;

/// Without a picture this long after its start the phone has failed: the crew would call it broken.
const FIRST_PICTURE: Duration = Duration::from_secs(5);
/// The page's limits for the hub's answer and for the connection.
const ANSWER: Duration = Duration::from_secs(10);
const CONNECT: Duration = Duration::from_secs(15);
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
/// So many later pictures arrive before one with a hole is given up (str0m's 30 are a whole second).
const HOLE_PICTURES: usize = 10;
const FRAME: Duration = Duration::from_millis(20);
/// 20 ms of silence in Opus: the page's microphone while it is off.
const SILENCE: [u8; 3] = [0xf8, 0xff, 0xfe];

/// Phone `n`, beginning in `start`, until `stop`. `Err` when it has had no picture.
pub async fn phone(
    hub: Hub,
    n: usize,
    name: String,
    start: Duration,
    mut stop: watch::Receiver<bool>,
    count: &mut Count,
) -> anyhow::Result<()> {
    let begin = Instant::now() + start;
    let mut call = Call {
        hub: &hub,
        n,
        name: &name,
        count,
        give_up: begin + FIRST_PICTURE,
        id: None,
        connected: None,
    };
    let ended = tokio::select! {
        ended = async {
            tokio::time::sleep_until(begin.into()).await;
            call.again_and_again().await
        } => ended,
        _ = stop.changed() => Ok(()),
    };
    call.count.call_ended();
    call.count.end(Instant::now());
    if let Some(id) = &call.id {
        hub.leave(id).await;
    }
    ended?;
    ensure!(
        call.count.pictures > 0,
        "phone {n}: stopped before the first picture"
    );
    Ok(())
}

struct Call<'a> {
    hub: &'a Hub,
    n: usize,
    name: &'a str,
    count: &'a mut Count,
    /// Without any picture until then the phone has failed.
    give_up: Instant,
    /// The running call at the hub.
    id: Option<String>,
    /// The last call that connected: the next one takes its place.
    connected: Option<String>,
}

impl Call<'_> {
    /// Ends only when no first picture comes.
    async fn again_and_again(&mut self) -> anyhow::Result<()> {
        let mut tries = 0;
        loop {
            let before = self.count.pictures;
            let Err(why) = self.run().await;
            if self.count.pictures > before {
                tries = 0;
            }
            // before its first picture a phone has no time for the longer waits
            let wait = match self.count.pictures {
                0 => TRY_AGAIN[0],
                _ => TRY_AGAIN[tries.min(TRY_AGAIN.len() - 1)],
            };
            tries += 1;
            if self.count.pictures == 0 && Instant::now() + wait >= self.give_up {
                let limit = FIRST_PICTURE.as_secs();
                return Err(why.context(format!("phone {}: no picture within {limit} s", self.n)));
            }
            tracing::warn!(
                "phone {}: {why:#}; a new call in {} s",
                self.n,
                wait.as_secs()
            );
            self.count.call_ended();
            self.count.reconnects += 1;
            // a stop meanwhile still finds the id
            let leave = async {
                if let Some(id) = &self.id {
                    self.hub.leave(id).await;
                }
            };
            tokio::join!(leave, tokio::time::sleep(wait));
            self.id = None;
        }
    }

    /// One call until it breaks.
    async fn run(&mut self) -> anyhow::Result<Infallible> {
        let socket = UdpSocket::bind((self.hub.my_address, 0)).await?;
        let local = socket.local_addr()?;
        let mut rtc: Rtc = RtcConfig::new()
            .clear_codecs()
            .enable_opus(true, false)
            .enable_h264(true)
            .set_reordering_size_video(HOLE_PICTURES)
            .build(Instant::now());
        rtc.add_local_candidate(Candidate::host(local, "udp")?);
        let mut api = rtc.sdp_api();
        let sound = api.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        let (offer, pending) = api.apply().context("no offer")?;
        let offer = offer.to_sdp_string();
        let mut limit = Instant::now() + ANSWER;
        if self.count.pictures == 0 {
            limit = limit.min(self.give_up);
        }
        let answer = self.hub.offer(&offer, self.name, self.connected.as_deref());
        let (id, sdp) = tokio::time::timeout_at(limit.into(), answer)
            .await
            .context("the hub does not answer")??;
        self.id = Some(id);
        rtc.sdp_api()
            .accept_answer(pending, SdpAnswer::from_sdp_string(&sdp)?)?;
        self.talk(rtc, &socket, local, sound).await
    }

    async fn talk(
        &mut self,
        mut rtc: Rtc,
        socket: &UdpSocket,
        local: SocketAddr,
        sound: Mid,
    ) -> anyhow::Result<Infallible> {
        let mut buf = vec![0u8; 2048];
        let begin = Instant::now();
        // since it is connected: when the silence began, and its frames so far
        let mut silence: Option<(Instant, u32)> = None;
        let mut heard = begin;
        let mut state_at = begin;
        let mut first = true;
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
                        tracing::info!("phone {}: connected", self.n);
                        self.connected.clone_from(&self.id);
                        heard = Instant::now();
                        silence = Some((heard, 0));
                    }
                    Output::Event(Event::MediaData(d)) if d.mid == sound => {
                        heard = Instant::now();
                        self.count.sound += 1;
                    }
                    Output::Event(Event::MediaData(d)) => {
                        if self.count.pictures == 0 {
                            tracing::info!("phone {}: the first picture", self.n);
                        }
                        // the first one of a call has nothing before it
                        let whole = d.contiguous || first;
                        first = false;
                        self.count.picture(Instant::now(), d.data.len(), whole);
                        if !whole {
                            // as a browser: after a hole only a key picture helps
                            let mut line = rtc.writer(d.mid).context("no line for the picture")?;
                            line.request_keyframe(None, KeyframeRequestKind::Pli)?;
                        }
                    }
                    Output::Event(_) => {}
                }
            };
            ensure!(rtc.is_alive(), "the call is over");
            let now = Instant::now();
            if silence.is_some() {
                ensure!(
                    self.count.pictures > 0 || now < self.give_up,
                    "connected, and no picture comes"
                );
                ensure!(now - heard < SOUND_STALL, "no sound for 4 s");
            } else {
                let limit = begin + CONNECT;
                let limit = match self.count.pictures {
                    0 => limit.min(self.give_up),
                    _ => limit,
                };
                ensure!(now < limit, "the call does not connect");
            }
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
                    Err(e) => tracing::debug!("phone {}: {e}", self.n),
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
