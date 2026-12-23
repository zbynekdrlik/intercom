//! "Kameramani" on the cutter's level page (intercom#115): the phones that wait for his yes or no
//! (the tray's window asks the same question, so this is the way in when the tray does not run)
//! and the approved ones with their last login and a remove button. Removing takes two clicks: it
//! ends a running session, which in a service must not happen by one slip. Hidden on a hub that
//! lets every phone in (`GET /api/access` = `null`).

use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;

use crate::net;

/// How often the list is read.
const POLL: Duration = Duration::from_secs(2);
/// How long the remove button waits for its second click.
const CONFIRM: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Waiting {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Phone {
    pub id: String,
    pub name: String,
    pub last_login_s: i64,
}

/// `GET /api/access`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AccessBody {
    pub waiting: Vec<Waiting>,
    /// How many more ask while there is no room.
    pub more: usize,
    /// Refused in the last minutes: a yes takes the no back.
    pub refused: Vec<Waiting>,
    pub phones: Vec<Phone>,
}

/// The list as the page holds it.
#[derive(Clone, Copy)]
pub struct PhoneList {
    /// `None` = the hub asks nobody.
    pub body: RwSignal<Option<AccessBody>>,
    /// The phone whose remove button was clicked once.
    pub confirm: RwSignal<Option<String>>,
}

impl PhoneList {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        PhoneList {
            body: RwSignal::new(None),
            confirm: RwSignal::new(None),
        }
    }

    /// Read the list now and every [`POLL`]; a hub without one is asked once.
    pub fn start(self) {
        spawn_local(async move {
            if self.read().await {
                set_timeout(move || self.start(), POLL);
            }
        });
    }

    /// `false` = this hub has no list. A failed read keeps what is shown.
    async fn read(self) -> bool {
        let Ok(answer) = net::get_fresh("/api/access").await else {
            return true;
        };
        match serde_json::from_str::<Option<AccessBody>>(&answer.text) {
            Ok(body) if answer.ok => {
                let asks = body.is_some();
                if self.body.get_untracked() != body {
                    self.body.set(body);
                }
                asks
            }
            _ => true,
        }
    }

    fn answer(self, id: String, yes: bool) {
        spawn_local(async move {
            let url = format!("/api/access/{id}");
            let _ = net::post_json(&url, &format!("{{\"approve\":{yes}}}")).await;
            self.read().await;
        });
    }

    /// The first click asks, the second within [`CONFIRM`] removes.
    fn remove(self, id: String) {
        if self.confirm.get_untracked().as_ref() != Some(&id) {
            self.confirm.set(Some(id));
            set_timeout(move || self.confirm.set(None), CONFIRM);
            return;
        }
        self.confirm.set(None);
        spawn_local(async move {
            let _ = net::delete(&format!("/api/access/{id}")).await;
            self.read().await;
        });
    }
}

/// `23. 12. 2026` in the computer's own time.
fn day(unix_s: i64) -> String {
    let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(unix_s as f64 * 1000.0));
    format!(
        "{}. {}. {}",
        d.get_date(),
        d.get_month() + 1,
        d.get_full_year()
    )
}

#[component]
pub fn PhonesPanel(list: PhoneList) -> impl IntoView {
    let waiting = move || list.body.get().map(|b| b.waiting).unwrap_or_default();
    let refused = move || list.body.get().map(|b| b.refused).unwrap_or_default();
    let more = move || list.body.with(|b| b.as_ref().map_or(0, |b| b.more));
    let phones = move || list.body.get().map(|b| b.phones).unwrap_or_default();
    view! {
        <Show when=move || list.body.with(Option::is_some)>
            <section class="phones" data-role="phones" aria-label="Kameramani">
                <h2>"Kameramani s prístupom"</h2>
                <ul>
                    <For each=waiting key=|w| (w.id.clone(), w.name.clone()) let:w>
                        {
                            let (yes, no) = (w.id.clone(), w.id.clone());
                            view! {
                                <li class="is-waiting" data-role="phone-waiting">
                                    <span class="phone-name">{w.name}</span>
                                    <span class="phone-day">"chce sa pripojiť"</span>
                                    <button
                                        type="button"
                                        data-role="phone-yes"
                                        on:click=move |_| list.answer(yes.clone(), true)
                                    >
                                        "Pustiť"
                                    </button>
                                    <button
                                        type="button"
                                        data-role="phone-no"
                                        on:click=move |_| list.answer(no.clone(), false)
                                    >
                                        "Nepustiť"
                                    </button>
                                </li>
                            }
                        }
                    </For>
                    <Show when=move || { more() > 0 }>
                        <li data-role="phones-more">{move || format!("Ďalší čakajú: {}", more())}</li>
                    </Show>
                    <For each=refused key=|w| (w.id.clone(), w.name.clone()) let:w>
                        {
                            let yes = w.id.clone();
                            view! {
                                <li data-role="phone-refused">
                                    <span class="phone-name">{w.name}</span>
                                    <span class="phone-day">"nepustený"</span>
                                    <button
                                        type="button"
                                        data-role="phone-yes-after-no"
                                        on:click=move |_| list.answer(yes.clone(), true)
                                    >
                                        "Predsa pustiť"
                                    </button>
                                </li>
                            }
                        }
                    </For>
                    <For
                        each=phones
                        key=|p| (p.id.clone(), p.name.clone(), p.last_login_s)
                        let:p
                    >
                        {
                            let (click, shown) = (p.id.clone(), p.id.clone());
                            view! {
                                <li data-role="phone-approved">
                                    <span class="phone-name">{p.name}</span>
                                    <span class="phone-day">
                                        {format!("naposledy {}", day(p.last_login_s))}
                                    </span>
                                    <button
                                        type="button"
                                        data-role="phone-remove"
                                        on:click=move |_| list.remove(click.clone())
                                    >
                                        {move || {
                                            if list.confirm.get().as_ref() == Some(&shown) {
                                                "Naozaj odobrať?"
                                            } else {
                                                "Odobrať"
                                            }
                                        }}
                                    </button>
                                </li>
                            }
                        }
                    </For>
                </ul>
            </section>
        </Show>
    }
}
