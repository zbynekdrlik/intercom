//! The cutters' level mixer (intercom#34/#38), on Leptos since intercom#48.
//!
//! `GET /api/levels` builds one channel strip per slider (one per source, the master last and set
//! apart: it trims the whole output on top of the others); moving a fader or pressing mute PUTs
//! `/api/levels/<name>` `{db, muted}`. One request per strip is in flight at a time and a newer value
//! follows it, so the hub always ends on the last position ([`StripState`]). A 1 s poll keeps the
//! output meter live and picks up a change made from another window (never while that strip is
//! being moved). The page never writes to the console: every failure is the status line.
//!
//! A camera's strip (its only source is a cambox, intercom#80) also shows whether the cameraman's
//! mic is open and a "Vypnúť mikrofón" button, enabled only while it is: a click POSTs
//! `/api/cambox/<camera>/mute` and the hub mutes the box. Off only; he unmutes with his button.
//!
//! The fader is a horizontal range turned -90deg inside an upright 40x260 box (`levels.css`).
//! NEVER `writing-mode: vertical-lr` or `appearance: slider-vertical`: the tray's WebKitGTK window
//! draws the first as a tiny horizontal slider, Chromium warns about the second (intercom#38/#39).

use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::access::{PhoneList, PhonesPanel};
use crate::logic::{
    camera_of, js_num, level_path, meter_view, mic_is_live, mic_state_text, mute_path, mute_text,
    parse_levels, parse_pip, parse_put_answer, pip_body, pip_label, pip_state_text, put_body,
    status_after_poll, strip_db_text, CameraMic, Level, LevelsBody, MeterView, Pip, SendOutcome,
    Status, StripState, MIC_OFF_HOLD_MS, MIC_OFF_LABEL, MUTE_BODY, PIP_PATH, POLL_MS,
    SEND_THROTTLE_MS,
};
use crate::logic::{
    headset_color, headset_of, headset_testable, headset_text, tone_path, tone_text,
    HEADSET_TEST_LABEL, TONE_BODY, TONE_HOLD_MS,
};
use crate::net;

/// One strip's live state: the send bookkeeping and the signals its view shows.
#[derive(Clone, Copy)]
pub struct StripHandle {
    pub state: StoredValue<StripState>,
    /// The value shown in the dB line and `data-db`.
    pub db: RwSignal<f64>,
    pub muted: RwSignal<bool>,
    /// `data-saved` after the hub answered a change.
    pub saved: RwSignal<Option<bool>>,
    /// The range's position as the PAGE sets it (at build and from the hub's values); a drag moves
    /// the range itself and never writes this back.
    pub pos: RwSignal<f64>,
    /// The scheduled throttled send.
    pub timer: StoredValue<Option<TimeoutHandle>>,
}

impl StripHandle {
    pub fn new(level: &Level) -> Self {
        StripHandle {
            state: StoredValue::new(StripState::new(level)),
            db: RwSignal::new(level.db),
            muted: RwSignal::new(level.muted),
            saved: RwSignal::new(None),
            pos: RwSignal::new(level.db),
            timer: StoredValue::new(None),
        }
    }

    /// Show the state's value (the old page's `render`).
    fn render(self) {
        if let Some((db, muted)) = self.state.try_with_value(|s| (s.db, s.muted)) {
            self.db.set(db);
            self.muted.set(muted);
        }
    }

    /// The hub's value: the state, the view and the range's position.
    pub fn apply_server(self, db: f64, muted: bool) {
        self.state.update_value(|s| s.apply_server(db, muted));
        self.render();
        self.pos.set(db);
    }
}

/// What the user did on a strip.
#[derive(Debug, Clone, PartialEq)]
pub enum StripEvent {
    PointerDown,
    PointerUp,
    /// The range moved (its value).
    Input(String),
    /// The range was let go or stepped (its value).
    Change(String),
    Mute,
}

/// What must go to the hub after an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendAction {
    Nothing,
    /// The throttled send (120 ms).
    Schedule,
    /// Send now; cancel a scheduled throttled send first when `cancel`.
    Now {
        cancel: bool,
    },
}

/// Apply one event to a strip's state and view; the caller does the network part.
pub fn reduce(h: StripHandle, ev: &StripEvent) -> SendAction {
    let action = h
        .state
        .try_update_value(|s| match ev {
            StripEvent::PointerDown => {
                s.pointer_down();
                SendAction::Nothing
            }
            StripEvent::PointerUp => {
                s.pointer_up();
                SendAction::Nothing
            }
            StripEvent::Input(v) => {
                if s.input(v) {
                    SendAction::Schedule
                } else {
                    SendAction::Nothing
                }
            }
            StripEvent::Change(v) => SendAction::Now {
                cancel: s.change(v),
            },
            StripEvent::Mute => {
                s.toggle_mute();
                SendAction::Now { cancel: false }
            }
        })
        .unwrap_or(SendAction::Nothing);
    if !matches!(ev, StripEvent::PointerDown | StripEvent::PointerUp) {
        h.render();
    }
    action
}

/// The page's shared state.
#[derive(Clone, Copy)]
pub struct Mixer {
    pub status: RwSignal<Status>,
    pub meter: RwSignal<MeterView>,
    /// `data-hot` of the meter (kept when a reading is missing, like the old page).
    pub hot: RwSignal<Option<bool>>,
    pub strips: RwSignal<Vec<(Level, StripHandle)>>,
    /// The alive pip's switch (intercom#36), `None` until the hub names one.
    pub pip: RwSignal<Option<Pip>>,
    /// A switch change is in flight: a poll never overwrites it meanwhile.
    pub pip_busy: RwSignal<bool>,
    /// Bumped when a switch change starts and when its answer lands: a poll whose request went
    /// out before either may carry the old value and is dropped for the pip.
    pub pip_seq: StoredValue<u64>,
    /// Each camera's mic from the hub (intercom#80).
    pub cameras: RwSignal<Vec<CameraMic>>,
    /// Cameras whose mic-off is in flight or just landed (the button stays disabled).
    pub mic_busy: RwSignal<Vec<String>>,
    /// Cameras whose headset test tone is in flight or playing (intercom#53).
    pub tone_busy: RwSignal<Vec<String>>,
}

impl Mixer {
    pub fn new() -> Self {
        Mixer {
            status: RwSignal::new(Status::loading()),
            meter: RwSignal::new(meter_view(&[])),
            hot: RwSignal::new(None),
            strips: RwSignal::new(Vec::new()),
            pip: RwSignal::new(None),
            pip_busy: RwSignal::new(false),
            pip_seq: StoredValue::new(0),
            cameras: RwSignal::new(Vec::new()),
            mic_busy: RwSignal::new(Vec::new()),
            tone_busy: RwSignal::new(Vec::new()),
        }
    }

    /// Play the test tone into `camera`'s headset (intercom#53): POST the tone route; the status
    /// line says it started (or why not), the strip shows the result once the reports come in.
    /// The button waits [`TONE_HOLD_MS`] after a start, at once after a refusal.
    pub fn test_headset(self, camera: String, label: String) {
        if self.tone_busy.with(|b| b.iter().any(|n| n == &camera)) {
            return;
        }
        self.tone_busy.update(|b| b.push(camera.clone()));
        spawn_local(async move {
            let ok = match net::post_json(&tone_path(&camera), TONE_BODY).await {
                Ok(a) if a.ok => {
                    self.status.set(Status::tone_started(&label));
                    true
                }
                Ok(a) => {
                    self.status.set(Status::refused(&a.text));
                    false
                }
                Err(()) => {
                    self.status.set(Status::send_failed());
                    false
                }
            };
            let release = move || self.tone_busy.update(|b| b.retain(|n| n != &camera));
            if ok {
                set_timeout(release, Duration::from_millis(u64::from(TONE_HOLD_MS)));
            } else {
                release();
            }
        });
    }

    /// The hub's cameras from a poll; a camera whose mic shows off is no longer busy.
    pub fn show_cameras(self, cameras: Vec<CameraMic>) {
        self.mic_busy
            .update(|b| b.retain(|n| mic_is_live(&cameras, n)));
        self.cameras.set(cameras);
    }

    /// Whether `camera`'s mic is open and no switch-off is under way: the button's enabled state.
    pub fn mic_can_switch_off(self, camera: &str) -> bool {
        self.cameras.with(|c| mic_is_live(c, camera))
            && !self.mic_busy.with(|b| b.iter().any(|n| n == camera))
    }

    /// Switch `camera`'s mic off (intercom#80): POST the mute route, the status line says how it
    /// went. After a success the button stays disabled until a poll shows the mic off
    /// ([`Mixer::show_cameras`]), at most [`MIC_OFF_HOLD_MS`].
    pub fn mic_off(self, camera: String, label: String) {
        if !self.mic_can_switch_off(&camera) {
            return;
        }
        self.mic_busy.update(|b| b.push(camera.clone()));
        spawn_local(async move {
            let ok = match net::post_json(&mute_path(&camera), MUTE_BODY).await {
                Ok(a) if a.ok => {
                    self.status.set(Status::mic_off(&label));
                    true
                }
                Ok(a) => {
                    self.status.set(Status::refused(&a.text));
                    false
                }
                Err(()) => {
                    self.status.set(Status::send_failed());
                    false
                }
            };
            let release = move || self.mic_busy.update(|b| b.retain(|n| n != &camera));
            if ok {
                set_timeout(release, Duration::from_millis(u64::from(MIC_OFF_HOLD_MS)));
            } else {
                release();
            }
        });
    }

    /// The pip change counter a poll notes before its request (see [`Mixer::show_pip`]).
    pub fn pip_mark(self) -> u64 {
        self.pip_seq.get_value()
    }

    /// The hub's pip switch from `/api/levels` whose request went out at `mark`: shown unless a
    /// change is in flight or one started or landed since (that poll may carry the old value).
    pub fn show_pip(self, body: &LevelsBody, mark: u64) {
        if !self.pip_busy.get_untracked() && self.pip_seq.get_value() == mark {
            self.pip.set(body.pip);
        }
    }

    fn bump_pip_seq(self) {
        self.pip_seq.update_value(|s| *s = s.wrapping_add(1));
    }

    /// Flip the alive pip for every listener (`POST /api/pip`); the switch shows the hub's answer.
    pub fn toggle_pip(self) {
        let Some(current) = self.pip.get_untracked() else {
            return;
        };
        if self.pip_busy.get_untracked() {
            return;
        }
        self.pip_busy.set(true);
        self.bump_pip_seq();
        let want = !current.enabled;
        spawn_local(async move {
            match net::post_json(PIP_PATH, &pip_body(want)).await {
                Ok(a) if a.ok => match parse_pip(&a.text) {
                    Ok(pip) => {
                        self.pip.set(Some(pip));
                        self.status.set(Status::saved(pip.saved.unwrap_or(false)));
                    }
                    Err(_) => self.status.set(Status::send_failed()),
                },
                Ok(a) => self.status.set(Status::refused(&a.text)),
                Err(()) => self.status.set(Status::send_failed()),
            }
            self.bump_pip_seq();
            self.pip_busy.set(false);
        });
    }

    fn show_meter(self, body: &LevelsBody) {
        let view = meter_view(&body.outputs);
        if let Some(hot) = view.hot {
            self.hot.set(Some(hot));
        }
        self.meter.set(view);
    }

    /// Handle one strip event: reduce it, then schedule or send.
    pub fn on_event(self, h: StripHandle, ev: StripEvent) {
        match reduce(h, &ev) {
            SendAction::Nothing => {}
            SendAction::Schedule => {
                let fire = move || {
                    h.timer.set_value(None);
                    h.state.update_value(|s| s.timer_fired());
                    self.send(h);
                };
                match set_timeout_with_handle(
                    fire,
                    Duration::from_millis(u64::from(SEND_THROTTLE_MS)),
                ) {
                    Ok(handle) => h.timer.set_value(Some(handle)),
                    // No timer: never leave the strip waiting for one, send now.
                    Err(_) => {
                        h.state.update_value(|s| s.schedule_failed());
                        self.send(h);
                    }
                }
            }
            SendAction::Now { cancel } => {
                if cancel {
                    if let Some(t) = h.timer.try_update_value(Option::take).flatten() {
                        t.clear();
                    }
                }
                self.send(h);
            }
        }
    }

    /// PUT the strip's value (or mark it to follow the one in flight).
    fn send(self, h: StripHandle) {
        let Some(body) = h.state.try_update_value(|s| s.begin_send()).flatten() else {
            return;
        };
        let path = h.state.with_value(|s| level_path(&s.name));
        spawn_local(async move {
            let outcome = match net::put_json(&path, &put_body(body.db, body.muted)).await {
                Ok(a) if a.ok => match parse_put_answer(&a.text) {
                    Ok(answer) => SendOutcome::Answer(answer),
                    Err(_) => SendOutcome::Failed,
                },
                Ok(a) => SendOutcome::Refused(a.text),
                Err(()) => SendOutcome::Failed,
            };
            let Some(effect) = h.state.try_update_value(|s| s.finish_send(outcome)) else {
                return;
            };
            if let Some(saved) = effect.saved {
                h.saved.set(Some(saved));
            }
            self.status.set(effect.status);
            if let Some((db, muted)) = effect.apply {
                h.apply_server(db, muted);
            }
            if effect.resend {
                self.send(h);
            }
        });
    }

    /// Load the sliders and build the strips; retry every second until the hub answers.
    pub fn start(self) {
        spawn_local(async move {
            let mark = self.pip_mark();
            match fetch_levels().await {
                Ok(body) => {
                    let strips = body
                        .levels
                        .iter()
                        .map(|l| (l.clone(), StripHandle::new(l)))
                        .collect();
                    // Before the strips: a strip takes its mic switch when it is built.
                    self.cameras.set(body.cameras.clone());
                    self.strips.set(strips);
                    self.show_meter(&body);
                    self.show_pip(&body, mark);
                    self.status.set(Status::connected());
                    self.schedule_poll();
                }
                Err(()) => {
                    self.status.set(Status::unreachable());
                    set_timeout(
                        move || self.start(),
                        Duration::from_millis(u64::from(POLL_MS)),
                    );
                }
            }
        });
    }

    fn schedule_poll(self) {
        set_timeout(
            move || spawn_local(self.poll()),
            Duration::from_millis(u64::from(POLL_MS)),
        );
    }

    async fn poll(self) {
        let mark = self.pip_mark();
        match fetch_levels().await {
            Ok(body) => {
                let strips = self.strips.get_untracked();
                for level in &body.levels {
                    if let Some((_, h)) = strips.iter().find(|(l, _)| l.name == level.name) {
                        let applied = h.state.try_update_value(|s| s.poll(level)).unwrap_or(false);
                        if applied {
                            h.apply_server(level.db, level.muted);
                        }
                    }
                }
                self.show_cameras(body.cameras.clone());
                self.show_meter(&body);
                self.show_pip(&body, mark);
                if let Some(s) = status_after_poll(self.status.get_untracked().state) {
                    self.status.set(s);
                }
            }
            Err(()) => self.status.set(Status::unreachable()),
        }
        self.schedule_poll();
    }
}

impl Default for Mixer {
    fn default() -> Self {
        Mixer::new()
    }
}

async fn fetch_levels() -> Result<LevelsBody, ()> {
    let answer = net::get_fresh("/api/levels").await?;
    if !answer.ok {
        return Err(());
    }
    parse_levels(&answer.text).map_err(|_| ())
}

/// One channel strip: its dB, the upright fader, its name and the mute button.
#[component]
pub fn StripView(
    level: Level,
    handle: StripHandle,
    on_event: Callback<StripEvent>,
    /// The camera's mic switch (intercom#80), on a camera's strip only.
    #[prop(default = None)]
    mic: Option<MicSwitch>,
) -> impl IntoView {
    let h = handle;
    let master = level.is_master();
    let label = level.label.clone();
    let min = js_num(level.min_db);
    let max = js_num(level.max_db);
    view! {
        <div
            class="strip"
            class:is-master=master
            class:is-muted=move || h.muted.get()
            data-role="strip"
            data-name=level.name.clone()
            data-master=master.to_string()
            data-db=move || js_num(h.db.get())
            data-muted=move || h.muted.get().to_string()
            data-saved=move || h.saved.get().map(|s| s.to_string())
        >
            <div class="strip-db" data-role="db">
                {move || strip_db_text(h.db.get(), h.muted.get())}
            </div>
            <div class="strip-fader">
                <input
                    class="strip-slider"
                    data-role="slider"
                    type="range"
                    step="0.5"
                    min=min
                    max=max
                    aria-label=label.clone()
                    prop:value=move || js_num(h.pos.get())
                    on:pointerdown=move |_| on_event.run(StripEvent::PointerDown)
                    on:pointerup=move |_| on_event.run(StripEvent::PointerUp)
                    on:pointercancel=move |_| on_event.run(StripEvent::PointerUp)
                    on:input=move |ev| on_event.run(StripEvent::Input(event_target_value(&ev)))
                    on:change=move |ev| on_event.run(StripEvent::Change(event_target_value(&ev)))
                />
            </div>
            <div class="strip-label" data-role="label">
                {label}
            </div>
            <button
                class="strip-mute"
                data-role="mute"
                type="button"
                aria-pressed=move || h.muted.get().to_string()
                on:click=move |_| on_event.run(StripEvent::Mute)
            >
                {move || mute_text(h.muted.get())}
            </button>
            {mic.map(|m| view! { <MicView mic=m /> })}
        </div>
    }
}

/// A camera strip's mic switch (intercom#80): the camera, whether its mic is open, whether the
/// button may be pressed, and what a click does.
#[derive(Clone)]
pub struct MicSwitch {
    pub camera: String,
    pub live: Signal<bool>,
    pub enabled: Signal<bool>,
    pub on_off: Callback<()>,
    /// The headset proof (intercom#53): `green` / `red` / `grey`, its text, the last test's result.
    pub headset_color: Signal<&'static str>,
    pub headset_text: Signal<&'static str>,
    pub tone_text: Signal<&'static str>,
    /// The test button may be pressed (no tone of this camera in flight).
    pub test_enabled: Signal<bool>,
    pub on_test: Callback<()>,
}

/// The mic's state and the "Vypnúť mikrofón" button under a camera's strip.
#[component]
pub fn MicView(mic: MicSwitch) -> impl IntoView {
    let MicSwitch {
        camera,
        live,
        enabled,
        on_off,
        headset_color,
        headset_text,
        tone_text,
        test_enabled,
        on_test,
    } = mic;
    let headset_camera = camera.clone();
    view! {
        <div
            class="strip-mic"
            class:is-live=move || live.get()
            data-role="mic"
            data-camera=camera
            data-live=move || live.get().to_string()
        >
            <div class="strip-mic-state" data-role="mic-state">
                {move || mic_state_text(live.get())}
            </div>
            <button
                class="strip-mic-off"
                data-role="mic-off"
                type="button"
                disabled=move || !enabled.get()
                on:click=move |_| on_off.run(())
            >
                {MIC_OFF_LABEL}
            </button>
            <div
                class="strip-headset"
                data-role="headset"
                data-camera=headset_camera
                data-color=move || headset_color.get()
            >
                <div class="strip-headset-state" data-role="headset-state">
                    {move || headset_text.get()}
                </div>
                <button
                    class="strip-headset-test"
                    data-role="headset-test"
                    type="button"
                    disabled=move || !test_enabled.get()
                    on:click=move |_| on_test.run(())
                >
                    {HEADSET_TEST_LABEL}
                </button>
                <div class="strip-headset-tone" data-role="headset-tone">
                    {move || tone_text.get()}
                </div>
            </div>
        </div>
    }
}

/// The output meter: the cutters' peak after the sliders.
#[component]
pub fn Meter(meter: RwSignal<MeterView>, hot: RwSignal<Option<bool>>) -> impl IntoView {
    view! {
        <section class="meter-wrap" aria-label="Výstup do slúchadiel">
            <div
                class="meter"
                data-role="meter"
                data-db=move || meter.get().db_attr
                data-hot=move || hot.get().map(|h| h.to_string())
            >
                <div
                    class="meter-fill"
                    data-role="meter-fill"
                    style:height=move || meter.get().height
                ></div>
            </div>
            <div class="meter-label">"Výstup"</div>
            <div class="meter-value" data-role="meter-value">
                {move || meter.get().text}
            </div>
        </section>
    }
}

/// The alive pip's switch (intercom#36): one button in the header, shown once the hub names the
/// pip. `data-enabled` / `aria-pressed` = the hub's state, `data-busy` while a change is out.
#[component]
pub fn PipToggle(mixer: Mixer) -> impl IntoView {
    move || {
        mixer.pip.get().map(|pip| {
            view! {
                <button
                    class="pip"
                    class:is-off=!pip.enabled
                    data-role="pip"
                    data-enabled=pip.enabled.to_string()
                    data-busy=move || mixer.pip_busy.get().to_string()
                    type="button"
                    aria-pressed=pip.enabled.to_string()
                    on:click=move |_| mixer.toggle_pip()
                >
                    <span class="pip-label">{pip_label(pip.interval_s)}</span>
                    <span class="pip-state" data-role="pip-state">
                        {pip_state_text(pip.enabled)}
                    </span>
                </button>
            }
        })
    }
}

/// The mixer page: the header with the hub's version, the status line, the strips, the meter.
#[component]
pub fn LevelsPage(version: String) -> impl IntoView {
    let mixer = Mixer::new();
    mixer.start();
    let phones = PhoneList::new();
    phones.start();
    view! {
        <LevelsBoard mixer=mixer version=version />
        <PhonesPanel list=phones />
    }
}

/// The page's markup over a [`Mixer`] (the tests drive one without a hub).
#[component]
pub fn LevelsBoard(mixer: Mixer, version: String) -> impl IntoView {
    let on_event = move |h: StripHandle| Callback::new(move |ev: StripEvent| mixer.on_event(h, ev));
    // Untracked: which strip is a camera's is fixed when the strips are built (the hub's cameras
    // never change while it runs); a tracked read would rebuild every strip on each 1 s poll.
    let mic = move |level: &Level| {
        let camera = mixer.cameras.with_untracked(|c| camera_of(level, c))?;
        let label = level.label.clone();
        let (c1, c2, c3) = (camera.clone(), camera.clone(), camera.clone());
        let (c4, c5, c6, c7, c8) = (
            camera.clone(),
            camera.clone(),
            camera.clone(),
            camera.clone(),
            camera.clone(),
        );
        let test_label = label.clone();
        Some(MicSwitch {
            camera,
            live: Signal::derive(move || mixer.cameras.with(|c| mic_is_live(c, &c1))),
            enabled: Signal::derive(move || mixer.mic_can_switch_off(&c2)),
            on_off: Callback::new(move |()| mixer.mic_off(c3.clone(), label.clone())),
            headset_color: Signal::derive(move || {
                mixer.cameras.with(|c| headset_color(headset_of(c, &c4)))
            }),
            headset_text: Signal::derive(move || {
                mixer.cameras.with(|c| headset_text(headset_of(c, &c5)))
            }),
            tone_text: Signal::derive(move || {
                mixer.cameras.with(|c| tone_text(headset_of(c, &c6)))
            }),
            test_enabled: Signal::derive(move || {
                mixer.cameras.with(|c| headset_testable(headset_of(c, &c7)))
                    && !mixer.tone_busy.with(|b| b.iter().any(|n| n == &c7))
            }),
            on_test: Callback::new(move |()| mixer.test_headset(c8.clone(), test_label.clone())),
        })
    };
    view! {
        <header class="top">
            <h1>"Hlasitosti v slúchadlách"</h1>
            <PipToggle mixer=mixer />
            <span class="version" data-role="version">
                {format!("v{version}")}
            </span>
        </header>
        <p
            class="status"
            data-role="status"
            data-state=move || mixer.status.get().state.as_str()
            role="status"
            aria-live="polite"
        >
            {move || mixer.status.get().text}
        </p>
        <main class="board">
            <section class="strips" data-role="strips" aria-label="Mixér">
                {move || {
                    mixer
                        .strips
                        .get()
                        .into_iter()
                        .map(|(level, h)| {
                            let mic = mic(&level);
                            view! { <StripView level=level handle=h on_event=on_event(h) mic=mic /> }
                        })
                        .collect_view()
                }}
            </section>
            <Meter meter=mixer.meter hot=mixer.hot />
        </main>
        <p class="hint">
            "Každý zdroj má svoj posuvník, Master stíši alebo zosilní celý výstup. 0 dB = pôvodné nastavenie. Zmena platí hneď a ostane aj po reštarte."
        </p>
    }
}
