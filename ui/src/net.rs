//! `fetch` for the pages: the status and the body text, or `Err` when nothing answered. Never a
//! console line: every failure becomes page state.

use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortController, Headers, Request, RequestCache, RequestInit, Response};

use crate::js;

/// An answer: the HTTP status and the body.
pub struct Answer {
    pub ok: bool,
    pub text: String,
}

/// The answer of a `fetch` promise: its status and its whole body.
async fn answer(fetched: js_sys::Promise) -> Result<Answer, ()> {
    let response: Response = JsFuture::from(fetched)
        .await
        .map_err(|_| ())?
        .dyn_into()
        .map_err(|_| ())?;
    let text = JsFuture::from(response.text().map_err(|_| ())?)
        .await
        .map_err(|_| ())?
        .as_string()
        .unwrap_or_default();
    Ok(Answer {
        ok: response.ok(),
        text,
    })
}

async fn send(url: &str, init: &RequestInit) -> Result<Answer, ()> {
    let window = web_sys::window().ok_or(())?;
    let request = Request::new_with_str_and_init(url, init).map_err(|_| ())?;
    answer(window.fetch_with_request(&request)).await
}

/// `GET` without the HTTP cache (`cache: "no-store"`).
pub async fn get_fresh(url: &str) -> Result<Answer, ()> {
    let init = RequestInit::new();
    init.set_method("GET");
    init.set_cache(RequestCache::NoStore);
    send(url, &init).await
}

/// `PUT` a JSON body.
pub async fn put_json(url: &str, body: &str) -> Result<Answer, ()> {
    send_json("PUT", url, body).await
}

/// `POST` a JSON body.
pub async fn post_json(url: &str, body: &str) -> Result<Answer, ()> {
    send_json("POST", url, body).await
}

/// `DELETE` without a body.
pub async fn delete(url: &str) -> Result<Answer, ()> {
    let init = RequestInit::new();
    init.set_method("DELETE");
    send(url, &init).await
}

async fn send_json(method: &str, url: &str, body: &str) -> Result<Answer, ()> {
    let init = RequestInit::new();
    init.set_method(method);
    let headers = Headers::new().map_err(|_| ())?;
    headers
        .set("Content-Type", "application/json")
        .map_err(|_| ())?;
    init.set_headers(&headers);
    init.set_body(&wasm_bindgen::JsValue::from_str(body));
    send(url, &init).await
}

/// `fetch(url, init)` with a plain `init` object built from `(key, value)` pairs (`method`,
/// `cache`, `headers`, `body`, `keepalive`) and an optional abort controller: the phone page's call
/// shape. Never a `Request` object: the phone E2E (quiet-phone.js) reads `init.method` and
/// `init.body` to hold the offer, and web-sys' `RequestInit` has no `keepalive`.
pub async fn fetch_plain(
    url: &str,
    init: &[(&str, JsValue)],
    ctl: Option<&AbortController>,
) -> Result<Answer, ()> {
    let window = web_sys::window().ok_or(())?;
    let init_obj = js::object(init);
    if let Some(c) = ctl {
        js::set(&init_obj, "signal", &c.signal());
    }
    answer(window.fetch_with_str_and_init(url, init_obj.unchecked_ref())).await
}

/// A fire-and-forget [`fetch_plain`] (its rejection swallowed, never awaited).
pub fn fire(url: &str, init: &[(&str, JsValue)]) {
    if let Some(window) = web_sys::window() {
        let p = window.fetch_with_str_and_init(url, js::object(init).unchecked_ref());
        js::ignore(&p);
    }
}

/// A plain `{"content-type": "application/json"}` for [`fetch_plain`] / [`fire`].
pub fn json_headers() -> JsValue {
    js::object(&[("content-type", JsValue::from_str("application/json"))]).into()
}
