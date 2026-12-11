//! The usage log in the browser (intercom#75): ONE capture-phase listener on `document` for each
//! of `click`, `change` and `submit`, so every control is covered, a new one too, with no
//! per-control code; plus one `page` event per load once the page can be seen. The rules are
//! [`crate::usage_logic`] (host-tested); this module only wires the browser.
//!
//! - Installed once by [`crate::start`] for the page the shell names (never in the wasm tests,
//!   which mount components themselves). Nothing is installed in an automated session
//!   (`navigator.webdriver`) or a browser with the [`NO_USAGE_KEY`] localStorage key.
//! - An event names the control it happened in ([`control_for`]: a `submit` its form); outside a
//!   control it is ignored.
//! - The events wait in a buffer and go to the page's own listener (`POST /api/ui-usage`) every
//!   [`FLUSH_EVERY_MS`] when there are any, at once at [`crate::usage_logic::MAX_EVENTS`], and by
//!   `navigator.sendBeacon` when the page is hidden or left. A batch that fails is dropped: the
//!   log is statistics, never a status line or a console line of the page's own.

use std::cell::RefCell;
use std::time::Duration;

use leptos::prelude::set_interval;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Element, Event};

use crate::js;
use crate::usage_logic::{
    control_name, excluded, UsageBatch, UsageBuffer, UsageEvent, UsageKind, CONTROL_SELECTOR,
    FLUSH_EVERY_MS, INGEST_PATH, NO_USAGE_KEY,
};

thread_local! {
    static BUFFER: RefCell<UsageBuffer> = RefCell::new(UsageBuffer::default());
    /// The page view is owed until the page can be seen (a hidden tray window loading the page).
    static VIEW_OWED: RefCell<bool> = const { RefCell::new(true) };
}

/// The name of the control `target` is in, or `None` when it is in none ([`CONTROL_SELECTOR`]).
pub fn control_of(target: &Element) -> Option<String> {
    let control = target.closest(CONTROL_SELECTOR).ok().flatten()?;
    Some(name_of(&control))
}

/// The name of the control an event of `kind` on `target` is a use of: a `submit` is the form's
/// own (its target is the `<form>`), every other kind the control the target is in.
pub fn control_for(kind: UsageKind, target: &Element) -> Option<String> {
    if kind == UsageKind::Submit {
        return Some(name_of(target));
    }
    control_of(target)
}

/// A control element's name: its nearest `data-role`, scoped by its nearest `data-name`.
fn name_of(control: &Element) -> String {
    let role = control
        .closest("[data-role]")
        .ok()
        .flatten()
        .and_then(|e| e.get_attribute("data-role"));
    let scope = control
        .closest("[data-name]")
        .ok()
        .flatten()
        .and_then(|e| e.get_attribute("data-name"));
    control_name(role.as_deref(), scope.as_deref(), &control.tag_name())
}

/// `navigator.webdriver === true` (read through the property: the usage E2E redefines it).
fn webdriver() -> bool {
    js::get(&js::navigator(), "webdriver").as_bool() == Some(true)
}

/// Install the log for `page` (`levels`, `phone`).
pub fn install(page: &'static str) {
    let key = web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(NO_USAGE_KEY).ok().flatten());
    if excluded(webdriver(), key.as_deref()) {
        return;
    }
    let Some(document) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    for kind in [UsageKind::Click, UsageKind::Change, UsageKind::Submit] {
        let listener = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
            let Some(target) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
                return;
            };
            if let Some(control) = control_for(kind, &target) {
                record(UsageEvent {
                    ts_ms: js::now() as i64,
                    page: page.to_owned(),
                    control,
                    kind,
                });
            }
        });
        // Capture phase: recorded before the control's own handler runs (a handler may remove
        // the element, e.g. a sheet closing).
        let _ = document.add_event_listener_with_callback_and_bool(
            kind.as_str(),
            listener.as_ref().unchecked_ref(),
            true,
        );
        listener.forget();
    }
    let on_visibility = Closure::<dyn FnMut(Event)>::new(move |_ev: Event| {
        if js::page_visible() {
            view_if_owed(page);
        } else {
            beacon();
        }
    });
    let _ = document.add_event_listener_with_callback(
        "visibilitychange",
        on_visibility.as_ref().unchecked_ref(),
    );
    on_visibility.forget();
    if let Some(window) = web_sys::window() {
        let on_hide = Closure::<dyn FnMut(Event)>::new(move |_ev: Event| beacon());
        let _ =
            window.add_event_listener_with_callback("pagehide", on_hide.as_ref().unchecked_ref());
        on_hide.forget();
    }
    set_interval(flush, Duration::from_millis(FLUSH_EVERY_MS));
    if js::page_visible() {
        view_if_owed(page);
    }
}

/// Record the page view once, the first time the page can be seen.
fn view_if_owed(page: &'static str) {
    let owed = VIEW_OWED.with(|v| std::mem::replace(&mut *v.borrow_mut(), false));
    if owed {
        record(UsageEvent {
            ts_ms: js::now() as i64,
            page: page.to_owned(),
            control: String::new(),
            kind: UsageKind::Page,
        });
    }
}

fn record(event: UsageEvent) {
    let full = BUFFER.with(|b| b.borrow_mut().push(event));
    if let Some(batch) = full {
        send(batch);
    }
}

/// The periodic flush: whatever was recorded since the last one.
fn flush() {
    if let Some(batch) = BUFFER.with(|b| b.borrow_mut().take()) {
        send(batch);
    }
}

fn send(batch: UsageBatch) {
    let Ok(body) = serde_json::to_string(&batch) else {
        return;
    };
    leptos::task::spawn_local(async move {
        // A lost batch is statistics, never page state.
        let _ = crate::net::post_json(INGEST_PATH, &body).await;
    });
}

/// The page is being hidden or left: hand what is waiting to the browser, which sends it even
/// after the page is gone.
fn beacon() {
    let Some(batch) = BUFFER.with(|b| b.borrow_mut().take()) else {
        return;
    };
    let Ok(body) = serde_json::to_string(&batch) else {
        return;
    };
    let nav = js::navigator();
    if js::has_fn(&nav, "sendBeacon") {
        let _ = js::call(
            &nav,
            "sendBeacon",
            &[&JsValue::from_str(INGEST_PATH), &JsValue::from_str(&body)],
        );
    } else {
        send(batch);
    }
}
