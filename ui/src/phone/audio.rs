//! The phone page's audio (intercom#48 phase B): the two live meters (WebAudio `AnalyserNode`),
//! the room audio + the autoplay unlock, the lost-session alarm, and my microphone.

use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{
    AnalyserNode, AudioContext, AudioContextState, HtmlOptionElement, MediaStream,
    MediaStreamAudioSourceNode, MediaStreamTrack, MediaStreamTrackState,
};

use super::Phone;
use crate::js;
use crate::phone_logic::{
    frame_dt, is_pickable_mic, meter_db_attr, meter_in_state, meter_level_css, meter_release,
    mic_falls_back, mic_option_label, rms_db, Conn, Mic, FFT_SIZE, LOST_ALARM, MIC_KEY, SILENCE_DB,
    VOICE_DB, VOICE_HOLD_MS,
};

/// Which meter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// The room audio ("Strihač / réžia").
    In,
    /// My own mic.
    Mic,
}

/// What a meter shows (its signal): the bar's `--level`, `data-db`, `data-active`.
#[derive(Debug, Clone, PartialEq)]
pub struct MeterState {
    pub style: String,
    pub db: String,
    pub active: bool,
}

impl Default for MeterState {
    fn default() -> Self {
        MeterState {
            style: meter_level_css(SILENCE_DB),
            db: meter_db_attr(SILENCE_DB),
            active: false,
        }
    }
}

/// One meter's analysis chain.
#[derive(Default)]
struct Meter {
    track: Option<MediaStreamTrack>,
    source: Option<MediaStreamAudioSourceNode>,
    analyser: Option<AnalyserNode>,
    buf: Vec<f32>,
    shown: f64,
    voice_until: f64,
}

/// The audio part of the old page's globals.
#[derive(Default)]
pub(super) struct AudioState {
    ctx: Option<AudioContext>,
    meter_in: Meter,
    meter_mic: Meter,
    loop_running: bool,
    last_frame: f64,
    audio_unlocked: bool,
    /// The granted mic track; kept (enabled / disabled) so re-enabling never re-asks.
    mic_track: Option<MediaStreamTrack>,
    mic_on: bool,
    mic_state: Option<Mic>,
}

impl AudioState {
    fn meter(&mut self, w: Which) -> &mut Meter {
        match w {
            Which::In => &mut self.meter_in,
            Which::Mic => &mut self.meter_mic,
        }
    }
}

impl Phone {
    // ---- Live level meters -------------------------------------------------------------------

    /// The AudioContext, created only once the page may play sound (autoplay allowed, or a user
    /// gesture): creating it earlier makes Chrome log an autoplay warning. Looked up on `window`
    /// at the moment (`AudioContext`, else `webkitAudioContext`).
    pub(super) fn ensure_audio_ctx(self: &Rc<Self>) -> Option<AudioContext> {
        if let Some(ctx) = self.a.borrow().ctx.clone() {
            return Some(ctx);
        }
        let w: JsValue = web_sys::window()?.into();
        let ctor = [
            js::get(&w, "AudioContext"),
            js::get(&w, "webkitAudioContext"),
        ]
        .into_iter()
        .find(JsValue::is_function)?;
        let ctx: AudioContext = js_sys::Reflect::construct(
            ctor.unchecked_ref::<js_sys::Function>(),
            &js_sys::Array::new(),
        )
        .ok()?
        .unchecked_into();
        self.a.borrow_mut().ctx = Some(ctx.clone());
        self.wire_meter(Which::In);
        self.wire_meter(Which::Mic);
        Some(ctx)
    }

    /// The track a meter analyses (`None` = none).
    pub(super) fn set_meter_track(self: &Rc<Self>, w: Which, track: Option<MediaStreamTrack>) {
        self.a.borrow_mut().meter(w).track = track;
        self.wire_meter(w);
    }

    fn wire_meter(self: &Rc<Self>, w: Which) {
        let (old, track, ctx) = {
            let mut a = self.a.borrow_mut();
            let ctx = a.ctx.clone();
            let m = a.meter(w);
            m.analyser = None;
            (m.source.take(), m.track.clone(), ctx)
        };
        if let Some(source) = old {
            let _ = source.disconnect();
        }
        let (Some(track), Some(ctx)) = (track, ctx) else {
            self.paint_meter(w, SILENCE_DB);
            return;
        };
        if track.ready_state() == MediaStreamTrackState::Ended {
            self.paint_meter(w, SILENCE_DB);
            return;
        }
        let tracks = js_sys::Array::of1(&track);
        let chain = MediaStream::new_with_tracks(&tracks)
            .and_then(|stream| ctx.create_media_stream_source(&stream))
            .and_then(|source| {
                let analyser = ctx.create_analyser()?;
                analyser.set_fft_size(FFT_SIZE);
                analyser.set_smoothing_time_constant(0.0);
                // analysed only, never routed to the speakers (no double playback)
                source.connect_with_audio_node(&analyser)?;
                Ok((source, analyser))
            });
        let Ok((source, analyser)) = chain else {
            self.paint_meter(w, SILENCE_DB);
            return;
        };
        let start = {
            let mut a = self.a.borrow_mut();
            let m = a.meter(w);
            m.source = Some(source);
            m.analyser = Some(analyser);
            m.buf = vec![0.0; FFT_SIZE as usize];
            let start = !a.loop_running;
            if start {
                a.loop_running = true;
                a.last_frame = 0.0;
            }
            start
        };
        if start {
            let me = self.clone();
            request_animation_frame(move || me.meter_frame());
        }
    }

    /// Show a level on a meter (its bar, `data-db`, the voice hold, the incoming card's state).
    pub(super) fn paint_meter(self: &Rc<Self>, w: Which, db: f64) {
        let now = js::perf_now();
        let (voice, has_chain, has_track) = {
            let mut a = self.a.borrow_mut();
            let has_ctx = a.ctx.is_some();
            let m = a.meter(w);
            m.shown = db;
            if db > VOICE_DB {
                m.voice_until = now + VOICE_HOLD_MS;
            }
            (
                now < m.voice_until,
                has_ctx && m.analyser.is_some(),
                m.track.is_some(),
            )
        };
        let view = MeterState {
            style: meter_level_css(db),
            db: meter_db_attr(db),
            active: voice,
        };
        match w {
            Which::In => {
                self.ui.meter_in.set(view);
                self.ui.in_voice.set(voice);
                self.ui
                    .in_state
                    .set(meter_in_state(has_chain, has_track, voice));
            }
            Which::Mic => self.ui.meter_mic.set(view),
        }
    }

    fn meter_frame(self: &Rc<Self>) {
        let now = js::perf_now();
        let mut levels: Vec<(Which, f64)> = Vec::with_capacity(2);
        {
            let mut a = self.a.borrow_mut();
            let dt = frame_dt(now, a.last_frame);
            a.last_frame = now;
            for w in [Which::In, Which::Mic] {
                let m = a.meter(w);
                let Some(analyser) = m.analyser.clone() else {
                    continue;
                };
                analyser.get_float_time_domain_data(&mut m.buf);
                let db = rms_db(&m.buf);
                // Fast attack, steady release: a short word stays readable on the bar.
                levels.push((w, meter_release(db, m.shown, dt)));
            }
            if levels.is_empty() {
                a.loop_running = false;
            }
        }
        if levels.is_empty() {
            return;
        }
        for (w, db) in levels {
            self.paint_meter(w, db);
        }
        let me = self.clone();
        request_animation_frame(move || me.meter_frame());
    }

    // ---- Incoming audio + the autoplay unlock ------------------------------------------------

    /// The session's room track: into the sink and the incoming meter, then play.
    pub(super) fn attach_remote(self: &Rc<Self>, track: MediaStreamTrack) {
        let Some(audio) = self.refs.audio.get_untracked() else {
            return;
        };
        if let Ok(stream) = MediaStream::new_with_tracks(&js_sys::Array::of1(&track)) {
            audio.set_src_object(Some(&stream));
        }
        self.set_meter_track(Which::In, Some(track));
        self.play_remote();
    }

    /// Play the room audio; blocked autoplay shows the one-time "Ťukni pre zvuk" layer.
    pub(super) fn play_remote(self: &Rc<Self>) {
        let Some(audio) = self.refs.audio.get_untracked() else {
            return;
        };
        match audio.play() {
            Ok(p) => {
                let me = self.clone();
                spawn_local(async move {
                    match js::settle(p.into()).await {
                        Ok(_) => me.on_audio_unlocked(),
                        Err(_) => {
                            // Autoplay blocked: the connection is up, the sound waits for a touch.
                            if !me.a.borrow().audio_unlocked {
                                me.ui.tap_layer.set(true);
                            }
                            me.paint_meter(Which::In, SILENCE_DB);
                        }
                    }
                });
            }
            Err(_) => self.on_audio_unlocked(),
        }
    }

    fn on_audio_unlocked(self: &Rc<Self>) {
        self.a.borrow_mut().audio_unlocked = true;
        self.ui.tap_layer.set(false);
        let ctx = if audio_context_allowed() {
            self.ensure_audio_ctx()
        } else {
            None
        };
        resume_if_suspended(ctx.as_ref());
    }

    /// Any real user gesture may start sound: play the room audio if it is paused, and create or
    /// resume the AudioContext for the meters.
    pub(super) fn unlock_audio(self: &Rc<Self>) {
        let ctx = self.ensure_audio_ctx();
        resume_if_suspended(ctx.as_ref());
        let Some(audio) = self.refs.audio.get_untracked() else {
            return;
        };
        if audio.src_object().is_some() {
            if audio.paused() {
                self.play_remote();
            } else {
                self.on_audio_unlocked();
            }
        }
    }

    /// The AudioContext when it exists (the resume on a return to the page, the alarm).
    pub(super) fn audio_ctx(&self) -> Option<AudioContext> {
        self.a.borrow().ctx.clone()
    }

    /// The lost-session alarm: a loud two-tone (880 / 660 Hz x 2), only with a running context.
    pub(super) fn play_lost_alarm(self: &Rc<Self>) {
        let Some(ctx) = self.audio_ctx() else {
            return;
        };
        if ctx.state() != AudioContextState::Running {
            return;
        }
        let now = ctx.current_time();
        for (freq, at) in LOST_ALARM {
            let _ = (|| -> Result<(), JsValue> {
                let osc = ctx.create_oscillator()?;
                let gain = ctx.create_gain()?;
                osc.frequency().set_value(freq);
                let g = gain.gain();
                g.set_value_at_time(0.0, now + at)?;
                g.linear_ramp_to_value_at_time(0.5, now + at + 0.01)?;
                g.set_value_at_time(0.5, now + at + 0.17)?;
                g.linear_ramp_to_value_at_time(0.0, now + at + 0.2)?;
                osc.connect_with_audio_node(&gain)?
                    .connect_with_audio_node(&ctx.destination())?;
                osc.start_with_when(now + at)?;
                osc.stop_with_when(now + at + 0.21)?;
                Ok(())
            })();
        }
        let n: u32 = js::body_data_get("data-lost-alarms")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        js::body_data("data-lost-alarms", &(n + 1).to_string());
    }

    // ---- My microphone (asked for only on the first ON) ----------------------------------------

    /// The mic toggle's look.
    pub(super) fn set_mic_ui(self: &Rc<Self>, state: Mic) {
        self.a.borrow_mut().mic_state = Some(state);
        self.ui.mic.set(state);
        self.render_mic_hint();
    }

    /// "Počujú ťa" only while the session is really up; ON but offline says so.
    pub(super) fn render_mic_hint(&self) {
        let state = self.a.borrow().mic_state.unwrap_or(Mic::Off);
        self.ui.mic_hint.set(state.hint(self.conn()));
    }

    /// The granted mic and whether it is ON, for a new session's offer.
    pub(super) fn mic_for_offer(&self) -> Option<(MediaStreamTrack, bool)> {
        let a = self.a.borrow();
        a.mic_track.clone().map(|t| (t, a.mic_on))
    }

    /// The granted mic track (the E2E's `micTrack`).
    pub fn mic_track(&self) -> Option<MediaStreamTrack> {
        self.a.borrow().mic_track.clone()
    }

    /// The ONE place this page asks for the microphone. A remembered device that is gone falls
    /// back to the default mic once.
    pub async fn acquire_mic(
        self: &Rc<Self>,
        device_id: String,
    ) -> Result<MediaStreamTrack, JsValue> {
        let mut device = device_id;
        let track = loop {
            let media = js::get(&js::navigator(), "mediaDevices");
            if media.is_undefined() || media.is_null() || !js::has_fn(&media, "getUserMedia") {
                return Err(JsValue::from_str("microphone unavailable in this context"));
            }
            let p = js::call(&media, "getUserMedia", &[&mic_constraints(&device)])?;
            match js::settle(p).await {
                Ok(stream) => {
                    let stream: MediaStream = stream.unchecked_into();
                    let first = stream.get_audio_tracks().get(0);
                    if first.is_undefined() {
                        return Err(JsValue::from_str("no audio track"));
                    }
                    break first.unchecked_into::<MediaStreamTrack>();
                }
                Err(e) => {
                    let name = js::get(&e, "name").as_string().unwrap_or_default();
                    if !mic_falls_back(&device, &name) {
                        return Err(e);
                    }
                    if let Some(sel) = self.refs.mic_select.get_untracked() {
                        sel.set_value("");
                    }
                    js::store(MIC_KEY, "");
                    device = String::new();
                }
            }
        };
        let me = self.clone();
        let ended = track.clone();
        let on_ended = Closure::<dyn FnMut(web_sys::Event)>::new(move |_e: web_sys::Event| {
            me.on_mic_ended(&ended);
        });
        let _ = track.add_event_listener_with_callback("ended", on_ended.as_ref().unchecked_ref());
        on_ended.forget();
        let old = self.a.borrow_mut().mic_track.replace(track.clone());
        if let Some(old) = old {
            if old != track {
                old.stop();
            }
        }
        self.refresh_mics();
        Ok(track)
    }

    fn on_mic_ended(self: &Rc<Self>, track: &MediaStreamTrack) {
        let was_on = {
            let mut a = self.a.borrow_mut();
            if a.mic_track.as_ref() != Some(track) {
                return;
            }
            a.mic_track = None;
            std::mem::take(&mut a.mic_on)
        };
        self.set_meter_track(Which::Mic, None);
        if was_on {
            self.set_mic_ui(Mic::Off);
        }
    }

    /// Put the current mic into the live session WITHOUT rebuilding it (intercom#42): a sender
    /// swap, never a renegotiation; on/off is `track.enabled`.
    pub fn push_mic_to_session(self: &Rc<Self>) {
        let Some(pc) = self.current_pc() else {
            return;
        };
        let Some(track) = self.mic_track() else {
            return;
        };
        if self.s.borrow().sent_track.as_ref() == Some(&track) {
            return;
        }
        let audio_tr = pc.get_transceivers().iter().find_map(|t| {
            let t: web_sys::RtcRtpTransceiver = t.unchecked_into();
            (t.receiver().track().kind() == "audio").then_some(t)
        });
        let Some(tr) = audio_tr else {
            return;
        };
        let my = self.gen();
        let p = tr.sender().replace_track(Some(&track));
        let me = self.clone();
        spawn_local(async move {
            let ok = js::settle(p.into()).await.is_ok();
            if my != me.gen() {
                return;
            }
            if ok {
                me.s.borrow_mut().sent_track = Some(track);
            } else {
                me.schedule_reconnect();
            }
        });
    }

    async fn turn_mic_on(self: &Rc<Self>) {
        if self.mic_track().is_none() {
            self.set_mic_ui(Mic::Pending);
            let device = self.selected_mic();
            if self.acquire_mic(device).await.is_err() {
                self.set_mic_ui(Mic::Denied); // the page keeps listening; the next tap asks again
                return;
            }
        }
        let Some(track) = self.mic_track() else {
            return;
        };
        self.a.borrow_mut().mic_on = true;
        track.set_enabled(true);
        self.set_mic_ui(Mic::On);
        self.set_meter_track(Which::Mic, Some(track));
        self.push_mic_to_session();
    }

    fn turn_mic_off(self: &Rc<Self>) {
        let track = {
            let mut a = self.a.borrow_mut();
            a.mic_on = false;
            a.mic_track.clone()
        };
        if let Some(t) = track {
            t.set_enabled(false); // the sender now sends silence
        }
        self.set_mic_ui(Mic::Off);
        self.set_meter_track(Which::Mic, None);
    }

    /// The mic toggle's click.
    pub fn toggle_mic(self: &Rc<Self>) {
        let (state, on) = {
            let a = self.a.borrow();
            (a.mic_state.unwrap_or(Mic::Off), a.mic_on)
        };
        if state == Mic::Pending {
            return;
        }
        if on {
            self.turn_mic_off();
        } else {
            let me = self.clone();
            spawn_local(async move { me.turn_mic_on().await });
        }
    }

    /// The settings sheet's device, else the remembered one.
    fn selected_mic(&self) -> String {
        let current = self
            .refs
            .mic_select
            .get_untracked()
            .map(|s| s.value())
            .unwrap_or_default();
        if current.is_empty() {
            js::load(MIC_KEY)
        } else {
            current
        }
    }

    /// The device list of the settings sheet (the first option, the default mic, stays).
    pub(super) fn refresh_mics(self: &Rc<Self>) {
        let me = self.clone();
        spawn_local(async move {
            let media = js::get(&js::navigator(), "mediaDevices");
            if media.is_undefined() || media.is_null() || !js::has_fn(&media, "enumerateDevices") {
                return;
            }
            let Ok(p) = js::call(&media, "enumerateDevices", &[]) else {
                return;
            };
            // enumerateDevices can reject on a locked-down origin: the default option stays.
            let Ok(devs) = js::settle(p).await else {
                return;
            };
            let Some(select) = me.refs.mic_select.get_untracked() else {
                return;
            };
            let current = me.selected_mic();
            let mics: Vec<(String, String)> = js_sys::Array::from(&devs)
                .iter()
                .filter_map(|d| {
                    let kind = js::get(&d, "kind").as_string().unwrap_or_default();
                    let id = js::get(&d, "deviceId").as_string().unwrap_or_default();
                    let label = js::get(&d, "label").as_string().unwrap_or_default();
                    is_pickable_mic(&kind, &id).then_some((id, label))
                })
                .collect();
            while select.length() > 1 {
                select.remove_with_index(1);
            }
            for (i, (id, label)) in mics.iter().enumerate() {
                if let Ok(opt) =
                    HtmlOptionElement::new_with_text_and_value(&mic_option_label(label, i + 1), id)
                {
                    let _ = select.append_child(&opt);
                }
            }
            if !current.is_empty() && mics.iter().any(|(id, _)| *id == current) {
                select.set_value(&current);
            }
        });
    }

    /// Another device picked in the settings sheet: remembered, and swapped in place when the
    /// mic is already granted.
    pub fn mic_device_changed(self: &Rc<Self>) {
        let value = self
            .refs
            .mic_select
            .get_untracked()
            .map(|s| s.value())
            .unwrap_or_default();
        js::store(MIC_KEY, &value);
        if self.mic_track().is_none() {
            return; // used on the next mic ON
        }
        let me = self.clone();
        spawn_local(async move {
            if me.acquire_mic(value).await.is_err() {
                me.set_mic_ui(Mic::Denied);
                me.a.borrow_mut().mic_on = false;
                return;
            }
            let (track, on) = {
                let a = me.a.borrow();
                (a.mic_track.clone(), a.mic_on)
            };
            if let Some(t) = &track {
                t.set_enabled(on);
            }
            if on {
                me.set_meter_track(Which::Mic, track);
            }
            me.push_mic_to_session();
        });
    }

    /// Whether the mic is ON (the session bar's hint reads it).
    pub fn mic_on(&self) -> bool {
        self.a.borrow().mic_on
    }

    /// The connection state as the mic hint sees it.
    pub fn mic_hint_conn(&self) -> Conn {
        self.conn()
    }
}

/// The mic constraints: the voice processing on, the remembered device exactly.
fn mic_constraints(device_id: &str) -> JsValue {
    let audio = js::object(&[
        ("echoCancellation", JsValue::TRUE),
        ("noiseSuppression", JsValue::TRUE),
        ("autoGainControl", JsValue::TRUE),
    ]);
    if !device_id.is_empty() {
        js::set(
            &audio,
            "deviceId",
            &js::object(&[("exact", JsValue::from_str(device_id))]),
        );
    }
    js::object(&[("audio", audio.into())]).into()
}

/// `play()` succeeding means the page may make sound; Chrome and Safari apply the same rule to an
/// AudioContext. Where the browser can say so explicitly, ask it first.
fn audio_context_allowed() -> bool {
    let nav = js::navigator();
    let activation = js::get(&nav, "userActivation");
    if activation.is_object() && js::get(&activation, "hasBeenActive").is_truthy() {
        return true;
    }
    if js::has_fn(&nav, "getAutoplayPolicy") {
        if let Ok(v) = js::call(
            &nav,
            "getAutoplayPolicy",
            &[&JsValue::from_str("audiocontext")],
        ) {
            return v.as_string().as_deref() == Some("allowed");
        }
        // an older signature: fall through
    }
    true
}

/// `ctx.resume()` when it is suspended (the rejection swallowed).
pub(super) fn resume_if_suspended(ctx: Option<&AudioContext>) {
    if let Some(ctx) = ctx {
        if ctx.state() == AudioContextState::Suspended {
            if let Ok(p) = ctx.resume() {
                js::ignore(&p);
            }
        }
    }
}
