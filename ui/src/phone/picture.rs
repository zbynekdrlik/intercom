//! The phone page's picture (intercom#103): the cutter's picture, H.264 in the phone's own call. One
//! `<video>` shows it full width; a tap toggles fullscreen (the Fullscreen API + a landscape lock),
//! and on iPhone Safari, which has no element fullscreen, the video's own native player.
//!
//! The picture comes and goes without the call changing: the hub sends none to a phone whose line
//! does not carry it, and none while there is no picture at the strih. So the decoded pictures of
//! the call's stats decide what is on the screen, never the track.

use std::rc::Rc;

use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use web_sys::{MediaStream, MediaStreamTrack};

use super::Phone;
use crate::js;
use crate::phone_logic::PictureSeen;

#[derive(Default)]
pub(super) struct PictureState {
    /// The picture moves (the placeholder is hidden).
    shown: bool,
    seen: PictureSeen,
    /// The CSS maximised overlay is on (`.is-max`).
    is_max: bool,
    /// `data-fullscreen`.
    fullscreen: bool,
}

impl Phone {
    /// The session's picture track, into the video; it plays muted, so no browser holds it back for
    /// a touch. A stream of its own: with the sound's the browser would hold the sound for it.
    pub(super) fn attach_picture(&self, track: &MediaStreamTrack) {
        self.p.borrow_mut().seen = PictureSeen::default();
        let Some(video) = self.refs.video.get_untracked() else {
            return;
        };
        if let Ok(stream) = MediaStream::new_with_tracks(&js_sys::Array::of1(track)) {
            video.set_src_object(Some(&stream));
        }
        self.play_picture();
    }

    /// Play the video if it does not (a phone on low battery waits for a touch even when muted, and
    /// the native player may leave it paused).
    pub(super) fn play_picture(&self) {
        let Some(video) = self.refs.video.get_untracked() else {
            return;
        };
        if video.paused() && video.src_object().is_some() {
            if let Ok(p) = video.play() {
                js::ignore(&p);
            }
        }
    }

    /// The pictures decoded so far in this session, every MEDIA_CHECK_MS.
    pub(super) fn picture_decoded(&self, frames: Option<f64>) {
        let moves = self.p.borrow_mut().seen.moves(frames, js::now());
        // Decoded is not yet on the screen, nor ready for the iPhone's player; a paused video
        // decodes on and stands still.
        let video = self.refs.video.get_untracked();
        self.show_picture(moves && video.is_some_and(|v| v.ready_state() >= 2 && !v.paused()));
        self.play_picture();
    }

    pub(super) fn show_picture(&self, on: bool) {
        self.p.borrow_mut().shown = on;
        self.ui.picture.set(on);
    }

    fn sync_fullscreen(&self) {
        let on = {
            let doc = document_value();
            let fs = [
                js::get(&doc, "fullscreenElement"),
                js::get(&doc, "webkitFullscreenElement"),
            ]
            .into_iter()
            .find(|v| !v.is_null() && !v.is_undefined());
            let wrap: Option<JsValue> = self.refs.wrap.get_untracked().map(Into::into);
            let is_wrap = matches!((&fs, &wrap), (Some(a), Some(b)) if a == b);
            is_wrap || self.p.borrow().is_max
        };
        self.p.borrow_mut().fullscreen = on;
        self.ui.fullscreen.set(on);
    }

    /// The document's fullscreen changed (Escape, the browser's own exit).
    pub(super) fn fullscreen_changed(&self) {
        self.sync_fullscreen();
    }

    /// iPhone Safari: no element fullscreen, only a `<video>` goes truly fullscreen (issue 1379). It
    /// must be asked inside the tap and needs the video's metadata.
    fn enter_native_player(&self) -> bool {
        let Some(video) = self.refs.video.get_untracked() else {
            return false;
        };
        js::has_fn(&video, "webkitEnterFullscreen")
            && video.ready_state() >= 1
            && js::call(&video, "webkitEnterFullscreen", &[]).is_ok()
    }

    fn maximise(&self, on: bool) {
        self.p.borrow_mut().is_max = on;
        self.ui.is_max.set(on);
        self.sync_fullscreen();
    }

    fn enter_fullscreen(self: &Rc<Self>) {
        let Some(wrap) = self.refs.wrap.get_untracked() else {
            return;
        };
        let wrap: JsValue = wrap.into();
        let key = ["requestFullscreen", "webkitRequestFullscreen"]
            .into_iter()
            .find(|k| js::get(&wrap, k).is_truthy());
        let Some(key) = key else {
            // iPhone Safari: no element fullscreen: the native video player (issue 1379), else a
            // CSS maximised overlay while that player is not ready yet.
            if !self.enter_native_player() {
                self.maximise(true);
            }
            return;
        };
        let p = match js::call(&wrap, key, &[]) {
            Ok(p) => p,
            Err(_) => {
                self.maximise(true);
                return;
            }
        };
        if js::has_fn(&p, "then") {
            let me = self.clone();
            leptos::task::spawn_local(async move {
                match js::settle(p).await {
                    Ok(_) => lock_landscape(),
                    Err(_) => me.maximise(true),
                }
            });
        } else {
            lock_landscape();
        }
    }

    fn exit_fullscreen(&self) {
        if self.p.borrow().is_max {
            self.maximise(false);
            return;
        }
        let doc = document_value();
        let key = ["exitFullscreen", "webkitExitFullscreen"]
            .into_iter()
            .find(|k| js::get(&doc, k).is_truthy());
        if let Some(key) = key {
            // not in fullscreen any more: nothing to do
            if let Ok(p) = js::call(&doc, key, &[]) {
                js::ignore(&p);
            }
        }
    }

    /// A tap (or Enter / Space) on the picture.
    pub fn toggle_fullscreen(self: &Rc<Self>) {
        let (fullscreen, shown) = {
            let p = self.p.borrow();
            (p.fullscreen, p.shown)
        };
        if fullscreen {
            self.exit_fullscreen();
        } else if shown {
            self.enter_fullscreen(); // nothing to enlarge while there is no picture
        }
    }
}

fn document_value() -> JsValue {
    web_sys::window()
        .and_then(|w| w.document())
        .map(JsValue::from)
        .unwrap_or(JsValue::UNDEFINED)
}

/// A best-effort landscape lock in fullscreen.
fn lock_landscape() {
    let Some(w) = web_sys::window() else {
        return;
    };
    let o = js::get(&js::get(&w, "screen"), "orientation");
    if o.is_object() && js::has_fn(&o, "lock") {
        if let Ok(p) = js::call(&o, "lock", &[&JsValue::from_str("landscape")]) {
            js::ignore(&p);
        }
    }
}
