//! The phone page's system side (intercom#48 phase B): the wake lock, the Media Session and the
//! lost layer (intercom#36), the hub poll and the version, the name, coming back to the page, the
//! stats reader, the listeners and timers the old script installed at load, and the E2E hooks.

use std::rc::Rc;
use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::PageTransitionEvent;

use super::audio::resume_if_suspended;
use super::Phone;
use crate::js;
use crate::net::{fetch_plain, fire, json_headers};
use crate::phone_logic::{
    display_body, display_name, inbound_audio_packets, resume_keeps, returns_with_probe, room_text,
    version_text, Conn, StatEntry, COUNTDOWN_MS, DEFAULT_NAME, FREEZE_TICK_MS, HUB_POLL_MS,
    LOST_LAYER_DELAY_MS, MEDIA_CHECK_MS, NAME_KEY, RESUME_CHECK_MS, RESUME_PROBE_MS,
};

/// The system part of the old page's globals.
#[derive(Default)]
pub(super) struct SystemState {
    wake_lock: Option<JsValue>,
    wake_lock_pending: bool,
    lost_layer_timer: Option<TimeoutHandle>,
    media_session_wired: bool,
    /// One resume probe at a time (a return and a freeze tick together).
    probing: bool,
    hidden_at: f64,
    last_tick: f64,
    /// `pagehide` took the page down: the browser's own hide after it is no hidden phase.
    closed: bool,
}

/// The entries of a stats report (an `RTCStatsReport`, or the `Map` an E2E hands back), read through
/// `forEach`.
pub(super) fn stat_entries(report: &JsValue) -> Vec<StatEntry> {
    let mut entries: Vec<StatEntry> = Vec::new();
    let mut each = |v: JsValue, _k: JsValue| {
        entries.push(StatEntry {
            kind_type: js::get(&v, "type").as_string().unwrap_or_default(),
            kind: js::get(&v, "kind").as_string(),
            media_type: js::get(&v, "mediaType").as_string(),
            packets: js::get(&v, "packetsReceived").as_f64(),
            frames: js::get(&v, "framesDecoded").as_f64(),
        });
    };
    let map: &js_sys::Map = report.unchecked_ref();
    map.for_each(&mut each);
    entries
}

impl Phone {
    // ---- intercom#36: keep the phone awake, say "playing", warn on a loss ------------------------

    fn want_wake_lock(&self) -> bool {
        self.conn() == Conn::Connected && js::page_visible()
    }

    /// Hold a screen wake lock while connected and visible (the browser drops it when hidden).
    pub(super) fn acquire_wake_lock(self: &Rc<Self>) {
        {
            let y = self.y.borrow();
            if y.wake_lock.is_some() || y.wake_lock_pending {
                return;
            }
        }
        if !self.want_wake_lock() {
            return;
        }
        let wl = js::get(&js::navigator(), "wakeLock");
        if !wl.is_truthy() || !js::has_fn(&wl, "request") {
            return;
        }
        self.y.borrow_mut().wake_lock_pending = true;
        let request = js::call(&wl, "request", &[&JsValue::from_str("screen")]);
        let me = self.clone();
        spawn_local(async move {
            let lock = match request {
                Ok(p) => js::settle(p).await,
                Err(e) => Err(e),
            };
            me.y.borrow_mut().wake_lock_pending = false;
            let Ok(lock) = lock else {
                // refused (battery saver, no permission): the page keeps working, just not awake
                js::body_data("data-wake-lock", "refused");
                return;
            };
            if !me.want_wake_lock() {
                // the session dropped (or the page went away) while the request was out
                if let Ok(p) = js::call(&lock, "release", &[]) {
                    js::ignore(&p);
                }
                return;
            }
            me.y.borrow_mut().wake_lock = Some(lock.clone());
            js::body_data("data-wake-lock", "on");
            let me2 = me.clone();
            let held = lock.clone();
            let on_release = Closure::<dyn FnMut(JsValue)>::new(move |_e: JsValue| {
                // the browser releases it when the page is hidden; a return asks again
                {
                    let mut y = me2.y.borrow_mut();
                    if y.wake_lock.as_ref() == Some(&held) {
                        y.wake_lock = None;
                    }
                }
                js::body_data("data-wake-lock", "off");
            });
            let _ = js::call(
                &lock,
                "addEventListener",
                &[&JsValue::from_str("release"), on_release.as_ref()],
            );
            on_release.forget();
        });
    }

    fn release_wake_lock(&self) {
        let lock = self.y.borrow_mut().wake_lock.take();
        if let Some(lock) = lock {
            if let Ok(p) = js::call(&lock, "release", &[]) {
                js::ignore(&p);
            }
        }
        js::body_data("data-wake-lock", "off");
    }

    /// The Media Session: "playing" while connected (pause / stop from the lock screen just keep
    /// playing), "paused" otherwise.
    fn set_media_session(self: &Rc<Self>, playing: bool) {
        let ms = js::get(&js::navigator(), "mediaSession");
        if !ms.is_truthy() {
            return;
        }
        let window: JsValue = web_sys::window()
            .map(Into::into)
            .unwrap_or(JsValue::UNDEFINED);
        let meta_ctor = js::get(&window, "MediaMetadata");
        if playing && meta_ctor.is_function() {
            // set on every connect, so a rename reaches the lock screen too
            let init = js::object(&[
                ("title", JsValue::from_str("Interkom")),
                ("artist", JsValue::from_str(&self.display_name())),
            ]);
            if let Ok(meta) = js_sys::Reflect::construct(
                meta_ctor.unchecked_ref::<js_sys::Function>(),
                &js_sys::Array::of1(&init),
            ) {
                js::set(&ms, "metadata", &meta);
            }
        }
        let wire = {
            let mut y = self.y.borrow_mut();
            let wire = !y.media_session_wired && js::has_fn(&ms, "setActionHandler");
            if wire {
                y.media_session_wired = true;
            }
            wire
        };
        if wire {
            for action in ["pause", "stop"] {
                let me = self.clone();
                let handler = Closure::<dyn FnMut(JsValue)>::new(move |_d: JsValue| {
                    let has_src = me
                        .refs
                        .audio
                        .get_untracked()
                        .is_some_and(|a| a.src_object().is_some());
                    if has_src {
                        me.play_remote();
                    }
                });
                // an action this browser does not know: ignored
                let _ = js::call(
                    &ms,
                    "setActionHandler",
                    &[&JsValue::from_str(action), handler.as_ref()],
                );
                handler.forget();
            }
        }
        js::set(
            &ms,
            "playbackState",
            &JsValue::from_str(if playing { "playing" } else { "paused" }),
        );
        js::body_data(
            "data-media-session",
            if playing { "playing" } else { "paused" },
        );
    }

    /// The connected / lost side effects of a bar change.
    pub(super) fn on_conn_change(self: &Rc<Self>, was: Conn, state: Conn) {
        if state == Conn::Connected {
            if let Some(t) = self.y.borrow_mut().lost_layer_timer.take() {
                t.clear();
            }
            self.ui.lost_layer.set(false);
            self.acquire_wake_lock();
            self.set_media_session(true);
            return;
        }
        if matches!(state, Conn::Waiting | Conn::Refused) {
            // Not a lost connection: the cutter decides, so no red layer and no alarm.
            if let Some(t) = self.y.borrow_mut().lost_layer_timer.take() {
                t.clear();
            }
            self.ui.lost_layer.set(false);
        }
        self.set_media_session(false);
        self.release_wake_lock(); // held only while connected: a dead page never keeps it awake
        if was == Conn::Connected
            && state != Conn::Waiting
            && self.y.borrow().lost_layer_timer.is_none()
        {
            let me = self.clone();
            let timer = set_timeout_with_handle(
                move || {
                    me.y.borrow_mut().lost_layer_timer = None;
                    if me.conn() == Conn::Connected {
                        return;
                    }
                    me.ui.lost_layer.set(true);
                    me.play_lost_alarm();
                },
                Duration::from_millis(LOST_LAYER_DELAY_MS),
            )
            .ok();
            self.y.borrow_mut().lost_layer_timer = timer;
        }
    }

    // ---- The name (asked once, remembered) ---------------------------------------------------

    /// The name offered and shown.
    pub fn display_name(&self) -> String {
        display_name(&js::load(NAME_KEY))
    }

    pub(super) fn show_name(&self) {
        self.ui.name.set(self.display_name());
    }

    /// Open the name sheet (closing the settings sheet), filled with the stored name.
    pub fn open_name_sheet(&self) {
        self.ui.settings_open.set(false);
        if let Some(input) = self.refs.name_input.get_untracked() {
            input.set_value(&js::load(NAME_KEY));
        }
        self.ui.name_sheet_open.set(true);
        // the sheet shows on the next render: focus once it is there
        let input = self.refs.name_input;
        request_animation_frame(move || {
            if let Some(i) = input.get_untracked() {
                let _ = i.focus();
            }
        });
    }

    /// The name the other venue's hub knows this phone by (intercom#115), for a page that has none
    /// here; one being typed stays.
    pub(super) fn adopt_name(&self, name: &str) {
        let input = self.refs.name_input.get_untracked();
        let typing = input.is_some_and(|i| !i.value().trim().is_empty());
        let none = name.is_empty() || name == DEFAULT_NAME;
        if none || typing || !js::load(NAME_KEY).is_empty() {
            return;
        }
        js::store(NAME_KEY, name);
        self.ui.name_sheet_open.set(false);
        self.show_name();
    }

    /// The name form's submit: stored, shown, and sent to the hub for the live session.
    pub fn save_name(self: &Rc<Self>) {
        let Some(input) = self.refs.name_input.get_untracked() else {
            return;
        };
        let name = input.value().trim().to_owned();
        if name.is_empty() {
            let _ = input.focus();
            return;
        }
        js::store(NAME_KEY, &name);
        self.ui.name_sheet_open.set(false);
        self.show_name();
        if let (Some(_), Some(id)) = (self.current_pc(), self.phone_id()) {
            let url = format!(
                "/api/phone/{}/display",
                String::from(js_sys::encode_uri_component(&id))
            );
            fire(
                &url,
                &[
                    ("method", JsValue::from_str("POST")),
                    ("headers", json_headers()),
                    ("body", JsValue::from_str(&display_body(&name))),
                ],
            );
        }
    }

    /// Open the settings sheet (its device list refreshed).
    pub fn open_settings(self: &Rc<Self>) {
        self.refresh_mics();
        self.ui.settings_open.set(true);
    }

    // ---- Hub info (a fetch poll, never a WS: an unreachable hub logs nothing) -----------------

    pub(super) fn poll_hub(self: &Rc<Self>) {
        let me = self.clone();
        spawn_local(async move {
            let answer = fetch_plain(
                "/api/state",
                &[("cache", JsValue::from_str("no-store"))],
                None,
            )
            .await;
            let room = answer
                .ok()
                .filter(|a| a.ok)
                .and_then(|a| room_text(&a.text));
            match room {
                Some(room) => {
                    me.ui.info_hub.set("beží".into());
                    me.ui.info_room.set(room);
                }
                None => {
                    me.ui.info_hub.set("nedostupný".into());
                    me.ui.info_room.set("—".into());
                }
            }
        });
    }

    /// The hub's version from `/api/version` (the one the hub wrote into the shell stays when it
    /// does not answer).
    pub(super) fn refresh_version(self: &Rc<Self>) {
        let me = self.clone();
        spawn_local(async move {
            let answer = fetch_plain(
                "/api/version",
                &[("cache", JsValue::from_str("no-store"))],
                None,
            )
            .await;
            if let Some(v) = answer
                .ok()
                .filter(|a| a.ok)
                .and_then(|a| version_text(&a.text))
            {
                me.ui.version.set(v);
            }
        });
    }

    // ---- Coming back (network restored, screen on again) ---------------------------------------

    /// Back after a while: a "connected" session is only kept once its audio is seen to flow.
    pub(super) fn confirm_media_or_rebuild(self: &Rc<Self>) {
        let pc = self.current_pc();
        let Some(pc) = pc.filter(|_| self.media_up() && self.conn() == Conn::Connected) else {
            self.reconnect_now();
            return;
        };
        {
            let mut y = self.y.borrow_mut();
            if y.probing {
                return; // one probe at a time
            }
            y.probing = true;
        }
        let my = self.gen();
        let me = self.clone();
        spawn_local(async move {
            let first = super::stats(&pc)
                .await
                .and_then(|e| inbound_audio_packets(&e[..]));
            if my != me.gen() {
                me.y.borrow_mut().probing = false;
                return;
            }
            if first.is_none() {
                me.y.borrow_mut().probing = false;
                me.rebuild_after_resume(my); // this browser cannot tell: never trust it
                return;
            }
            js::sleep(RESUME_PROBE_MS).await;
            let second = super::stats(&pc)
                .await
                .and_then(|e| inbound_audio_packets(&e[..]));
            me.y.borrow_mut().probing = false;
            if my != me.gen() {
                return;
            }
            if resume_keeps(first, second) {
                me.away.borrow_mut().end(); // the session lived through it: nothing was lost
            } else {
                me.rebuild_after_resume(my);
            }
        });
    }

    fn rebuild_after_resume(self: &Rc<Self>, my: u32) {
        if my != self.gen() {
            return;
        }
        self.away
            .borrow_mut()
            .lost(js::now(), crate::phone_away::Trigger::ResumeProbe);
        self.set_conn(Conn::Reconnecting, "obnovujem spojenie…");
        self.teardown_session();
        self.start_session();
    }

    /// Since when the page is hidden (`None` = visible) and whether it was closed.
    pub(super) fn hidden_since_and_closed(&self) -> (Option<f64>, bool) {
        let y = self.y.borrow();
        ((y.hidden_at != 0.0).then_some(y.hidden_at), y.closed)
    }

    fn on_visibility_change(self: &Rc<Self>) {
        if self.y.borrow().closed {
            return;
        }
        let now = js::now();
        // The freeze tick only catches a freeze WITHOUT a visibility event (review of PR #50).
        let away = {
            let mut y = self.y.borrow_mut();
            y.last_tick = now;
            if !js::page_visible() {
                y.hidden_at = now;
                drop(y);
                self.away.borrow_mut().hidden(now);
                self.store_alive();
                self.tell_page();
                return;
            }
            let away = if y.hidden_at != 0.0 {
                now - y.hidden_at
            } else {
                0.0
            };
            y.hidden_at = 0.0;
            away
        };
        self.away.borrow_mut().visible(now);
        self.store_alive();
        self.tell_page();
        if !returns_with_probe(away) && self.conn() == Conn::Connected {
            self.away.borrow_mut().end(); // a short absence the session lived through
        }
        resume_if_suspended(self.audio_ctx().as_ref());
        self.acquire_wake_lock(); // the browser dropped it when the page was hidden
        if returns_with_probe(away) {
            self.confirm_media_or_rebuild();
        } else {
            self.reconnect_now();
        }
    }

    /// A frozen page (iOS can freeze one without a visibility event) shows as a gap in its own
    /// ticks.
    fn freeze_tick(self: &Rc<Self>) {
        let now = js::now();
        let gap = {
            let mut y = self.y.borrow_mut();
            now - std::mem::replace(&mut y.last_tick, now)
        };
        self.store_alive();
        if gap >= RESUME_CHECK_MS && js::page_visible() {
            self.away.borrow_mut().frozen(now, gap);
            self.confirm_media_or_rebuild();
        }
    }

    /// Closing or leaving the page frees the phone's slot on the hub at once; a page that goes
    /// into the back/forward cache (`persisted`) keeps its PeerConnection.
    fn on_page_hide(self: &Rc<Self>, persisted: bool) {
        if persisted {
            return;
        }
        self.y.borrow_mut().closed = true;
        self.store_alive();
        if self.current_pc().is_some() && self.phone_id().is_some() {
            if let Some(id) = self.take_phone_id() {
                super::leave_hub(&id, super::Leave::Closed);
            }
        }
    }

    // ---- The listeners and timers of the old script's load ---------------------------------------

    pub(super) fn install_listeners(self: &Rc<Self>) {
        let Some(window) = web_sys::window() else {
            return;
        };
        let Some(document) = window.document() else {
            return;
        };
        // Any real user gesture (click / touchend / key) may start sound.
        let opts = web_sys::AddEventListenerOptions::new();
        opts.set_capture(true);
        opts.set_passive(true);
        for kind in ["click", "touchend", "keydown"] {
            let me = self.clone();
            let f = Closure::<dyn FnMut(web_sys::Event)>::new(move |e: web_sys::Event| {
                if e.type_() == "keydown"
                    && js::get(&e, "key").as_string().as_deref() == Some("Escape")
                {
                    return; // Escape does not activate the page
                }
                me.unlock_audio();
            });
            let _ = document.add_event_listener_with_callback_and_add_event_listener_options(
                kind,
                f.as_ref().unchecked_ref(),
                &opts,
            );
            f.forget();
        }
        let me = self.clone();
        listen(&document, "fullscreenchange", move |_| {
            me.fullscreen_changed()
        });
        let me = self.clone();
        listen(&document, "webkitfullscreenchange", move |_| {
            me.fullscreen_changed()
        });
        let me = self.clone();
        listen(&window, "online", move |_| {
            me.away.borrow_mut().online(js::now());
            me.reconnect_now()
        });
        self.install_away_listeners();
        let me = self.clone();
        listen(&document, "visibilitychange", move |_| {
            me.on_visibility_change()
        });
        let me = self.clone();
        listen(&window, "pagehide", move |e| {
            let persisted = e
                .dyn_ref::<PageTransitionEvent>()
                .is_some_and(PageTransitionEvent::persisted);
            me.on_page_hide(persisted);
        });
        if let Some(video) = self.refs.video.get_untracked() {
            let me = self.clone();
            listen(&video, "webkitendfullscreen", move |_| me.play_picture());
        }
    }

    pub(super) fn install_timers(self: &Rc<Self>) {
        {
            let mut y = self.y.borrow_mut();
            y.last_tick = js::now();
            if !js::page_visible() {
                y.hidden_at = y.last_tick; // loaded in the background: no event says so
                self.away.borrow_mut().loaded_hidden(y.last_tick);
            }
        }
        let me = self.clone();
        every(MEDIA_CHECK_MS, move || me.check_media());
        let me = self.clone();
        every(FREEZE_TICK_MS, move || me.freeze_tick());
        let me = self.clone();
        every(COUNTDOWN_MS, move || me.render_reconnect_countdown());
        let me = self.clone();
        every(HUB_POLL_MS, move || me.poll_hub());
    }

    /// The E2E hooks: the old classic script's top-level bindings a spec reads by name from
    /// `page.evaluate` (`currentPc()`, `scheduleReconnect()`, `nativePc`), kept
    /// under the same names so the specs run unchanged.
    pub(super) fn install_hooks(self: &Rc<Self>) {
        let me = self.clone();
        js::expose_fn(
            "currentPc",
            Closure::new(move || me.current_pc().map(JsValue::from).unwrap_or(JsValue::NULL)),
        );
        let me = self.clone();
        js::expose_getter(
            "nativePc",
            Closure::new(move || me.current_pc().map(JsValue::from).unwrap_or(JsValue::NULL)),
        );
        let me = self.clone();
        js::expose_fn(
            "scheduleReconnect",
            Closure::new(move || {
                me.schedule_reconnect();
                JsValue::UNDEFINED
            }),
        );
    }

    /// The PWA service worker (installable; a pure passthrough, no cache: server truth).
    pub(super) fn register_service_worker(&self) {
        let nav = js::navigator();
        if !js_sys::Reflect::has(nav.unchecked_ref(), &JsValue::from_str("serviceWorker"))
            .unwrap_or(false)
        {
            return;
        }
        let sw = js::get(&nav, "serviceWorker");
        if let Ok(p) = js::call(&sw, "register", &[&JsValue::from_str("/sw.js")]) {
            js::ignore(&p);
        }
    }
}

/// A listener for the page's lifetime.
fn listen(target: &web_sys::EventTarget, kind: &str, f: impl FnMut(web_sys::Event) + 'static) {
    let f = Closure::<dyn FnMut(web_sys::Event)>::new(f);
    let _ = target.add_event_listener_with_callback(kind, f.as_ref().unchecked_ref());
    f.forget();
}

/// An interval for the page's lifetime.
fn every(ms: u64, f: impl Fn() + 'static) {
    let _ = set_interval_with_handle(f, Duration::from_millis(ms));
}
