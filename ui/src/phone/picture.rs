//! The phone page's picture (intercom#48 phase B): the cutter's MJPEG picture full width, a tap
//! toggles fullscreen (the Fullscreen API + a landscape lock, else a CSS maximised overlay), and on
//! iPhone Safari the native video player fed by a mirror canvas (issue 1379).

use std::rc::Rc;
use std::time::Duration;

use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement};

use super::Phone;
use crate::js;
use crate::phone_logic::{NATIVE_IDLE_MS, NATIVE_LIVE_MS};

/// The picture part of the old page's globals.
#[derive(Default)]
pub(super) struct PictureState {
    /// The hub answered the last `/api/state` poll.
    pub hub_reachable: bool,
    /// The `<img>` shows the stream (the placeholder is hidden).
    pub shown: bool,
    /// The CSS maximised overlay is on (`.is-max`).
    pub is_max: bool,
    /// `data-fullscreen`.
    pub fullscreen: bool,
    /// The native player's mirror (created on the first armed picture).
    pub native_canvas: Option<HtmlCanvasElement>,
    native_ctx: Option<CanvasRenderingContext2d>,
    native_timer: Option<IntervalHandle>,
    native_live: bool,
}

impl Phone {
    fn show_picture(&self, on: bool) {
        self.p.borrow_mut().shown = on;
        self.ui.picture.set(on);
    }

    /// The hub is up (or not), from its poll.
    pub(super) fn set_hub_reachable(&self, up: bool) {
        self.p.borrow_mut().hub_reachable = up;
    }

    /// Only ATTEMPT the picture once the hub is reachable: a bare `<img src>` to a missing route
    /// would log a 404. While the hub is down the placeholder stays, silently.
    pub(super) fn try_picture(&self) {
        {
            let p = self.p.borrow();
            if !p.hub_reachable || p.shown {
                return;
            }
        }
        if let Some(img) = self.refs.img.get_untracked() {
            img.set_src(&format!(
                "/interkom.mjpeg?t={}",
                crate::logic::js_num(js::now())
            ));
        }
    }

    /// The `<img>` loaded (a frame of the stream).
    pub fn picture_loaded(self: &Rc<Self>) {
        self.show_picture(true);
        self.arm_native_player();
    }

    /// The stream ended (the hub closes a stale one after 5 s) or is not there yet: the
    /// placeholder, and the retry timer tries again.
    pub fn picture_failed(&self) {
        self.show_picture(false);
    }

    /// The picture retry: every PICTURE_RETRY_MS while the hub is up and the picture is not.
    pub(super) fn retry_picture(&self) {
        let due = {
            let p = self.p.borrow();
            p.hub_reachable && !p.shown
        };
        if due {
            self.try_picture();
        }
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

    // ---- iPhone: the native video player (issue 1379) ------------------------------------------
    // iPhone Safari has no element Fullscreen API; only a <video> can go truly fullscreen
    // (webkitEnterFullscreen). The picture is an MJPEG <img>, so it is mirrored into a canvas
    // whose captureStream() feeds a muted playsinline video, armed as soon as the picture loads
    // (webkitEnterFullscreen must run inside the tap and needs the video's metadata). Browsers with
    // the Fullscreen API never arm it.

    fn native_player_supported(&self) -> bool {
        let (Some(wrap), Some(video)) = (
            self.refs.wrap.get_untracked(),
            self.refs.video.get_untracked(),
        ) else {
            return false;
        };
        let wrap: JsValue = wrap.into();
        let element_fs = js::get(&wrap, "requestFullscreen").is_truthy()
            || js::get(&wrap, "webkitRequestFullscreen").is_truthy();
        let canvas_proto = web_sys::window()
            .map(|w| js::get(&js::get(&w, "HTMLCanvasElement"), "prototype"))
            .unwrap_or(JsValue::UNDEFINED);
        !element_fs
            && js::has_fn(&video, "webkitEnterFullscreen")
            && js::has_fn(&canvas_proto, "captureStream")
    }

    fn draw_native(&self) {
        let Some(img) = self.refs.img.get_untracked() else {
            return;
        };
        let p = self.p.borrow();
        let (Some(ctx), Some(canvas)) = (&p.native_ctx, &p.native_canvas) else {
            return;
        };
        if !p.shown || img.natural_width() == 0 {
            return;
        }
        // a frame the image cannot hand out right now: the next tick draws again
        let _ = ctx.draw_image_with_html_image_element_and_dw_and_dh(
            &img,
            0.0,
            0.0,
            f64::from(canvas.width()),
            f64::from(canvas.height()),
        );
    }

    fn schedule_native(self: &Rc<Self>) {
        let live = {
            let mut p = self.p.borrow_mut();
            if let Some(t) = p.native_timer.take() {
                t.clear();
            }
            p.native_live
        };
        let me = self.clone();
        let every = if live { NATIVE_LIVE_MS } else { NATIVE_IDLE_MS };
        let timer =
            set_interval_with_handle(move || me.draw_native(), Duration::from_millis(every)).ok();
        self.p.borrow_mut().native_timer = timer;
    }

    fn arm_native_player(self: &Rc<Self>) {
        if !self.native_player_supported() {
            return;
        }
        let (Some(img), Some(video)) = (
            self.refs.img.get_untracked(),
            self.refs.video.get_untracked(),
        ) else {
            return;
        };
        let (w, h) = (img.natural_width(), img.natural_height());
        if w == 0 || h == 0 {
            return;
        }
        if self.p.borrow().native_canvas.is_none() {
            let canvas: Option<HtmlCanvasElement> = web_sys::window()
                .and_then(|win| win.document())
                .and_then(|d| d.create_element("canvas").ok())
                .and_then(|e| e.dyn_into().ok());
            let Some(canvas) = canvas else {
                return;
            };
            let ctx: Option<CanvasRenderingContext2d> = canvas
                .get_context("2d")
                .ok()
                .flatten()
                .and_then(|c| c.dyn_into().ok());
            let mut p = self.p.borrow_mut();
            p.native_canvas = Some(canvas);
            p.native_ctx = ctx;
        }
        let Some(canvas) = self.p.borrow().native_canvas.clone() else {
            return;
        };
        if canvas.width() != w || canvas.height() != h {
            canvas.set_width(w);
            canvas.set_height(h);
        }
        self.draw_native();
        if video.src_object().is_none() {
            if let Ok(stream) = canvas.capture_stream() {
                video.set_src_object(Some(&stream));
                if let Ok(p) = video.play() {
                    js::ignore(&p);
                }
            }
        }
        self.schedule_native();
    }

    /// The native player opened / closed: the mirror's rate follows.
    pub(super) fn native_fullscreen(self: &Rc<Self>, live: bool) {
        self.p.borrow_mut().native_live = live;
        self.schedule_native();
        if !live {
            // the native player can pause the video on exit; keep it primed for the next tap
            if let Some(video) = self.refs.video.get_untracked() {
                if let Ok(p) = video.play() {
                    js::ignore(&p);
                }
            }
        }
    }

    fn enter_native_player(&self) -> bool {
        let Some(video) = self.refs.video.get_untracked() else {
            return false;
        };
        if !self.native_player_supported()
            || video.src_object().is_none()
            || video.ready_state() < 1
        {
            return false;
        }
        js::call(&video, "webkitEnterFullscreen", &[]).is_ok()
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

    /// The mirror canvas (the E2E's `nativeCanvas`).
    pub fn native_canvas(&self) -> Option<HtmlCanvasElement> {
        self.p.borrow().native_canvas.clone()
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
