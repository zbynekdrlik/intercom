//! The interkom phone PWA (issue 1345, the owner's 25.9.2026 phone UX), on Leptos since intercom#48
//! phase B: the port of the hand-written `web/app.js`, behaviour for behaviour.
//!
//! Opening the link CONNECTS at once: the page opens its audio session with the hub with the mic
//! OFF; there is no connect button. The screen answers three questions with LIVE data: am I
//! connected (the connection bar, auto-reconnect with a capped backoff), does the cutter's voice
//! arrive (a WebAudio meter on the received room audio), do they hear me (one huge mic toggle with
//! a live meter of my own mic). The mic permission is asked only on the first mic ON.
//!
//! intercom#42: the hub ITSELF is the WebRTC endpoint, the page a native `RTCPeerConnection`: ONE
//! sendrecv offer with an empty audio sender, POSTed after ICE gathering (3 s at most) as
//! `POST /api/phone/offer`; mic ON = `replaceTrack`, OFF = `track.enabled = false`, never a
//! renegotiation; the name goes to `POST /api/phone/<id>/display`; leaving is
//! `DELETE /api/phone/<id>`. intercom#36 (owner 6.12.2026): a screen wake lock while connected,
//! the Media Session says "playing", and a session lost for LOST_LAYER_DELAY_MS turns the screen
//! red with one two-tone alarm.
//!
//! The page NEVER writes to the console: every failure is visible page state. The plain decisions
//! and texts are `phone_logic` (host tests); this module is the browser half:
//!
//! - `mod.rs`: [`Phone`] (the page's state + its signals), the session, the watchdogs, boot;
//! - `audio.rs`: the meters, the room audio + the autoplay unlock, the alarm, the mic;
//! - `picture.rs`: the call's picture, fullscreen, the iPhone native player;
//! - `away.rs`: why the page was gone (intercom#36): the network listeners, the last sign of
//!   life for a reload;
//! - `system.rs`: wake lock, Media Session, the hub poll, the version, coming back, the E2E hooks;
//! - `view.rs`: the components ([`PhonePage`], [`PhoneView`]) and the page's signals.

mod audio;
mod away;
mod picture;
mod system;
mod view;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AbortController, MediaStreamTrack, RtcIceGatheringState, RtcPeerConnection,
    RtcPeerConnectionState, RtcRtpTransceiverDirection, RtcRtpTransceiverInit, RtcSdpType,
    RtcSessionDescriptionInit, RtcTrackEvent,
};

pub use audio::MeterState;
pub use view::{Act, PhonePage, PhoneRefs, PhoneUi, PhoneView};

use crate::js;
use crate::net;
use crate::phone_away::{Away, PageLife, Trigger};
use crate::phone_logic::{
    access_body, bring_body, countdown_text, media_check, offer_body_with_reports, other_hubs,
    parse_access, parse_brought, parse_offer_answer, parse_voucher, reconnect_delay_ms,
    relay_forced, usable_ice_servers, Access, Conn, MediaCheck, MediaSeen, ACCESS_POLL_MS,
    ANSWER_TIMEOUT_MS, CONNECT_TIMEOUT_MS, HUB_SILENT, ICE_FETCH_TIMEOUT_MS, ICE_GATHER_MAX_MS,
    ICE_GRACE_MS, NAME_FIRST, NO_COOKIES, NO_COOKIES_AFTER, OTHER_HUB_TIMEOUT_MS, REFUSED_HINT,
};
use crate::phone_logic::{decoded_pictures, inbound_audio_packets, StatEntry};

/// One session's PeerConnection and the handlers it holds (removed at teardown, so a closed
/// session's events never reach the page).
struct Session {
    pc: RtcPeerConnection,
    /// Kept alive with the session: the JS side calls them until `detach`.
    _handlers: Vec<Closure<dyn FnMut(web_sys::Event)>>,
}

impl Session {
    fn detach(&self) {
        self.pc.set_ontrack(None);
        self.pc.set_onconnectionstatechange(None);
        self.pc.set_onicegatheringstatechange(None);
    }
}

/// The session bookkeeping of the old page's top-level `let`s.
#[derive(Default)]
struct SessionState {
    /// Session generation: a callback from an older session is ignored.
    gen: u32,
    /// The PeerConnection is up (`connectionState` "connected").
    media_up: bool,
    /// The mic track the current PeerConnection carries.
    sent_track: Option<MediaStreamTrack>,
    reconnect_attempt: u32,
    reconnect_timer: Option<TimeoutHandle>,
    /// When the scheduled retry fires (`Date.now()` ms; 0 = none).
    reconnect_at: f64,
    watchdog_timer: Option<TimeoutHandle>,
    ice_timer: Option<TimeoutHandle>,
    session: Option<Session>,
    /// Handlers of torn-down sessions, dropped at the next session's start (never while one of
    /// them may still be running: a teardown often happens inside a session's own handler).
    retired: Vec<Session>,
    /// A session exists (starting or up) from `start_session` until `teardown_session`.
    session_live: bool,
    /// The id the hub gave the current session.
    phone_id: Option<String>,
    /// The id of this page's last session that really CONNECTED: the next offer's `replaces`.
    last_phone_id: Option<String>,
    /// The media watchdog's last mark.
    media_seen: Option<MediaSeen>,
    /// Counts this page's messages about its visibility (`tell_page`).
    page_seq: u32,
}

/// The phone page: its state (the old `app.js` globals) and the signals its view shows.
pub struct Phone {
    pub ui: PhoneUi,
    pub refs: PhoneRefs,
    /// The connection state (`data-state` of the bar), read synchronously by the logic.
    conn: Cell<Conn>,
    s: RefCell<SessionState>,
    a: RefCell<audio::AudioState>,
    p: RefCell<picture::PictureState>,
    y: RefCell<system::SystemState>,
    /// Why the page was gone (intercom#36): reported with the reconnect's offer.
    away: RefCell<Away>,
    /// How the page before this one ended; goes with the offers until one connects.
    last_page: RefCell<Option<PageLife>>,
}

impl Phone {
    /// A page over its signals and elements; nothing starts until [`Phone::boot`].
    pub fn new(ui: PhoneUi, refs: PhoneRefs) -> Rc<Phone> {
        Rc::new(Phone {
            ui,
            refs,
            conn: Cell::new(Conn::Connecting),
            s: RefCell::new(SessionState::default()),
            a: RefCell::new(audio::AudioState::default()),
            p: RefCell::new(picture::PictureState::default()),
            y: RefCell::new(system::SystemState::default()),
            away: RefCell::new(Away::default()),
            last_page: RefCell::new(None),
        })
    }

    /// The connection state.
    pub fn conn(&self) -> Conn {
        self.conn.get()
    }

    /// Start everything: the listeners and timers the old script set up at load, then its boot
    /// (`setMicUi("off")`, the name, the incoming meter, the name sheet when no name is stored,
    /// the session, the version, the hub poll).
    pub fn boot(self: &Rc<Self>) {
        self.install_listeners();
        self.install_timers();
        self.install_hooks();
        self.register_service_worker();
        self.set_mic_ui(crate::phone_logic::Mic::Off);
        self.show_name();
        self.paint_meter(audio::Which::In, crate::phone_logic::SILENCE_DB);
        self.note_reload(); // a page that comes back after a reload / an iOS kill (intercom#36)
        if js::load(crate::phone_logic::NAME_KEY).is_empty() {
            self.open_name_sheet(); // asked once; only a phone the cutter must approve waits for it
        }
        self.start_session(); // auto-join, receive-only, mic OFF
        self.refresh_version();
        self.poll_hub();
    }

    // ---- 1. The connection indicator -------------------------------------------------------

    /// The bar's state and detail; every change also re-renders the mic hint and runs the
    /// connected / lost side effects (`onConnChange`).
    pub fn set_conn(self: &Rc<Self>, state: Conn, detail: &str) {
        let was = self.conn.replace(state);
        self.ui.conn.set(state);
        self.ui.conn_detail.set(detail.to_owned());
        self.render_mic_hint();
        self.on_conn_change(was, state);
    }

    // ---- The session (auto-join, reconnect with backoff) ---------------------------------------

    /// The live PeerConnection (the media watchdog, the mic and the E2E read it).
    pub fn current_pc(&self) -> Option<RtcPeerConnection> {
        self.s.borrow().session.as_ref().map(|x| x.pc.clone())
    }

    /// The short id (as in the hub's log) of the last session that connected.
    fn last_short_id(&self) -> Option<String> {
        let s = self.s.borrow();
        s.last_phone_id.as_ref()?.get(..8).map(str::to_owned)
    }

    /// The session's generation now.
    fn gen(&self) -> u32 {
        self.s.borrow().gen
    }

    /// Start (or restart) the session: at boot, by the reconnect timer, and on "come back".
    pub fn start_session(self: &Rc<Self>) {
        let (my, attempt, old_timer) = {
            let mut s = self.s.borrow_mut();
            s.session_live = true;
            let t = s.reconnect_timer.take();
            s.reconnect_at = 0.0;
            s.gen = s.gen.wrapping_add(1);
            s.media_up = false;
            s.sent_track = None;
            s.retired.clear();
            (s.gen, s.reconnect_attempt, t)
        };
        if let Some(t) = old_timer {
            t.clear();
        }
        if attempt > 0 {
            self.set_conn(Conn::Reconnecting, "skúšam…");
        } else {
            self.set_conn(Conn::Connecting, "");
        }
        let me = self.clone();
        let watchdog = set_timeout_with_handle(
            move || {
                let stale = {
                    let s = me.s.borrow();
                    my == s.gen && !s.media_up
                };
                if stale {
                    me.lose(Trigger::ConnectTimeout);
                }
            },
            Duration::from_millis(CONNECT_TIMEOUT_MS),
        )
        .ok();
        if let Some(old) = std::mem::replace(&mut self.s.borrow_mut().watchdog_timer, watchdog) {
            old.clear();
        }
        // The TURN servers first (issue 1453), bounded; any failure starts anyway.
        let me = self.clone();
        spawn_local(async move {
            // The cutter's approval beside it (intercom#115), so a phone on his list loses no time.
            let (ice, access) = futures::future::join(fetch_ice_servers(), ask_access(true)).await;
            if my != me.gen() {
                return;
            }
            match access {
                // No answer: the offer meets the same hub and says what is wrong.
                None | Some((Access::Approved, _)) => me.start_native(my, ice).await,
                Some((other, hubs)) => me.wait_to_join(my, other, &hubs).await,
            }
        });
    }

    /// The hub does not let this phone in yet: an approval at another venue's hub in `hubs` counts,
    /// else the cutter is asked.
    async fn wait_to_join(self: &Rc<Self>, my: u32, first: Access, hubs: &[String]) {
        let watchdog = self.s.borrow_mut().watchdog_timer.take();
        if let Some(t) = watchdog {
            t.clear();
        }
        let mut answer = Some(first);
        if !hubs.is_empty() {
            let name = bring_voucher(hubs).await;
            if my != self.gen() {
                return;
            }
            if let Some(name) = name {
                self.adopt_name(&name);
                return self.start_session();
            }
            answer = ask_access(false).await.map(|(state, _)| state);
            if my != self.gen() {
                return;
            }
        }
        self.wait_for_the_cutter(my, answer).await;
    }

    /// Show what the phone waits for and ask until the cutter answered: after his yes the session
    /// starts by itself, after his no the page stops asking until it is opened again.
    async fn wait_for_the_cutter(self: &Rc<Self>, my: u32, first: Option<Access>) {
        let mut answer = first;
        let mut without_key = 0;
        loop {
            without_key = if answer == Some(Access::New) {
                without_key + 1
            } else {
                0
            };
            match answer {
                Some(Access::Approved) => return self.start_session(),
                Some(Access::Denied) => {
                    self.s.borrow_mut().session_live = false;
                    return self.set_conn(Conn::Refused, REFUSED_HINT);
                }
                Some(Access::Name) => {
                    if self.conn() != Conn::Waiting && !self.ui.name_sheet_open.get_untracked() {
                        self.open_name_sheet();
                    }
                    self.set_conn(Conn::Waiting, NAME_FIRST);
                }
                Some(Access::New) if without_key >= NO_COOKIES_AFTER => {
                    self.set_conn(Conn::Waiting, NO_COOKIES);
                }
                Some(Access::Waiting | Access::New) => self.set_conn(Conn::Waiting, ""),
                None => self.set_conn(Conn::Connecting, HUB_SILENT),
            }
            js::sleep(ACCESS_POLL_MS).await;
            if my != self.gen() {
                return;
            }
            answer = ask_access(false).await.map(|(state, _)| state);
            if my != self.gen() {
                return;
            }
        }
    }

    /// The native session: the hub itself is the WebRTC endpoint (intercom#42).
    async fn start_native(self: &Rc<Self>, my: u32, ice: Option<JsValue>) {
        let Ok(pc) = RtcPeerConnection::new_with_configuration(&pc_config(ice).unchecked_into())
        else {
            self.lose(Trigger::PcFailed);
            return;
        };
        // ONE sendrecv audio transceiver from the start: the mic goes on its sender later (or at
        // once when it was already granted: a reconnect keeps the mic state, no second prompt).
        let init = RtcRtpTransceiverInit::new();
        init.set_direction(RtcRtpTransceiverDirection::Sendrecv);
        let tr = pc.add_transceiver_with_str_and_init("audio", &init);
        if let Some((track, on)) = self.mic_for_offer() {
            track.set_enabled(on);
            js::ignore(&tr.sender().replace_track(Some(&track)));
            self.s.borrow_mut().sent_track = Some(track);
        }
        // The picture beside it (intercom#103); a hub without one refuses this line of the offer.
        let init = RtcRtpTransceiverInit::new();
        init.set_direction(RtcRtpTransceiverDirection::Recvonly);
        pc.add_transceiver_with_str_and_init("video", &init);
        let mut handlers: Vec<Closure<dyn FnMut(web_sys::Event)>> = Vec::new();
        let me = self.clone();
        let on_track = Closure::<dyn FnMut(web_sys::Event)>::new(move |e: web_sys::Event| {
            let Ok(e) = e.dyn_into::<RtcTrackEvent>() else {
                return;
            };
            let track = e.track();
            if my != me.gen() {
                return;
            }
            match track.kind().as_str() {
                "audio" => me.attach_remote(track),
                _ => me.attach_picture(&track),
            }
        });
        pc.set_ontrack(Some(on_track.as_ref().unchecked_ref()));
        handlers.push(on_track);
        let me = self.clone();
        let pc_state = pc.clone();
        let on_state = Closure::<dyn FnMut(web_sys::Event)>::new(move |_e: web_sys::Event| {
            if my != me.gen() {
                return;
            }
            me.on_pc_state(my, pc_state.connection_state());
        });
        pc.set_onconnectionstatechange(Some(on_state.as_ref().unchecked_ref()));
        handlers.push(on_state);
        // The gathering's end (or ICE_GATHER_MAX_MS): a promise its handler resolves.
        let (gathered, on_gather) = gathering_done(&pc);
        handlers.push(on_gather);
        self.s.borrow_mut().session = Some(Session {
            pc: pc.clone(),
            _handlers: handlers,
        });
        if self.offer(my, &pc, gathered).await.is_err() && my == self.gen() {
            self.lose(Trigger::OfferFailed);
        }
    }

    /// A state change of the current session's PeerConnection.
    fn on_pc_state(self: &Rc<Self>, my: u32, state: RtcPeerConnectionState) {
        match state {
            RtcPeerConnectionState::Connected => {
                let ice = {
                    let mut s = self.s.borrow_mut();
                    if let Some(id) = s.phone_id.clone() {
                        s.last_phone_id = Some(id);
                    }
                    s.media_up = true;
                    s.ice_timer.take()
                };
                if let Some(t) = ice {
                    t.clear();
                }
                self.away.borrow_mut().end(); // back: the episode went with this offer
                self.last_page.borrow_mut().take(); // so did how the old page ended
                self.on_connected();
                self.store_alive();
            }
            RtcPeerConnectionState::Failed | RtcPeerConnectionState::Closed => {
                self.lose(Trigger::PcFailed);
            }
            RtcPeerConnectionState::Disconnected => {
                self.set_conn(Conn::Connecting, "sieť sa zasekla…");
                let me = self.clone();
                let timer = set_timeout_with_handle(
                    move || {
                        if my == me.gen() {
                            me.lose(Trigger::IceGrace);
                        }
                    },
                    Duration::from_millis(ICE_GRACE_MS),
                )
                .ok();
                if let Some(old) = std::mem::replace(&mut self.s.borrow_mut().ice_timer, timer) {
                    old.clear();
                }
            }
            _ => {}
        }
    }

    /// The offer: create it, wait for the gathering, POST it, apply the answer. `Err` = rebuild
    /// (when the session is still the current one).
    async fn offer(
        self: &Rc<Self>,
        my: u32,
        pc: &RtcPeerConnection,
        gathered: js_sys::Promise,
    ) -> Result<(), ()> {
        let offer = JsFuture::from(pc.create_offer()).await.map_err(|_| ())?;
        let offer: RtcSessionDescriptionInit = offer.unchecked_into();
        JsFuture::from(pc.set_local_description(&offer))
            .await
            .map_err(|_| ())?;
        let _ = JsFuture::from(gathered).await;
        if my != self.gen() {
            return Ok(());
        }
        let sdp = pc.local_description().map(|d| d.sdp()).unwrap_or_default();
        let replaces = self.s.borrow().last_phone_id.clone();
        let net_type = away::net_type();
        let away = self.away.borrow().report(js::now(), net_type.as_deref());
        let last_page = self
            .last_page
            .borrow()
            .as_ref()
            .and_then(|p| p.report(js::now()));
        let body = offer_body_with_reports(
            &sdp,
            &self.display_name(),
            replaces.as_deref(),
            away.as_ref(),
            last_page.as_ref(),
        );
        let answer = post_offer(&body).await;
        if my != self.gen() {
            // This session was torn down while the answer was on its way: the hub holds a slot
            // for it, so free it (app.js did so when the teardown landed while it read the body;
            // the body is read inside `post_offer` here, so this covers that window and the
            // request's own).
            if let Some((id, _)) = answer.ok().and_then(|a| parse_offer_answer(&a)) {
                leave_hub(&id, Leave::GaveUp);
            }
            return Ok(());
        }
        if answer.is_err() {
            // The hub did not take this session's offer: counted while the page is visible
            // (intercom#36); a torn-down session's answer returned above, never counted.
            self.away
                .borrow_mut()
                .offer_failed(js::now(), js::page_visible());
        }
        let (id, sdp) = parse_offer_answer(&answer?).ok_or(())?;
        self.s.borrow_mut().phone_id = Some(id);
        let remote = RtcSessionDescriptionInit::new(RtcSdpType::Answer);
        remote.set_sdp(&sdp);
        JsFuture::from(pc.set_remote_description(&remote))
            .await
            .map_err(|_| ())?;
        Ok(())
    }

    /// Drop the current session silently: bump the generation first so none of its callbacks act.
    pub fn teardown_session(self: &Rc<Self>) {
        let (timers, id) = {
            let mut s = self.s.borrow_mut();
            s.session_live = false;
            s.gen = s.gen.wrapping_add(1);
            let timers = [s.watchdog_timer.take(), s.ice_timer.take()];
            if let Some(session) = s.session.take() {
                session.detach();
                session.pc.close();
                s.retired.push(session);
            }
            s.media_up = false;
            s.sent_track = None;
            (timers, s.phone_id.take())
        };
        for t in timers.into_iter().flatten() {
            t.clear();
        }
        if let Some(id) = id {
            leave_hub(&id, Leave::GaveUp);
        }
        // The old room track is dead: "čakám…", never a stale "ticho".
        self.set_meter_track(audio::Which::In, None);
        self.show_picture(false);
    }

    /// Tear down and retry after the capped, jittered backoff.
    pub fn schedule_reconnect(self: &Rc<Self>) {
        self.teardown_session();
        let delay = {
            let mut s = self.s.borrow_mut();
            let delay = reconnect_delay_ms(s.reconnect_attempt, js_sys::Math::random());
            s.reconnect_attempt = s.reconnect_attempt.saturating_add(1);
            s.reconnect_at = js::now() + delay;
            delay
        };
        self.render_reconnect_countdown();
        let me = self.clone();
        let timer = set_timeout_with_handle(
            move || me.start_session(),
            Duration::from_millis(delay as u64),
        )
        .ok();
        if let Some(old) = std::mem::replace(&mut self.s.borrow_mut().reconnect_timer, timer) {
            old.clear();
        }
    }

    /// The page saw its session lost (`trigger`): note it on the away episode (intercom#36), then
    /// tear down and retry after the backoff.
    pub fn lose(self: &Rc<Self>, trigger: Trigger) {
        self.away.borrow_mut().lost(js::now(), trigger);
        self.schedule_reconnect();
    }

    /// The bar's "ďalší pokus o N s" while a retry is scheduled.
    pub fn render_reconnect_countdown(self: &Rc<Self>) {
        let at = self.s.borrow().reconnect_at;
        if at == 0.0 {
            return;
        }
        self.set_conn(Conn::Reconnecting, &countdown_text(at, js::now()));
    }

    /// A reason to try right now (network back, page visible again, the red layer's tap)
    /// short-circuits the backoff.
    pub fn reconnect_now(self: &Rc<Self>) {
        if self.conn() == Conn::Connected {
            return;
        }
        {
            let s = self.s.borrow();
            if s.reconnect_timer.is_none() && s.session_live {
                return; // an attempt is already in flight
            }
        }
        self.away.borrow_mut().lost(js::now(), Trigger::PageReturn);
        self.teardown_session();
        self.start_session();
    }

    fn on_connected(self: &Rc<Self>) {
        let timers = {
            let mut s = self.s.borrow_mut();
            // The backoff resets only once the room audio really flows (check_media): a session
            // that comes up without media must not reconnect forever at the shortest delay.
            s.media_seen = Some(MediaSeen::new(js::now()));
            [s.watchdog_timer.take(), s.ice_timer.take()]
        };
        for t in timers.into_iter().flatten() {
            t.clear();
        }
        self.set_conn(Conn::Connected, "");
        // Always: the session may be built or healed in the background, and a gap may have eaten
        // the page's last message.
        self.tell_page();
    }

    /// Tell the hub whether the page is visible (intercom#36): a phone that locks its screen and
    /// never comes back is then explained. Told whenever the hub gave this session an id, also in
    /// an ICE gap (the session may heal). A lost message is sent again, with what holds by then;
    /// `seq` lets the hub ignore one that arrives late.
    fn tell_page(self: &Rc<Self>) {
        if self.phone_id().is_none() {
            return;
        }
        let seq = {
            let mut s = self.s.borrow_mut();
            s.page_seq += 1;
            s.page_seq
        };
        let me = self.clone();
        spawn_local(async move {
            for attempt in 0..PAGE_TELL_TRIES {
                if attempt > 0 {
                    js::sleep(PAGE_TELL_RETRY_MS).await;
                }
                if me.s.borrow().page_seq != seq {
                    return; // a newer message took over
                }
                let Some(id) = me.phone_id() else {
                    return;
                };
                if send_page_visible(&id, js::page_visible(), seq)
                    .await
                    .is_ok()
                {
                    return;
                }
            }
        });
    }

    // ---- The media watchdog (issue 36) -------------------------------------------------------

    /// Every MEDIA_CHECK_MS while connected: no new inbound packet for MEDIA_STALL_MS rebuilds.
    pub fn check_media(self: &Rc<Self>) {
        let Some(pc) = self.current_pc() else {
            return;
        };
        if !self.s.borrow().media_up || self.conn() != Conn::Connected {
            return;
        }
        let my = self.gen();
        let me = self.clone();
        spawn_local(async move {
            let Some(entries) = stats(&pc).await else {
                return; // a closed PeerConnection: its own state callbacks rebuild the session
            };
            {
                let s = me.s.borrow();
                if my != s.gen || !s.media_up {
                    return;
                }
            }
            me.picture_decoded(decoded_pictures(&entries));
            let now = js::now();
            let seen =
                me.s.borrow()
                    .media_seen
                    .unwrap_or_else(|| MediaSeen::new(0.0));
            match media_check(inbound_audio_packets(&entries), seen, now) {
                MediaCheck::Blind | MediaCheck::Waiting => {}
                MediaCheck::Moved {
                    seen,
                    reset_backoff,
                } => {
                    let mut s = me.s.borrow_mut();
                    if reset_backoff {
                        s.reconnect_attempt = 0; // the room audio flows: the backoff starts over
                    }
                    s.media_seen = Some(seen);
                }
                MediaCheck::Stalled => {
                    me.set_conn(Conn::Reconnecting, "zvuk sa zastavil…");
                    me.lose(Trigger::MediaStall);
                }
            }
        });
    }

    /// Whether the session is up with media (the resume check reads it).
    fn media_up(&self) -> bool {
        self.s.borrow().media_up
    }

    /// The current session's hub id, when the hub answered.
    fn phone_id(&self) -> Option<String> {
        self.s.borrow().phone_id.clone()
    }

    /// Forget the current id (the page is leaving and already told the hub).
    fn take_phone_id(&self) -> Option<String> {
        self.s.borrow_mut().phone_id.take()
    }
}

/// The PeerConnection's config: the hub's ICE servers when it minted some, and `?relay=1`
/// (test-only, exactly) = `iceTransportPolicy: "relay"` (the forced-relay E2E).
fn pc_config(ice: Option<JsValue>) -> js_sys::Object {
    let cfg = js_sys::Object::new();
    if let Some(servers) = ice {
        js::set(&cfg, "iceServers", &servers);
    }
    let search = web_sys::window()
        .and_then(|w| w.location().search().ok())
        .unwrap_or_default();
    if relay_forced(&search) {
        js::set(&cfg, "iceTransportPolicy", &JsValue::from_str("relay"));
    }
    cfg
}

/// A promise resolved when the PeerConnection's ICE gathering completed, or after
/// ICE_GATHER_MAX_MS with whatever candidates it has; and the handler that resolves it.
fn gathering_done(pc: &RtcPeerConnection) -> (js_sys::Promise, Closure<dyn FnMut(web_sys::Event)>) {
    let resolver: Rc<RefCell<Option<js_sys::Function>>> = Rc::new(RefCell::new(None));
    let slot = resolver.clone();
    let complete = pc.ice_gathering_state() == RtcIceGatheringState::Complete;
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        if complete {
            let _ = resolve.call0(&JsValue::NULL);
            return;
        }
        if let Some(w) = web_sys::window() {
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(
                &resolve,
                ICE_GATHER_MAX_MS as i32,
            );
        }
        *slot.borrow_mut() = Some(resolve);
    });
    let watched = pc.clone();
    let handler = Closure::<dyn FnMut(web_sys::Event)>::new(move |_e: web_sys::Event| {
        if watched.ice_gathering_state() == RtcIceGatheringState::Complete {
            if let Some(resolve) = resolver.borrow_mut().take() {
                let _ = resolve.call0(&JsValue::NULL);
            }
        }
    });
    pc.set_onicegatheringstatechange(Some(handler.as_ref().unchecked_ref()));
    (promise, handler)
}

/// The ICE servers the hub minted (issue 1453), bounded by ICE_FETCH_TIMEOUT_MS: `None` (the
/// browser's default) on "no TURN", a non-200, a network error, a timeout or a body that is not
/// JSON. Never logs.
async fn fetch_ice_servers() -> Option<JsValue> {
    let ctl = AbortController::new().ok();
    let timer = ctl.as_ref().and_then(|c| {
        let c = c.clone();
        set_timeout_with_handle(
            move || c.abort(),
            Duration::from_millis(ICE_FETCH_TIMEOUT_MS),
        )
        .ok()
    });
    let answer = net::fetch_plain(
        "/api/ice",
        &[("cache", JsValue::from_str("no-store"))],
        ctl.as_ref(),
    )
    .await;
    if let Some(t) = timer {
        t.clear();
    }
    let body = answer.ok().filter(|a| a.ok)?.text;
    let servers = usable_ice_servers(&body)?;
    let json = serde_json::to_string(&servers).ok()?;
    js_sys::JSON::parse(&json).ok()
}

/// `POST` bounded by `timeout_ms`; the body of a 2xx.
async fn post_within(timeout_ms: u64, url: &str, extra: &[(&str, JsValue)]) -> Option<String> {
    let ctl = AbortController::new().ok();
    let timer = ctl.as_ref().and_then(|c| {
        let c = c.clone();
        set_timeout_with_handle(move || c.abort(), Duration::from_millis(timeout_ms)).ok()
    });
    let mut init = vec![
        ("method", JsValue::from_str("POST")),
        ("cache", JsValue::from_str("no-store")),
    ];
    init.extend_from_slice(extra);
    let answer = net::fetch_plain(url, &init, ctl.as_ref()).await;
    if let Some(t) = timer {
        t.clear();
    }
    Some(answer.ok().filter(|a| a.ok)?.text)
}

/// [`post_within`] of a JSON body to the own hub.
async fn post_json(url: &str, body: &str) -> Option<String> {
    let extra = [
        ("headers", net::json_headers()),
        ("body", JsValue::from_str(body)),
    ];
    post_within(ICE_FETCH_TIMEOUT_MS, url, &extra).await
}

/// Whether the hub lets this phone join, and the other venues' hubs that may know it (only when
/// asked with `vouchers`, and then the cutter is not asked yet); `None` = no answer.
async fn ask_access(vouchers: bool) -> Option<(Access, Vec<String>)> {
    let body = access_body(&js::load(crate::phone_logic::NAME_KEY), vouchers);
    let answer = post_json("/api/phone/access", &body).await?;
    Some((parse_access(&answer)?, other_hubs(&answer)))
}

/// Get in by an approval at one of the other `hubs`: a voucher from there, handed to the own hub.
/// The phone's name when it worked. The request to the other hub is a simple one (no header, no
/// body), so the browser sends no preflight.
async fn bring_voucher(hubs: &[String]) -> Option<String> {
    for hub in hubs {
        let url = format!("{hub}/api/phone/voucher");
        let with_its_cookie = [("credentials", JsValue::from_str("include"))];
        let answer = post_within(OTHER_HUB_TIMEOUT_MS, &url, &with_its_cookie).await;
        let Some(voucher) = answer.as_deref().and_then(parse_voucher) else {
            continue;
        };
        let answer = post_json("/api/phone/voucher/bring", &bring_body(hub, &voucher)).await;
        if let Some(name) = answer.as_deref().and_then(parse_brought) {
            return Some(name);
        }
    }
    None
}

/// POST the offer, bounded by ANSWER_TIMEOUT_MS; `Ok(body)` only for a 2xx.
async fn post_offer(body: &str) -> Result<String, ()> {
    let ctl = AbortController::new().ok();
    let timer = ctl.as_ref().and_then(|c| {
        let c = c.clone();
        set_timeout_with_handle(move || c.abort(), Duration::from_millis(ANSWER_TIMEOUT_MS)).ok()
    });
    let answer = net::fetch_plain(
        "/api/phone/offer",
        &[
            ("method", JsValue::from_str("POST")),
            ("cache", JsValue::from_str("no-store")),
            ("headers", net::json_headers()),
            ("body", JsValue::from_str(body)),
        ],
        ctl.as_ref(),
    )
    .await;
    if let Some(t) = timer {
        t.clear();
    }
    match answer {
        Ok(a) if a.ok => Ok(a.text),
        _ => Err(()),
    }
}

/// How often one message about the page's visibility is tried, and the wait between.
const PAGE_TELL_TRIES: u32 = 3;
const PAGE_TELL_RETRY_MS: u64 = 2_000;

/// `POST /api/phone/<id>/page`; `Err` when the hub did not take it (no answer, or the tunnel's own).
async fn send_page_visible(id: &str, visible: bool, seq: u32) -> Result<(), ()> {
    let url = format!(
        "/api/phone/{}/page",
        String::from(js_sys::encode_uri_component(id))
    );
    let body = format!("{{\"visible\":{visible},\"seq\":{seq}}}");
    let init = [
        ("method", JsValue::from_str("POST")),
        ("headers", net::json_headers()),
        ("body", JsValue::from_str(&body)),
        ("keepalive", JsValue::TRUE),
    ];
    match net::fetch_plain(&url, &init, None).await {
        Ok(a) if a.ok => Ok(()),
        _ => Err(()),
    }
}

/// Why the page ends its session on the hub (intercom#36: the event report counts them apart).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leave {
    /// The page is closed.
    Closed,
    /// The session broke; the page tears it down and tries again.
    GaveUp,
}

/// Tell the hub a phone left (its slot frees at once). Best effort, never awaited.
fn leave_hub(id: &str, why: Leave) {
    let mut url = format!(
        "/api/phone/{}",
        String::from(js_sys::encode_uri_component(id))
    );
    if why == Leave::GaveUp {
        url.push_str("?gave_up=true");
    }
    net::fire(
        &url,
        &[
            ("method", JsValue::from_str("DELETE")),
            ("keepalive", JsValue::TRUE),
        ],
    );
}

/// The entries of the PeerConnection's stats; `None` when they fail (it is closed).
async fn stats(pc: &RtcPeerConnection) -> Option<Vec<StatEntry>> {
    let report = JsFuture::from(pc.get_stats()).await.ok()?;
    Some(system::stat_entries(&report))
}
