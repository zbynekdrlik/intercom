//! The usage log's rules (intercom#75, the fleet rule airuleset#1450), plain Rust, tested on the
//! host: which elements are controls, a control's name, whether this browser records at all, an
//! event's shape (the hub's wire, `hub/src/ui_usage.rs`), and the buffer of events not sent yet.
//! The browser glue is [`crate::usage`].

use serde::{Deserialize, Serialize};

/// Where a page sends its batches: its own listener (the phone page `:8790`, the level page
/// `:8791`).
pub const INGEST_PATH: &str = "/api/ui-usage";

/// Every element a person uses: a use of anything inside one is a use of it. A click on bare page
/// (a label, the background) is no control use and is not recorded.
pub const CONTROL_SELECTOR: &str = "button, input, select, textarea, a[href], [role=button]";

/// At most this many events in one batch (the hub refuses more); a buffer that reaches it is sent
/// at once.
pub const MAX_EVENTS: usize = 200;

/// A control name the hub takes is at most this many characters.
pub const MAX_CONTROL_CHARS: usize = 64;

/// The page sends what it recorded this often, when it recorded anything.
pub const FLUSH_EVERY_MS: u64 = 10_000;

/// The localStorage key that turns the log off in one browser (any value): for tools that drive
/// the pages and are not Playwright.
pub const NO_USAGE_KEY: &str = "intercom_no_usage";

/// What the user did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageKind {
    Click,
    Change,
    Submit,
    /// The page was shown (once per load, once it could be seen).
    Page,
}

impl UsageKind {
    /// The DOM event name (`click`, `change`, `submit`) and the wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::Change => "change",
            Self::Submit => "submit",
            Self::Page => "page",
        }
    }
}

/// One use, as the hub stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageEvent {
    /// `Date.now()` (UTC unix ms).
    pub ts_ms: i64,
    /// The page (`levels`, `phone`).
    pub page: String,
    /// The control ([`control_name`]); empty for [`UsageKind::Page`].
    pub control: String,
    pub kind: UsageKind,
}

/// One POST.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageBatch {
    pub events: Vec<UsageEvent>,
}

/// Whether this browser records nothing: an automated session (`navigator.webdriver === true`,
/// which every Playwright run sets) or one carrying the [`NO_USAGE_KEY`] localStorage key.
pub fn excluded(webdriver: bool, no_usage_key: Option<&str>) -> bool {
    webdriver || no_usage_key.is_some()
}

/// A hook value as it goes into a name: lower case, only `a-z 0-9 _ -` (anything else `_`).
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| c.to_ascii_lowercase())
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// A control's name: its nearest `data-role` (this app's hook, songplayer's `data-testid`),
/// prefixed by the nearest `data-name` (the strip's slider: `cam3:slider`) when it has one; with
/// no `data-role` the element's tag as `<tag>`, so a control without a hook shows in the summary as
/// a gap (and the wasm test fails it). At most [`MAX_CONTROL_CHARS`].
pub fn control_name(role: Option<&str>, scope: Option<&str>, tag: &str) -> String {
    let role = role.filter(|r| !r.is_empty());
    let name = match (role, scope.filter(|s| !s.is_empty())) {
        (Some(r), Some(s)) => format!("{}:{}", clean(s), clean(r)),
        (Some(r), None) => clean(r),
        (None, _) => format!("<{}>", clean(tag)),
    };
    name.chars().take(MAX_CONTROL_CHARS).collect()
}

/// Whether a name is a hooked control's (not a `<tag>` gap).
pub fn is_hooked(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('<')
}

/// The events not sent yet.
#[derive(Debug, Default)]
pub struct UsageBuffer {
    events: Vec<UsageEvent>,
}

impl UsageBuffer {
    /// Record `event`. A buffer that reaches [`MAX_EVENTS`] is handed back whole, to be sent at
    /// once (nothing is dropped between two flushes).
    pub fn push(&mut self, event: UsageEvent) -> Option<UsageBatch> {
        self.events.push(event);
        if self.events.len() >= MAX_EVENTS {
            return self.take();
        }
        None
    }

    /// Everything recorded since the last batch, or `None` when nothing was.
    pub fn take(&mut self) -> Option<UsageBatch> {
        if self.events.is_empty() {
            return None;
        }
        Some(UsageBatch {
            events: std::mem::take(&mut self.events),
        })
    }
}
