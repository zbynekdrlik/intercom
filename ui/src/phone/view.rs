//! The phone page's components (intercom#48 phase B): the markup of the old `web/index.html`, its
//! `data-role` hooks, ids, classes and Slovak texts one for one, driven by [`PhoneUi`]'s signals.

use std::rc::Rc;

use leptos::html;
use leptos::prelude::*;

use super::audio::MeterState;
use super::Phone;
use crate::phone_logic::{Conn, Mic};

/// Everything the page shows that changes: one signal each.
#[derive(Clone, Copy)]
pub struct PhoneUi {
    pub conn: RwSignal<Conn>,
    pub conn_detail: RwSignal<String>,
    pub mic: RwSignal<Mic>,
    pub mic_hint: RwSignal<&'static str>,
    pub meter_in: RwSignal<MeterState>,
    pub meter_mic: RwSignal<MeterState>,
    /// The incoming card's state line ("čakám…" / "ťukni pre zvuk" / "hovorí" / "ticho").
    pub in_state: RwSignal<&'static str>,
    /// The incoming card's `data-voice`.
    pub in_voice: RwSignal<bool>,
    /// The picture is showing (the `<img>` visible, the placeholder hidden).
    pub picture: RwSignal<bool>,
    pub fullscreen: RwSignal<bool>,
    pub is_max: RwSignal<bool>,
    pub name: RwSignal<String>,
    pub name_sheet_open: RwSignal<bool>,
    pub settings_open: RwSignal<bool>,
    pub info_hub: RwSignal<String>,
    pub info_room: RwSignal<String>,
    pub tap_layer: RwSignal<bool>,
    pub lost_layer: RwSignal<bool>,
    pub version: RwSignal<String>,
}

impl PhoneUi {
    /// The page as the old `index.html` was before its script ran; `version` = the hub's.
    pub fn new(version: &str) -> Self {
        PhoneUi {
            conn: RwSignal::new(Conn::Connecting),
            conn_detail: RwSignal::new(String::new()),
            mic: RwSignal::new(Mic::Off),
            mic_hint: RwSignal::new(Mic::Off.hint(Conn::Connecting)),
            meter_in: RwSignal::new(MeterState::default()),
            meter_mic: RwSignal::new(MeterState::default()),
            in_state: RwSignal::new("ticho"),
            in_voice: RwSignal::new(false),
            picture: RwSignal::new(false),
            fullscreen: RwSignal::new(false),
            is_max: RwSignal::new(false),
            name: RwSignal::new(crate::phone_logic::DEFAULT_NAME.to_owned()),
            name_sheet_open: RwSignal::new(false),
            settings_open: RwSignal::new(false),
            info_hub: RwSignal::new("zisťujem…".to_owned()),
            info_room: RwSignal::new("—".to_owned()),
            tap_layer: RwSignal::new(false),
            lost_layer: RwSignal::new(false),
            version: RwSignal::new(format!("v{version}")),
        }
    }
}

/// The elements the page drives directly (the media elements, the picture, the form fields).
#[derive(Clone, Copy)]
pub struct PhoneRefs {
    pub wrap: NodeRef<html::Div>,
    pub img: NodeRef<html::Img>,
    pub video: NodeRef<html::Video>,
    pub audio: NodeRef<html::Audio>,
    pub mic_select: NodeRef<html::Select>,
    pub name_input: NodeRef<html::Input>,
}

impl PhoneRefs {
    pub fn new() -> Self {
        PhoneRefs {
            wrap: NodeRef::new(),
            img: NodeRef::new(),
            video: NodeRef::new(),
            audio: NodeRef::new(),
            mic_select: NodeRef::new(),
            name_input: NodeRef::new(),
        }
    }
}

impl Default for PhoneRefs {
    fn default() -> Self {
        Self::new()
    }
}

/// The page's controller as the view's handlers reach it; `None` = a view without one (the
/// component tests): its handlers do nothing.
#[derive(Clone, Copy)]
pub struct Act(StoredValue<Option<Rc<Phone>>, LocalStorage>);

impl Act {
    pub fn none() -> Self {
        Act(StoredValue::new_local(None))
    }

    pub fn of(phone: Rc<Phone>) -> Self {
        Act(StoredValue::new_local(Some(phone)))
    }

    fn run(self, f: impl FnOnce(&Rc<Phone>)) {
        if let Some(p) = self.0.get_value() {
            f(&p);
        }
    }
}

fn tf(v: bool) -> &'static str {
    if v {
        "true"
    } else {
        "false"
    }
}

/// The phone page: the view, then the controller's boot once it is mounted.
#[component]
pub fn PhonePage(version: String) -> impl IntoView {
    let ui = PhoneUi::new(&version);
    let refs = PhoneRefs::new();
    let phone = Phone::new(ui, refs);
    let act = Act::of(phone.clone());
    let booted = StoredValue::new(false);
    Effect::new(move |_| {
        if !booted.get_value() {
            booted.set_value(true);
            untrack(|| phone.boot());
        }
    });
    view! { <PhoneView ui=ui refs=refs act=act /> }
}

/// The page's markup (the old `web/index.html` body).
#[component]
pub fn PhoneView(ui: PhoneUi, refs: PhoneRefs, act: Act) -> impl IntoView {
    view! {
        // Phone UX (owner ruling 25.9.2026): opening the link connects immediately, receive-only,
        // mic OFF. The screen answers three questions with LIVE data: am I connected (this bar),
        // does the cutter's voice arrive (the incoming meter), do they hear me (the mic button).
        <div
            class="conn"
            data-role="conn"
            data-state=move || ui.conn.get().as_str()
            role="status"
            aria-live="polite"
        >
            <span class="conn-dot" aria-hidden="true"></span>
            <span class="conn-text" data-role="conn-text">{move || ui.conn.get().text()}</span>
            <span class="conn-detail" data-role="conn-detail">{move || ui.conn_detail.get()}</span>
        </div>

        <main class="app">
            // The cutter's picture (the hub's /interkom.mjpeg). Fills the width; a tap toggles
            // fullscreen (Fullscreen API, or a CSS maximised overlay without element fullscreen).
            <div
                class="picture-wrap"
                class:is-max=move || ui.is_max.get()
                data-role="picture-wrap"
                data-fullscreen=move || tf(ui.fullscreen.get())
                role="button"
                tabindex="0"
                aria-label="Obraz od strihača — ťukni pre zväčšenie"
                node_ref=refs.wrap
                on:click=move |_| act.run(|p| p.toggle_fullscreen())
                on:keydown=move |e| {
                    let key = e.key();
                    if key == "Enter" || key == " " {
                        e.prevent_default();
                        act.run(|p| p.toggle_fullscreen());
                    }
                }
            >
                <img
                    id="interkom"
                    class="picture"
                    data-role="picture"
                    alt="Obraz od strihača"
                    hidden=move || !ui.picture.get()
                    node_ref=refs.img
                    on:load=move |_| act.run(|p| p.picture_loaded())
                    on:error=move |_| act.run(|p| p.picture_failed())
                />
                // iPhone Safari only (issue 1379): the picture mirrored into a video so a tap can
                // open the native player. Rendered but invisible: a display:none video cannot go
                // fullscreen. Unused where the element Fullscreen API exists.
                <video
                    class="picture-native"
                    data-role="picture-native"
                    muted
                    prop:muted=true
                    playsinline
                    autoplay
                    aria-hidden="true"
                    tabindex="-1"
                    node_ref=refs.video
                ></video>
                <div
                    class="picture-placeholder"
                    data-role="picture-placeholder"
                    hidden=move || ui.picture.get()
                >
                    "Obraz zatiaľ nie je k dispozícii"
                </div>
                <span class="picture-hint" data-role="picture-hint" aria-hidden="true">
                    <svg viewBox="0 0 24 24" width="16" height="16">
                        <path
                            d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5"
                            fill="none"
                            stroke="currentColor"
                            stroke-width="2"
                            stroke-linecap="round"
                            stroke-linejoin="round"
                        />
                    </svg>
                    "zväčšiť"
                </span>
                <span class="picture-close" data-role="picture-close" aria-hidden="true">
                    <svg viewBox="0 0 24 24" width="22" height="22">
                        <path
                            d="M6 6l12 12M18 6L6 18"
                            fill="none"
                            stroke="currentColor"
                            stroke-width="2.4"
                            stroke-linecap="round"
                        />
                    </svg>
                </span>
            </div>

            // INCOMING: the live level of the room audio this phone receives.
            <section
                class="card incoming"
                aria-label="Zvuk od strihača"
                data-voice=move || tf(ui.in_voice.get())
            >
                <div class="card-head">
                    <SpeakerIcon class="card-icon" size="20" />
                    <span class="card-title">"Strihač / réžia"</span>
                    <span class="card-state" data-role="meter-in-state">
                        {move || ui.in_state.get()}
                    </span>
                </div>
                <div
                    class="meter"
                    data-role="meter-in"
                    data-db=move || ui.meter_in.with(|m| m.db.clone())
                    data-active=move || tf(ui.meter_in.with(|m| m.active))
                    style=move || ui.meter_in.with(|m| m.style.clone())
                    aria-hidden="true"
                >
                    <span class="meter-fill"></span>
                </div>
            </section>

            // MY MIC: one huge toggle, OFF by default; the permission is asked only on the first
            // ON. While ON it is red and carries a live level meter of my own mic.
            <button
                type="button"
                id="mic-toggle"
                class="mic"
                data-role="mic-toggle"
                data-muted=move || tf(ui.mic.get() != Mic::On)
                data-state=move || ui.mic.get().as_str()
                aria-pressed=move || tf(ui.mic.get() == Mic::On)
                on:click=move |_| act.run(|p| p.toggle_mic())
            >
                <span class="mic-icon" aria-hidden="true">
                    <svg viewBox="0 0 24 24" width="44" height="44">
                        <rect
                            x="9"
                            y="3"
                            width="6"
                            height="11"
                            rx="3"
                            fill="none"
                            stroke="currentColor"
                            stroke-width="2"
                        />
                        <path
                            d="M5.5 11a6.5 6.5 0 0013 0M12 17.5V21M8.5 21h7"
                            fill="none"
                            stroke="currentColor"
                            stroke-width="2"
                            stroke-linecap="round"
                        />
                        <path
                            class="mic-slash"
                            d="M4 4l16 16"
                            stroke="currentColor"
                            stroke-width="2.2"
                            stroke-linecap="round"
                        />
                    </svg>
                </span>
                <span class="mic-label" data-role="mic-label">{move || ui.mic.get().label()}</span>
                <span class="mic-hint" data-role="mic-hint">{move || ui.mic_hint.get()}</span>
                <span
                    class="meter meter-mic"
                    data-role="meter-mic"
                    data-db=move || ui.meter_mic.with(|m| m.db.clone())
                    data-active=move || tf(ui.meter_mic.with(|m| m.active))
                    style=move || ui.meter_mic.with(|m| m.style.clone())
                    hidden=move || ui.mic.get() != Mic::On
                >
                    <span class="meter-fill"></span>
                </span>
            </button>

            <footer class="foot">
                <button
                    type="button"
                    class="chipbtn"
                    data-role="name-show"
                    aria-label="Zmeniť meno"
                    on:click=move |_| act.run(|p| p.open_name_sheet())
                >
                    <span class="chipbtn-k">"Ty:"</span>
                    " "
                    <span data-role="name-value">{move || ui.name.get()}</span>
                </button>
                // version-on-dashboard: the hub's version (the shell's, then /api/version).
                <span id="app-version" class="app-version" data-role="version" data-testid="version">
                    {move || ui.version.get()}
                </span>
                <button
                    type="button"
                    class="chipbtn"
                    data-role="settings-open"
                    aria-label="Nastavenia"
                    on:click=move |_| act.run(|p| p.open_settings())
                >
                    <svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true">
                        <circle
                            cx="12"
                            cy="12"
                            r="3"
                            fill="none"
                            stroke="currentColor"
                            stroke-width="2"
                        />
                        <path
                            d="M12 2.5v3M12 18.5v3M2.5 12h3M18.5 12h3M5.3 5.3l2.1 2.1M16.6 16.6l2.1 2.1M5.3 18.7l2.1-2.1M16.6 7.4l2.1-2.1"
                            stroke="currentColor"
                            stroke-width="2"
                            stroke-linecap="round"
                        />
                    </svg>
                    "Nastavenia"
                </button>
            </footer>
        </main>

        // Settings: the mic device + a few technical lines. Small, out of the way.
        <div
            class="sheet"
            data-role="settings"
            hidden=move || !ui.settings_open.get()
            on:click=move |e| {
                if e.target() == e.current_target() {
                    ui.settings_open.set(false);
                }
            }
        >
            <div class="sheet-card" role="dialog" aria-modal="true" aria-labelledby="settings-title">
                <h2 id="settings-title" class="sheet-title">"Nastavenia"</h2>
                <label class="field-label" for="mic-select">"Mikrofón (vstup)"</label>
                <select
                    id="mic-select"
                    class="field"
                    data-role="mic-select"
                    aria-label="Výber mikrofónu"
                    node_ref=refs.mic_select
                    on:change=move |_| act.run(|p| p.mic_device_changed())
                >
                    <option value="">"Predvolený mikrofón"</option>
                </select>
                <button
                    type="button"
                    class="btn btn-secondary"
                    data-role="name-change"
                    on:click=move |_| act.run(|p| p.open_name_sheet())
                >
                    "Zmeniť meno"
                </button>
                <dl class="info">
                    <dt>"Hub"</dt>
                    <dd data-role="info-hub">{move || ui.info_hub.get()}</dd>
                    <dt>"V miestnosti"</dt>
                    <dd data-role="info-room">{move || ui.info_room.get()}</dd>
                </dl>
                <button
                    type="button"
                    class="btn btn-primary"
                    data-role="settings-close"
                    on:click=move |_| ui.settings_open.set(false)
                >
                    "Hotovo"
                </button>
            </div>
        </div>

        // The name, asked once and remembered on this phone. Only a phone the cutter must approve waits for it.
        <div class="sheet" data-role="name-sheet" hidden=move || !ui.name_sheet_open.get()>
            <form
                class="sheet-card"
                data-role="name-form"
                role="dialog"
                aria-modal="true"
                aria-labelledby="name-title"
                on:submit=move |e| {
                    e.prevent_default();
                    act.run(|p| p.save_name());
                }
            >
                <h2 id="name-title" class="sheet-title">"Ako sa voláš?"</h2>
                <p class="sheet-text">"Meno uvidí strihač v interkome."</p>
                <input
                    type="text"
                    id="name-input"
                    class="field"
                    data-role="name"
                    maxlength="24"
                    placeholder="napr. Kamera 1"
                    autocomplete="off"
                    enterkeyhint="done"
                    node_ref=refs.name_input
                />
                <button type="submit" class="btn btn-primary" data-role="name-save">
                    "Uložiť"
                </button>
            </form>
        </div>

        <div
            class="lost-layer"
            data-role="conn-lost"
            hidden=move || !ui.lost_layer.get()
            role="alert"
            // The red layer's tap is the cameraman's "try now": skip the backoff.
            on:click=move |_| act.run(|p| p.reconnect_now())
        >
            <button type="button" class="lost-btn" data-role="lost-retry">
                <span class="lost-text">"ODPOJENÉ"</span>
                <span class="lost-sub">"Interkom nehrá. Pripájam znova — ťukni pre pokus hneď."</span>
            </button>
        </div>
        // Shown ONCE, only when the browser blocks sound until the first touch. The connection is
        // already up underneath; one tap anywhere turns the sound on.
        <div
            class="tap-layer"
            data-role="tap-for-sound"
            hidden=move || !ui.tap_layer.get()
            on:click=move |_| ui.tap_layer.set(false)
        >
            <button type="button" class="tap-btn" data-role="tap-sound">
                <SpeakerIcon class="" size="64" />
                <span class="tap-text">"Ťukni pre zvuk"</span>
                <span class="tap-sub">"Prehliadač pustí zvuk až po prvom dotyku."</span>
            </button>
        </div>

        // The room audio sink. playsinline keeps iOS from opening a full-screen player.
        {remote_audio(refs.audio)}
    }
}

/// The speaker icon of the incoming card and the tap layer.
#[component]
fn SpeakerIcon(class: &'static str, size: &'static str) -> impl IntoView {
    view! {
        <svg
            class=(!class.is_empty()).then_some(class)
            viewBox="0 0 24 24"
            width=size
            height=size
            aria-hidden="true"
        >
            <path
                d="M4 10v4h4l5 4V6L8 10H4zM16 8.5a4.5 4.5 0 010 7M18.5 6a8 8 0 010 12"
                fill="none"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
                stroke-linejoin="round"
            />
        </svg>
    }
}

/// The room audio sink: `<audio id="remote-audio" data-role="remote-audio" autoplay playsinline>`.
/// Built here because the `view!` macro knows no `playsinline` on an `<audio>` (iOS honours it).
fn remote_audio(node: NodeRef<html::Audio>) -> impl IntoView {
    html::audio()
        .id("remote-audio")
        .attr("data-role", "remote-audio")
        .autoplay(true)
        .attr("playsinline", "")
        .node_ref(node)
}
