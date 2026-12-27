//! The in-hub WebRTC phone leg's test harness (intercom#42), shared by the test crates that drive
//! the REAL network task + phones-room thread with a str0m CLIENT over localhost
//! (`webrtc_leg_42.rs`, `webrtc_ice_grace_42.rs`). Each crate uses a part of it.
#![allow(dead_code)]

use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use intercom_hub::dante_guard::DanteGuard;
use intercom_hub::phone_access::PhoneAccess;
use intercom_hub::phone_pacing::{PacedRing, FRAME_48K, RING_CAP_FRAMES, RING_TARGET_FRAMES};
use intercom_hub::picture_leg::PictureFeed;
use intercom_hub::vban_io::JitterBuffer;
use intercom_hub::webrtc_http::{phone_router, PhoneApi};
use intercom_hub::webrtc_leg::{start_webrtc, WebrtcHandle, WebrtcLegConfig, WebrtcShared};
use intercom_hub::webrtc_room::{spawn_phones_room, PhonesRoom, RoomIo, RoomSlots};
use intercom_hub::webrtc_signal::RateLimiter;
use str0m::change::SdpAnswer;
use str0m::media::{Direction, Frequency, MediaKind, MediaTime};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc, RtcConfig};

pub const RATE: f64 = 48_000.0;
pub const BUS_HZ: f64 = 997.0;
pub const CLIENT_HZ: f64 = 1559.0;

pub fn goertzel_db(x: &[i16], freq: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq / RATE;
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    let len = x.len() as f64;
    for (i, &v) in x.iter().enumerate() {
        let hann = 1.0 - (2.0 * std::f64::consts::PI * i as f64 / len).cos();
        let s0 = f64::from(v) * hann + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    let amp = 2.0 * power.max(0.0).sqrt() / len;
    20.0 * (amp / 32768.0).max(1e-12).log10()
}

/// The levels of `freq` in the 50 ms pieces of a live phone's sound, quietest first. One
/// [`goertzel_db`] over a long stretch adds the tone up in phase, so sound that skipped (a starved
/// CI runner makes the room skip) can cancel a tone that plays at full level all the time.
fn piece_levels(x: &[i16], freq: f64) -> Vec<f64> {
    let mut db: Vec<f64> = x
        .as_chunks::<2400>()
        .0
        .iter()
        .map(|piece| goertzel_db(piece, freq))
        .collect();
    assert!(!db.is_empty(), "less than 50 ms of sound");
    db.sort_by(f64::total_cmp);
    db
}

/// The level four fifths of the pieces reach: a tone that is there all the time.
pub fn steady_db(x: &[i16], freq: f64) -> f64 {
    let db = piece_levels(x, freq);
    db[db.len() / 5]
}

/// The loudest piece: a tone that came through for a moment. The click of a skip in another tone
/// reads up to about -45 dB here.
pub fn loudest_db(x: &[i16], freq: f64) -> f64 {
    piece_levels(x, freq)[x.len() / 2400 - 1]
}

/// What the phone heard, for a failed assertion: per half second the bus tone's level and the plain
/// level of the sound.
pub fn heard_report(x: &[i16]) -> String {
    let mut out = format!("{} samples;", x.len());
    for w in x.as_chunks::<24_000>().0 {
        let power = w.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / w.len() as f64;
        out += &format!(
            " [tone {:.1} rms {:.1} dB]",
            steady_db(w, BUS_HZ),
            10.0 * (power / 32768.0f64.powi(2)).max(1e-12).log10(),
        );
    }
    out
}

pub fn tone(freq: f64, amp: f64, start: usize, n: usize) -> Vec<i16> {
    (start..start + n)
        .map(|i| (amp * (2.0 * std::f64::consts::PI * freq * i as f64 / RATE).sin()).round() as i16)
        .collect()
}

pub struct Hub {
    pub base: String,
    pub jitter: Arc<Mutex<Vec<JitterBuffer>>>,
    pub shared: Arc<WebrtcShared>,
    pub leg: WebrtcHandle,
}

/// The leg as `main.rs` starts it, minus the block loop: a thread pushes a bus tone into the ring
/// every 20 ms in its place.
pub async fn start_hub(max_phones: usize) -> Hub {
    start_hub_rated(max_phones, None).await
}

/// [`start_hub`] with the routes' own rate limiter (`None` = the production default).
pub async fn start_hub_rated(max_phones: usize, rate: Option<RateLimiter>) -> Hub {
    start_hub_with(max_phones, rate, None).await
}

/// [`start_hub_rated`] that lets in only the phones of `access` (intercom#115).
pub async fn start_hub_with(
    max_phones: usize,
    rate: Option<RateLimiter>,
    access: Option<PhoneAccess>,
) -> Hub {
    start_hub_picture(max_phones, rate, access, None).await
}

/// [`start_hub_with`] and a picture for the phones (intercom#103).
pub async fn start_hub_picture(
    max_phones: usize,
    rate: Option<RateLimiter>,
    access: Option<PhoneAccess>,
    picture: Option<PictureFeed>,
) -> Hub {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    let shared = Arc::new(WebrtcShared::new(
        format!("127.0.0.1:{port}"),
        vec![format!("127.0.0.1:{port}")],
        max_phones,
    ));
    let slots = Arc::new(RoomSlots::new(max_phones));
    let ring = Arc::new(Mutex::new(PacedRing::new(
        RING_TARGET_FRAMES,
        RING_CAP_FRAMES,
    )));
    let jitter = Arc::new(Mutex::new(vec![
        JitterBuffer::new(4096),
        JitterBuffer::phone_capture(8192, 2048, 48_000).with_min_channels(2),
    ]));
    let (handle, packets) = start_webrtc(WebrtcLegConfig {
        socket,
        host_ips: vec!["127.0.0.1".parse().unwrap()],
        max_phones,
        slots: slots.clone(),
        shared: shared.clone(),
        dante_guard: DanteGuard::new(None, vec![]),
        picture,
    })
    .unwrap();
    let room = PhonesRoom::new(RoomIo {
        bus: ring.clone(),
        slots,
        jitter: jitter.clone(),
        phones_id: 1,
        sink: packets,
        stats: shared.clone(),
    })
    .unwrap();
    spawn_phones_room(room).unwrap();
    std::thread::spawn(move || {
        let t0 = Instant::now();
        for k in 0..usize::MAX {
            let due = t0 + Duration::from_millis(20 * k as u64);
            if let Some(wait) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
            let block = tone(BUS_HZ, 8000.0, k * FRAME_48K, FRAME_48K);
            ring.lock().unwrap().push_at(&block, Instant::now());
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let leg = handle.clone();
    tokio::spawn(async move {
        let api = match rate {
            Some(r) => PhoneApi::with_rate(Some(handle), r),
            None => PhoneApi::new(Some(handle)),
        }
        .with_access(access);
        // With the peer address, as the hub's own accept loop hands it to the routes.
        axum::serve(
            listener,
            phone_router(api).into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    Hub {
        base: format!("http://{addr}"),
        jitter,
        shared,
        leg,
    }
}

pub struct ClientRun {
    /// Each sound packet's arrival and its own time in seconds.
    pub sound: Vec<(Instant, f64)>,
    pub connected: bool,
    pub received: Vec<i16>,
    /// Of `received`, the samples that arrived inside the gap (an uplink-only gap).
    pub received_in_gap: usize,
}

/// The offer of a phone that never connects.
pub fn bare_offer() -> String {
    let mut rtc: Rtc = RtcConfig::new()
        .clear_codecs()
        .enable_opus(true, false)
        .build(Instant::now());
    let mut api = rtc.sdp_api();
    api.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
    api.apply().unwrap().0.to_sdp_string()
}

/// A str0m phone: offer (sendrecv audio), POST it, apply the answer, then send a tone and collect
/// what comes back for `run_for`.
pub fn run_client(
    base: String,
    display: &str,
    run_for: Duration,
    stop: Arc<AtomicBool>,
) -> (String, ClientRun) {
    run_client_with(ClientOpts {
        base,
        display: display.to_string(),
        replaces: None,
        extra_candidates: Vec::new(),
        run_for,
        stop,
        id_out: Arc::new(Mutex::new(None)),
        ..Default::default()
    })
}

/// How a test phone offers.
#[derive(Default)]
pub struct ClientOpts {
    pub base: String,
    pub display: String,
    /// The id of this phone's previous session (a reconnect).
    pub replaces: Option<String>,
    /// Extra `a=candidate:` lines added to the offer (addresses that are not the phone's).
    pub extra_candidates: Vec<String>,
    pub run_for: Duration,
    pub stop: Arc<AtomicBool>,
    /// The phone's id, as soon as the hub answered.
    pub id_out: Arc<Mutex<Option<String>>>,
    /// Arrive as a phone through cloudflared -> the box's nginx with this CF-Connecting-IP.
    pub client_ip: Option<String>,
    /// Retry a 429 / 503 every 300 ms until this long has passed (the page's backoff); none =
    /// the first answer must be 200.
    pub retry_for: Option<Duration>,
    /// Retry like the page (1, 2, 4, 4 ... s, no jitter: the worst case) instead of every 300 ms.
    pub pwa_backoff: bool,
    /// A radio gap (intercom#42, the 29.11. drops): starting this long after the phone connected,
    /// for the second duration, nothing it sends leaves and nothing sent to it arrives. Its ICE
    /// agent keeps running, so its checks resume after the gap.
    pub gap: Option<(Duration, Duration)>,
    /// The gap loses only what the phone SENDS (its checks and its mic); what the hub sends still
    /// arrives. The 29.11. shape: the page's 4 s media watchdog never fired, so the phones kept
    /// hearing the room while their checks went missing.
    pub gap_uplink_only: bool,
    /// The offer's `away` object (intercom#36: why the page was gone), sent as given.
    pub away: Option<serde_json::Value>,
    /// The offer's `last_page` object (intercom#36: how the phone's old page ended), sent as given.
    pub last_page: Option<serde_json::Value>,
    /// Take the picture too: each one that arrives whole, with its time (intercom#103).
    pub picture: Option<Pictures>,
    /// The capacity of the line to this phone, bits a second, 0 = no limit. What does not fit waits
    /// up to [`LINE_QUEUE`] as in a router's queue, the rest is lost.
    pub line: Arc<AtomicU64>,
}

/// The pictures a phone got, with their times.
pub type Pictures = Arc<Mutex<Vec<(Instant, Vec<u8>)>>>;

/// The queue of a phone's line.
const LINE_QUEUE: Duration = Duration::from_millis(300);

pub fn run_client_with(o: ClientOpts) -> (String, ClientRun) {
    let ClientOpts {
        base,
        display,
        replaces,
        extra_candidates,
        run_for,
        stop,
        id_out,
        client_ip,
        retry_for,
        pwa_backoff,
        gap,
        gap_uplink_only,
        away,
        last_page,
        picture,
        line,
    } = o;
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let local = socket.local_addr().unwrap();
    let mut rtc: Rtc = RtcConfig::new()
        .clear_codecs()
        .enable_opus(true, false)
        .enable_h264(picture.is_some())
        .build(Instant::now());
    rtc.add_local_candidate(Candidate::host(local, "udp").unwrap());
    let mut api = rtc.sdp_api();
    let mid = api.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
    if picture.is_some() {
        api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
    }
    let (offer, pending) = api.apply().unwrap();
    let mut sdp = offer.to_sdp_string();
    if !extra_candidates.is_empty() {
        let at = sdp.find("a=ice-pwd:").expect("an ice-pwd line");
        let eol = at + sdp[at..].find("\r\n").expect("CRLF") + 2;
        let lines: String = extra_candidates
            .iter()
            .map(|c| format!("{c}\r\n"))
            .collect();
        sdp.insert_str(eol, &lines);
    }
    let mut body = serde_json::json!({ "sdp": sdp, "display": display });
    if let Some(r) = replaces {
        body["replaces"] = serde_json::json!(r);
    }
    if let Some(a) = away {
        body["away"] = a;
    }
    if let Some(p) = last_page {
        body["last_page"] = p;
    }
    let url = format!("{base}/api/phone/offer");
    let deadline = Instant::now() + retry_for.unwrap_or_default();
    let mut attempts = 0u32;
    let resp = loop {
        let r = reqwest::blocking_post(&url, &body, client_ip.as_deref());
        if r.0 == 200 || Instant::now() >= deadline || !matches!(r.0, 429 | 503) {
            break r;
        }
        // The page's own backoff (1 -> 2 -> 4 s cap) or a quick 300 ms one.
        std::thread::sleep(if pwa_backoff {
            let d = Duration::from_secs(1u64 << attempts.min(2));
            attempts += 1;
            d
        } else {
            Duration::from_millis(300)
        });
    };
    assert_eq!(resp.0, 200, "offer answered: {}", resp.1);
    let v: serde_json::Value = serde_json::from_str(&resp.1).unwrap();
    let id = v["id"].as_str().unwrap().to_string();
    *id_out.lock().unwrap() = Some(id.clone());
    let answer = SdpAnswer::from_sdp_string(v["sdp"].as_str().unwrap()).unwrap();
    rtc.sdp_api().accept_answer(pending, answer).unwrap();

    let mut enc =
        opus::Encoder::new(48_000, opus::Channels::Mono, opus::Application::Voip).unwrap();
    let mut dec = opus::Decoder::new(48_000, opus::Channels::Mono).unwrap();
    let mut run = ClientRun {
        sound: Vec::new(),
        connected: false,
        received: Vec::new(),
        received_in_gap: 0,
    };
    let mut buf = vec![0u8; 2048];
    let mut frame = vec![0i16; 5760];
    let mut waiting = std::collections::VecDeque::new();
    let mut line_free = Instant::now();
    let t0 = Instant::now();
    let mut sent_frames = 0usize;
    let mut send_start: Option<Instant> = None;
    let mut connected_at: Option<Instant> = None;
    let in_gap = |connected_at: Option<Instant>| match (connected_at, gap) {
        (Some(c), Some((after, len))) => {
            let e = c.elapsed();
            e >= after && e < after + len
        }
        _ => false,
    };
    while t0.elapsed() < run_for && !stop.load(Ordering::Relaxed) {
        // Send a 20 ms tone frame whenever one is due, once connected.
        if let Some(start) = send_start {
            while start + Duration::from_millis(20 * sent_frames as u64) <= Instant::now() {
                let pcm = tone(CLIENT_HZ, 8000.0, sent_frames * FRAME_48K, FRAME_48K);
                let mut pkt = vec![0u8; 1275];
                let n = enc.encode(&pcm, &mut pkt).unwrap();
                pkt.truncate(n);
                let writer = rtc.writer(mid).unwrap();
                let pt = writer.payload_params().next().map(|p| p.pt()).unwrap();
                let t =
                    MediaTime::new((sent_frames * FRAME_48K) as u64, Frequency::FORTY_EIGHT_KHZ);
                writer.write(pt, Instant::now(), t, pkt).unwrap();
                sent_frames += 1;
            }
        }
        let timeout = loop {
            match rtc.poll_output().unwrap() {
                Output::Timeout(t) => break t,
                Output::Transmit(t) => {
                    if !in_gap(connected_at) {
                        socket.send_to(&t.contents, t.destination).unwrap();
                    }
                }
                Output::Event(Event::Connected) => {
                    run.connected = true;
                    connected_at = Some(Instant::now());
                    send_start = Some(Instant::now());
                }
                Output::Event(Event::MediaData(d)) if d.mid != mid => {
                    let got = picture.as_ref().expect("a picture line was offered");
                    got.lock().unwrap().push((Instant::now(), d.data.to_vec()));
                }
                Output::Event(Event::MediaData(d)) => {
                    let n = dec.decode(&d.data, &mut frame, false).unwrap();
                    run.received.extend_from_slice(&frame[..n]);
                    run.sound.push((Instant::now(), d.time.as_seconds()));
                    if in_gap(connected_at) {
                        run.received_in_gap += n;
                    }
                }
                Output::Event(_) => {}
            }
        };
        let wait = timeout
            .saturating_duration_since(Instant::now())
            .clamp(Duration::from_millis(1), Duration::from_millis(5));
        // what came through the line by now
        while waiting
            .front()
            .is_some_and(|(at, _, _)| *at <= Instant::now())
        {
            let (_, data, source): (Instant, Vec<u8>, _) = waiting.pop_front().unwrap();
            let receive = Receive {
                proto: Protocol::Udp,
                source,
                destination: local,
                contents: data[..].try_into().unwrap(),
            };
            rtc.handle_input(Input::Receive(Instant::now(), receive))
                .unwrap();
        }
        let wait = match waiting.front() {
            Some((at, _, _)) => wait.min(
                at.saturating_duration_since(Instant::now())
                    .max(Duration::from_micros(100)),
            ),
            None => wait,
        };
        socket.set_read_timeout(Some(wait)).unwrap();
        match socket.recv_from(&mut buf) {
            Ok((n, from)) if line.load(Ordering::Relaxed) > 0 => {
                let now = Instant::now();
                let takes = n as f64 * 8.0 / line.load(Ordering::Relaxed) as f64;
                let at = line_free.max(now) + Duration::from_secs_f64(takes);
                if at - now < LINE_QUEUE {
                    line_free = at;
                    waiting.push_back((at, buf[..n].to_vec(), from));
                }
                rtc.handle_input(Input::Timeout(now)).unwrap();
            }
            // Lost in the gap: the phone never sees it.
            Ok(_) if !gap_uplink_only && in_gap(connected_at) => {
                rtc.handle_input(Input::Timeout(Instant::now())).unwrap()
            }
            Ok((n, from)) => {
                let input = Input::Receive(
                    Instant::now(),
                    Receive {
                        proto: Protocol::Udp,
                        source: from,
                        destination: local,
                        contents: buf[..n].try_into().unwrap(),
                    },
                );
                rtc.handle_input(input).unwrap();
            }
            Err(_) => rtc.handle_input(Input::Timeout(Instant::now())).unwrap(),
        }
    }
    (id, run)
}

/// A tiny blocking HTTP client over reqwest's async one (the hub's own dependency).
pub mod reqwest {
    pub fn blocking_post(url: &str, body: &serde_json::Value, cf: Option<&str>) -> (u16, String) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut req = ::reqwest::Client::new().post(url).json(body);
            if let Some(cf) = cf {
                // As cloudflared -> the box's nginx -> the hub delivers a phone.
                req = req
                    .header("x-forwarded-for", "127.0.0.1")
                    .header("cf-connecting-ip", cf);
            }
            let r = req.send().await.unwrap();
            let s = r.status().as_u16();
            (s, r.text().await.unwrap())
        })
    }
}

pub async fn post(url: &str, body: serde_json::Value) -> (u16, serde_json::Value) {
    let r = ::reqwest::Client::new()
        .post(url)
        .json(&body)
        .send()
        .await
        .unwrap();
    let s = r.status().as_u16();
    let text = r.text().await.unwrap();
    (
        s,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::Null),
    )
}

pub async fn wait_for(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
