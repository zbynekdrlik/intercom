//! The away episode's browser side (intercom#36): the network listeners, the connection type, the
//! page's last sign of life in localStorage (so a reload or an iOS kill is still a comeback, and a
//! fresh page can say how the old one ended). The
//! decisions are `crate::phone_away` (host-tested).

use std::rc::Rc;

use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use super::Phone;
use crate::js;
use crate::phone_away::{AliveRecord, PageLife, ALIVE_KEY};
use crate::phone_logic::Conn;

/// `navigator.connection.type` (Android Chromium); `None` where the browser has none (iOS).
pub(super) fn net_type() -> Option<String> {
    let conn = js::get(&js::navigator(), "connection");
    if conn.is_undefined() || conn.is_null() {
        return None;
    }
    js::get(&conn, "type").as_string()
}

/// The page load's navigation type (`navigate` / `reload` / `back_forward`), when the browser says.
fn navigation_type() -> Option<String> {
    let window: JsValue = web_sys::window()?.into();
    let perf = js::get(&window, "performance");
    if perf.is_undefined() || perf.is_null() {
        return None;
    }
    let entries = js::call(
        &perf,
        "getEntriesByType",
        &[&JsValue::from_str("navigation")],
    )
    .ok()?;
    let first = js_sys::Reflect::get(&entries, &JsValue::from_f64(0.0)).ok()?;
    if first.is_undefined() || first.is_null() {
        return None;
    }
    js::get(&first, "type").as_string()
}

impl Phone {
    /// At boot: a previous page of this phone alive within the reload window opens the episode, and
    /// how the last connected page ended is kept for this page's offers until it connects.
    pub(super) fn note_reload(&self) {
        if let Some(found) = AliveRecord::parse(&js::load(ALIVE_KEY)) {
            let nav_reload = navigation_type().as_deref() == Some("reload");
            let old = found.old_page(nav_reload);
            self.away.borrow_mut().found(js::now(), &old);
            *self.last_page.borrow_mut() = Some(old);
        }
        self.store_alive();
    }

    /// The page's last sign of life (every freeze tick, each visibility change, a connect, a close).
    pub(super) fn store_alive(&self) {
        let (hidden, closed) = self.hidden_since_and_closed();
        let record = AliveRecord {
            page: PageLife {
                t: js::now(),
                hidden,
                online: js::get(&js::navigator(), "onLine")
                    .as_bool()
                    .unwrap_or(true),
                connected: self.conn() == Conn::Connected,
                closed,
                phone: self.last_short_id(),
                reload: false,
            },
            last: self.last_page.borrow().clone(),
        };
        js::store(ALIVE_KEY, &record.to_json());
    }

    /// `offline`, and `navigator.connection`'s `change` where it exists (`online` reconnects in
    /// `system::install_listeners` and notes itself there).
    pub(super) fn install_away_listeners(self: &Rc<Self>) {
        let Some(window) = web_sys::window() else {
            return;
        };
        let me = self.clone();
        let off = Closure::<dyn FnMut(web_sys::Event)>::new(move |_e: web_sys::Event| {
            me.away.borrow_mut().offline(js::now());
        });
        let _ = window.add_event_listener_with_callback("offline", off.as_ref().unchecked_ref());
        off.forget();
        let conn = js::get(&js::navigator(), "connection");
        if conn.is_undefined() || conn.is_null() {
            return;
        }
        let Ok(target) = conn.dyn_into::<web_sys::EventTarget>() else {
            return;
        };
        // `change` also fires on rtt / downlink / effectiveType moves: only a TYPE change (Wi-Fi
        // <-> mobile data) is a network change (review round 1).
        let me = self.clone();
        let mut last = net_type();
        let change = Closure::<dyn FnMut(web_sys::Event)>::new(move |_e: web_sys::Event| {
            let now_type = net_type();
            if now_type != last {
                last = now_type;
                me.away.borrow_mut().net_change(js::now());
            }
        });
        let _ = target.add_event_listener_with_callback("change", change.as_ref().unchecked_ref());
        change.forget();
    }
}
