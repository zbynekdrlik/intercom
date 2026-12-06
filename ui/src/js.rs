//! Small helpers over `js_sys::Reflect` for the phone page (intercom#48 phase B).
//!
//! The old page feature-detected every optional browser API at the moment it used it
//! (`navigator.wakeLock`, `navigator.mediaSession`, `webkitEnterFullscreen`, `screen.orientation`,
//! `navigator.userActivation`, ...), and the E2E replaces some of them on the page (a fake wake
//! lock, a deleted `requestFullscreen`). web-sys binds several of these only behind
//! `web_sys_unstable_apis` or not at all (`webkitEnterFullscreen`, `webkitRequestFullscreen`), and
//! a typed binding cannot ask "is it there?". So those go through `Reflect`: look the property up
//! when it is used, call it only when it is a function. No JS shim file is needed.

use std::cell::RefCell;
use std::future::Future;

use js_sys::{Function, Object, Promise, Reflect};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

/// `target[key]`, `undefined` when it cannot be read.
pub fn get(target: &JsValue, key: &str) -> JsValue {
    Reflect::get(target, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
}

/// `target[key] = value`; a refused write is ignored (the old page's `try {} catch {}`).
pub fn set(target: &JsValue, key: &str, value: &JsValue) {
    let _ = Reflect::set(target, &JsValue::from_str(key), value);
}

/// Whether `target[key]` is a function (`typeof x === "function"`).
pub fn has_fn(target: &JsValue, key: &str) -> bool {
    get(target, key).is_function()
}

/// `target[key](...args)`: `Err` when it is not a function or it throws.
pub fn call(target: &JsValue, key: &str, args: &[&JsValue]) -> Result<JsValue, JsValue> {
    let f: Function = get(target, key)
        .dyn_into()
        .map_err(|_| JsValue::from_str("not a function"))?;
    let list = js_sys::Array::new();
    for a in args {
        list.push(a);
    }
    f.apply(target, &list)
}

/// A plain object from `(key, value)` pairs.
pub fn object(pairs: &[(&str, JsValue)]) -> Object {
    let o = Object::new();
    for (k, v) in pairs {
        set(&o, k, v);
    }
    o
}

/// The one `() => {}` every swallowed promise shares.
type Noop = Closure<dyn FnMut(JsValue)>;

thread_local! {
    static NOOP: RefCell<Option<Noop>> = const { RefCell::new(None) };
}

/// `p.catch(() => {})` on a value that may be a promise: a fire-and-forget promise never becomes
/// an "Uncaught (in promise)" console line.
pub fn ignore(p: &JsValue) {
    if !has_fn(p, "catch") {
        return;
    }
    NOOP.with(|cell| {
        let mut slot = cell.borrow_mut();
        let noop = slot.get_or_insert_with(|| Closure::new(|_: JsValue| {}));
        let _ = call(p, "catch", &[noop.as_ref()]);
    });
}

/// Await a value that may be a promise (a non-promise resolves to itself).
pub async fn settle(p: JsValue) -> Result<JsValue, JsValue> {
    match p.dyn_into::<Promise>() {
        Ok(promise) => JsFuture::from(promise).await,
        Err(v) => Ok(v),
    }
}

/// `Date.now()`, read through the page's `Date` each time (an E2E shifts it to fake a freeze).
pub fn now() -> f64 {
    js_sys::Date::now()
}

/// `performance.now()` (0 without a `performance`).
pub fn perf_now() -> f64 {
    web_sys::window()
        .and_then(|w| w.performance())
        .map(|p| p.now())
        .unwrap_or(0.0)
}

/// A promise that resolves after `ms` (`setTimeout`).
pub fn sleep(ms: u64) -> impl Future<Output = ()> {
    let promise = Promise::new(&mut |resolve, _reject| {
        if let Some(w) = web_sys::window() {
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(
                &resolve,
                i32::try_from(ms).unwrap_or(i32::MAX),
            );
        }
    });
    async move {
        let _ = JsFuture::from(promise).await;
    }
}

/// `document.body.dataset[name] = value` as its `data-*` attribute.
pub fn body_data(attr: &str, value: &str) {
    if let Some(body) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.body())
    {
        let _ = body.set_attribute(attr, value);
    }
}

/// The `data-*` attribute of the body, when set.
pub fn body_data_get(attr: &str) -> Option<String> {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.body())
        .and_then(|b| b.get_attribute(attr))
}

/// `navigator` as a plain value.
pub fn navigator() -> JsValue {
    web_sys::window()
        .map(|w| JsValue::from(w.navigator()))
        .unwrap_or(JsValue::UNDEFINED)
}

/// `document.visibilityState === "visible"`, read through the property each time (an E2E
/// redefines it).
pub fn page_visible() -> bool {
    let doc = web_sys::window()
        .and_then(|w| w.document())
        .map(JsValue::from)
        .unwrap_or(JsValue::UNDEFINED);
    get(&doc, "visibilityState").as_string().as_deref() == Some("visible")
}

/// `localStorage.getItem(key) || ""`; private mode just forgets.
pub fn load(key: &str) -> String {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(key).ok().flatten())
        .unwrap_or_default()
}

/// `localStorage.setItem(key, value)`; unavailable storage just does not persist.
pub fn store(key: &str, value: &str) {
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.set_item(key, value);
    }
}

/// A function on `window` under `name` (the E2E hooks; the old page's top-level functions).
pub fn expose_fn(name: &str, f: Closure<dyn Fn() -> JsValue>) {
    if let Some(w) = web_sys::window() {
        set(&w, name, f.as_ref());
    }
    f.forget();
}

/// A read-only getter on `window` under `name` (the old page's top-level `let` bindings).
pub fn expose_getter(name: &str, f: Closure<dyn Fn() -> JsValue>) {
    if let Some(w) = web_sys::window() {
        let desc = object(&[("get", f.as_ref().clone()), ("configurable", JsValue::TRUE)]);
        let _ = Reflect::define_property(&w, &JsValue::from_str(name), &desc);
    }
    f.forget();
}
