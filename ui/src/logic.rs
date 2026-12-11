//! The level mixer's plain-Rust logic (intercom#48): the API bodies, the number formats the page
//! shows and writes into its `data-*` hooks, the meter, the status line and one strip's send
//! state machine. No DOM and no WASM here, so `cargo test` runs all of it on the host; the
//! components in `levels` only wire these to signals and to `fetch`.
//!
//! The behaviour is the one `web/levels.js` had (intercom#34/#38), number for number: the E2E
//! spec `tests/e2e/levels.spec.js` reads these strings back unchanged.

use serde::{Deserialize, Serialize};

/// How often the page re-reads `/api/levels` (the meter and changes from another window).
pub const POLL_MS: u32 = 1000;
/// A dragged fader sends at most one change per this many ms (the `change` event sends at once).
pub const SEND_THROTTLE_MS: u32 = 120;
/// The bottom of the output meter.
pub const METER_FLOOR_DB: f64 = -60.0;
/// The fader's step (the range input's `step`).
pub const FADER_STEP_DB: f64 = 0.5;

/// One slider of `GET /api/levels` (the fields the page uses).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Level {
    pub name: String,
    #[serde(default)]
    pub label: String,
    pub db: f64,
    pub muted: bool,
    pub min_db: f64,
    pub max_db: f64,
    /// What it trims (`"cam3"` = every channel of a participant, `"prog:1"` = one channel).
    #[serde(default)]
    pub sources: Vec<String>,
    /// Only `true` makes the master strip (`level.master === true` in the old page).
    #[serde(default)]
    pub master: Option<bool>,
}

impl Level {
    pub fn is_master(&self) -> bool {
        self.master == Some(true)
    }
}

/// One trimmed output's meter.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Output {
    #[serde(default)]
    pub participant: String,
    #[serde(default)]
    pub out_level_dbfs: Option<f64>,
}

/// `GET /api/levels`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LevelsBody {
    pub levels: Vec<Level>,
    #[serde(default)]
    pub outputs: Vec<Output>,
    /// The alive pip's switch (intercom#36); absent on a hub with no listener leg.
    #[serde(default)]
    pub pip: Option<Pip>,
    /// Each camera's mic (intercom#80); absent on a hub with no camera or before #80.
    #[serde(default)]
    pub cameras: Vec<CameraMic>,
}

/// One camera on `GET /api/levels` `cameras` (intercom#80).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CameraMic {
    /// The hub's participant name (`cam3`).
    pub name: String,
    /// Its stream arrives, so the cameraman's mic is open.
    #[serde(default)]
    pub mic_live: bool,
    /// What its headset plays (intercom#53); absent from a hub before #53.
    #[serde(default)]
    pub headset: Option<Headset>,
}

/// A camera's headset proof (intercom#53, `cameras[].headset`): the box's own report of what it
/// played, judged by the hub against its mix.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Headset {
    /// `no_proof` / `ok` / `silent_while_fed` / `reports_stopped` / `gone`.
    pub state: String,
    /// `green` / `red` / `grey`.
    pub color: String,
    #[serde(default)]
    pub played_db: Option<f64>,
    #[serde(default)]
    pub tone: Option<ToneResult>,
}

/// The last test tone's result (`cameras[].headset.tone`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ToneResult {
    /// `playing` / `heard` / `not_heard` / `no_report` / `inconclusive`.
    pub result: String,
}

/// The camera's headset, `None` when the hub gives none.
pub fn headset_of<'a>(cameras: &'a [CameraMic], name: &str) -> Option<&'a Headset> {
    cameras
        .iter()
        .find(|c| c.name == name)
        .and_then(|c| c.headset.as_ref())
}

/// The headset's colour for `data-color`: grey without a proof.
pub fn headset_color(headset: Option<&Headset>) -> &'static str {
    match headset.map(|h| h.color.as_str()) {
        Some("green") => "green",
        Some("red") => "red",
        _ => "grey",
    }
}

/// The headset's state under the strip, in Slovak. Grey is never an alarm (camera-box: an
/// in-program camera has no report).
pub fn headset_text(headset: Option<&Headset>) -> &'static str {
    match headset.map(|h| h.state.as_str()) {
        Some("ok") => "Slúchadlá hrajú",
        Some("silent_while_fed") => "Slúchadlá TICHO!",
        Some("reports_stopped") => "Slúchadlá nehlásia!",
        Some("gone") => "Kamera nehlási",
        _ => "Slúchadlá bez dôkazu",
    }
}

/// The last test tone's result, in Slovak; empty before the first test.
pub fn tone_text(headset: Option<&Headset>) -> &'static str {
    match headset
        .and_then(|h| h.tone.as_ref())
        .map(|t| t.result.as_str())
    {
        Some("playing") => "Test: hrá tón…",
        Some("heard") => "Test: tón prešiel",
        Some("not_heard") => "Test: tón NEPREŠIEL",
        Some("no_report") => "Test: bez hlásenia",
        Some("inconclusive") => "Test: nerozhodný, skús v tichu",
        _ => "",
    }
}

/// Whether the test tone can prove anything now: only a camera that reports (green, or red
/// while it plays silence); the hub refuses the others (an in-program camera, a stopped box).
pub fn headset_testable(headset: Option<&Headset>) -> bool {
    matches!(
        headset.map(|h| h.state.as_str()),
        Some("ok") | Some("silent_while_fed")
    )
}

/// The route that plays the test tone into a camera's headset (intercom#53).
pub fn tone_path(camera: &str) -> String {
    format!("/api/cambox/{}/tone", encode_component(camera))
}

/// The tone route's body: exactly `{}`.
pub const TONE_BODY: &str = "{}";

/// The test button under a camera's strip.
pub const HEADSET_TEST_LABEL: &str = "Test slúchadiel";

/// After a tone started, its button waits this long (the 2 s tone + the 2.5 s the result waits
/// for reports).
pub const TONE_HOLD_MS: u32 = 5000;

/// The camera a strip belongs to: the strip's ONLY source is that camera, whole (`["cam3"]`).
/// The master, a group slider and a one-channel source have no mic switch.
pub fn camera_of(level: &Level, cameras: &[CameraMic]) -> Option<String> {
    match level.sources.as_slice() {
        [only] if !level.is_master() && cameras.iter().any(|c| &c.name == only) => {
            Some(only.clone())
        }
        _ => None,
    }
}

/// Whether `name`'s mic is open now.
pub fn mic_is_live(cameras: &[CameraMic], name: &str) -> bool {
    cameras.iter().any(|c| c.name == name && c.mic_live)
}

/// The route that switches a camera's mic off; the hub allows only a-z 0-9 _ - in names.
pub fn mute_path(camera: &str) -> String {
    format!("/api/cambox/{}/mute", encode_component(camera))
}

/// The mute route's body: exactly `{}` (the hub refuses anything else).
pub const MUTE_BODY: &str = "{}";

/// The mic's state under the strip.
pub fn mic_state_text(live: bool) -> &'static str {
    if live {
        "Mikrofón zapnutý"
    } else {
        "Mikrofón vypnutý"
    }
}

/// The button that switches a cameraman's mic off (never on: he does that with his button).
pub const MIC_OFF_LABEL: &str = "Vypnúť mikrofón";

/// After the mute command went out, the button stays disabled until a poll shows the mic off, or
/// at most this long. The hub counts a mic live for 1 s after its last packet, publishes its
/// snapshot once a second and the page polls once a second: about 3 s in the worst case.
pub const MIC_OFF_HOLD_MS: u32 = 5000;

/// The alive pip (intercom#36): the hub's short tone in every cameraman's ear every
/// `interval_s` seconds, `GET /api/levels` `pip` and the `POST /api/pip` answer.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Pip {
    pub enabled: bool,
    pub interval_s: u32,
    /// Only in the POST answer: whether the state file took it.
    #[serde(default)]
    pub saved: Option<bool>,
}

/// The `POST /api/pip` body: exactly `{"enabled": <bool>}` (the hub denies unknown fields).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PostPip {
    pub enabled: bool,
}

/// Where the pip's switch is changed.
pub const PIP_PATH: &str = "/api/pip";

pub fn pip_body(enabled: bool) -> String {
    serde_json::to_string(&PostPip { enabled }).expect("one plain field always serializes")
}

pub fn parse_pip(text: &str) -> Result<Pip, String> {
    serde_json::from_str(text).map_err(|e| format!("bad /api/pip answer: {e}"))
}

/// The switch's label: `Pípanie v slúchadlách (každých 10 s)`.
pub fn pip_label(interval_s: u32) -> String {
    format!("Pípanie v slúchadlách (každých {interval_s} s)")
}

/// The switch's state as it shows: what it is now.
pub fn pip_state_text(enabled: bool) -> &'static str {
    if enabled {
        "Zapnuté"
    } else {
        "Vypnuté"
    }
}

/// The `PUT /api/levels/{name}` answer: the slider as it now is and whether it was stored.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PutAnswer {
    pub db: f64,
    pub muted: bool,
    pub saved: bool,
}

/// The `PUT /api/levels/{name}` body: exactly these two fields (the hub denies unknown ones).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PutLevel {
    pub db: f64,
    pub muted: bool,
}

pub fn parse_levels(text: &str) -> Result<LevelsBody, String> {
    serde_json::from_str(text).map_err(|e| format!("bad /api/levels body: {e}"))
}

pub fn parse_put_answer(text: &str) -> Result<PutAnswer, String> {
    serde_json::from_str(text).map_err(|e| format!("bad PUT answer: {e}"))
}

pub fn put_body(db: f64, muted: bool) -> String {
    serde_json::to_string(&PutLevel { db, muted }).expect("two plain fields always serialize")
}

/// The API path of one slider (`encodeURIComponent` of a name the hub only allows as a-z 0-9 _ -).
pub fn level_path(name: &str) -> String {
    format!("/api/levels/{}", encode_component(name))
}

/// `encodeURIComponent`.
fn encode_component(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A number as JavaScript's `String(n)` writes it for the values this page holds (no exponent:
/// dB values within -120 .. +24): the shortest round-trip digits, `-0` as `0`.
pub fn js_num(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    format!("{v}")
}

/// JavaScript's `Math.round` (halves toward +infinity).
pub fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}

/// JavaScript's `n.toFixed(1)` for these magnitudes (a `-0.0` reads `0.0`).
pub(crate) fn fixed1(v: f64) -> String {
    let s = format!("{v:.1}");
    if s == "-0.0" {
        "0.0".into()
    } else {
        s
    }
}

/// A strip's dB line: `+3.5 dB`, `0.0 dB`, `-12.0 dB` (one decimal, a plus above 0).
pub fn fmt_db(db: f64) -> String {
    let v = js_round(db * 10.0) / 10.0;
    format!("{}{} dB", if v > 0.0 { "+" } else { "" }, fixed1(v))
}

/// What a strip's dB line shows: its value, or `stlmené` while muted.
pub fn strip_db_text(db: f64, muted: bool) -> String {
    if muted {
        "stlmené".into()
    } else {
        fmt_db(db)
    }
}

/// The mute button's text: what a press will do.
pub fn mute_text(muted: bool) -> &'static str {
    if muted {
        "Zapnúť"
    } else {
        "Stlmiť"
    }
}

/// A fader position read from the range input, snapped to its 0.5 dB step and clamped into the
/// slider's range (the browser already does this; an unparsable value keeps `fallback`).
pub fn fader_db(value: &str, min_db: f64, max_db: f64, fallback: f64) -> f64 {
    let Ok(v) = value.trim().parse::<f64>() else {
        return fallback;
    };
    if !v.is_finite() {
        return fallback;
    }
    let snapped = min_db + ((v - min_db) / FADER_STEP_DB).round() * FADER_STEP_DB;
    snapped.clamp(min_db, max_db)
}

/// The output meter as the page shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct MeterView {
    /// `data-db` of the meter.
    pub db_attr: String,
    /// `data-hot`: `None` keeps whatever it was (the old page left it alone with no reading).
    pub hot: Option<bool>,
    /// The fill's CSS height, `"37.5%"`.
    pub height: String,
    /// The value under the meter.
    pub text: String,
}

/// The meter of the first trimmed output (the cutters' cans).
pub fn meter_view(outputs: &[Output]) -> MeterView {
    let Some(db) = outputs.first().and_then(|o| o.out_level_dbfs) else {
        return MeterView {
            db_attr: "-120".into(),
            hot: None,
            height: "0%".into(),
            text: "— dB".into(),
        };
    };
    let pct = (((db - METER_FLOOR_DB) / -METER_FLOOR_DB) * 100.0).clamp(0.0, 100.0);
    MeterView {
        db_attr: js_num(db),
        hot: Some(db > -3.0),
        height: format!("{}%", fixed1(pct)),
        text: if db <= -119.0 {
            "ticho".into()
        } else {
            format!("{} dB", js_num(js_round(db)))
        },
    }
}

/// The status line's state (`data-state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusState {
    Loading,
    Good,
    Warn,
    Bad,
}

impl StatusState {
    pub fn as_str(self) -> &'static str {
        match self {
            StatusState::Loading => "loading",
            StatusState::Good => "good",
            StatusState::Warn => "warn",
            StatusState::Bad => "bad",
        }
    }
}

/// The status line: its state and its Slovak text.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub state: StatusState,
    pub text: String,
}

impl Status {
    pub fn new(state: StatusState, text: impl Into<String>) -> Self {
        Status {
            state,
            text: text.into(),
        }
    }
    pub fn loading() -> Self {
        Status::new(StatusState::Loading, "Načítavam…")
    }
    pub fn connected() -> Self {
        Status::new(StatusState::Good, "Pripojené")
    }
    pub fn unreachable() -> Self {
        Status::new(StatusState::Bad, "Hub nedostupný — skúšam znova")
    }
    /// The hub started the test tone into `label`'s headset (intercom#53).
    pub fn tone_started(label: &str) -> Self {
        Status::new(
            StatusState::Good,
            format!("{label}: testovací tón v slúchadlách (2 s)"),
        )
    }
    pub fn send_failed() -> Self {
        Status::new(StatusState::Bad, "Hub nedostupný — zmena sa neuložila")
    }
    pub fn refused(body: &str) -> Self {
        Status::new(StatusState::Bad, format!("Hub zmenu odmietol: {body}"))
    }
    /// The hub sent `label`'s box the mute command (intercom#80). Only that: whether the mic
    /// really went off is what the strip's mic state shows next.
    pub fn mic_off(label: &str) -> Self {
        Status::new(
            StatusState::Good,
            format!("{label}: príkaz na vypnutie mikrofónu odoslaný"),
        )
    }
    /// After the hub took a change: stored, or applied but not stored.
    pub fn saved(saved: bool) -> Self {
        if saved {
            Status::new(StatusState::Good, "Pripojené — uložené")
        } else {
            Status::new(
                StatusState::Warn,
                "Platí, ale neuložilo sa (po reštarte sa vráti)",
            )
        }
    }
}

/// What a successful poll does to the status line: `Pripojené` unless it already says good or
/// warn (a save's message stays until the next failure).
pub fn status_after_poll(current: StatusState) -> Option<Status> {
    match current {
        StatusState::Good | StatusState::Warn => None,
        _ => Some(Status::connected()),
    }
}

/// How a PUT ended.
#[derive(Debug, Clone, PartialEq)]
pub enum SendOutcome {
    /// 200 with the answer.
    Answer(PutAnswer),
    /// Another status, with the body text.
    Refused(String),
    /// No answer at all (network).
    Failed,
}

/// What the page does after a PUT ended.
#[derive(Debug, Clone, PartialEq)]
pub struct SendEffect {
    pub status: Status,
    /// `data-saved` of the strip, when the hub answered.
    pub saved: Option<bool>,
    /// The hub's value to show (only when nothing newer is pending and no drag runs).
    pub apply: Option<(f64, bool)>,
    /// Send again at once: a newer value arrived while this one was in flight.
    pub resend: bool,
}

/// One strip's state: the value shown and the send bookkeeping. One request per strip is in
/// flight at a time; a newer value that arrives meanwhile is sent right after it, so the hub always
/// ends on the last position. A poll never overwrites a strip that is busy.
#[derive(Debug, Clone, PartialEq)]
pub struct StripState {
    pub name: String,
    pub min_db: f64,
    pub max_db: f64,
    pub db: f64,
    pub muted: bool,
    pub dragging: bool,
    pub inflight: bool,
    pub dirty: bool,
    /// A throttled send is scheduled.
    pub timer: bool,
}

impl StripState {
    pub fn new(level: &Level) -> Self {
        StripState {
            name: level.name.clone(),
            min_db: level.min_db,
            max_db: level.max_db,
            db: level.db,
            muted: level.muted,
            dragging: false,
            inflight: false,
            dirty: false,
            timer: false,
        }
    }

    pub fn busy(&self) -> bool {
        self.dragging || self.inflight || self.dirty
    }

    pub fn pointer_down(&mut self) {
        self.dragging = true;
    }

    pub fn pointer_up(&mut self) {
        self.dragging = false;
    }

    /// The range moved (`input`): show it; `true` = schedule the throttled send (none scheduled).
    pub fn input(&mut self, value: &str) -> bool {
        self.db = fader_db(value, self.min_db, self.max_db, self.db);
        if self.timer {
            false
        } else {
            self.timer = true;
            true
        }
    }

    /// The browser refused the throttle timer: nothing is pending, the caller sends at once.
    pub fn schedule_failed(&mut self) {
        self.timer = false;
    }

    /// The throttle timer fired.
    pub fn timer_fired(&mut self) {
        self.timer = false;
    }

    /// The range was let go or stepped (`change`): the value, the drag ended; `true` = a
    /// throttled send was pending and must be cancelled (the caller sends now).
    pub fn change(&mut self, value: &str) -> bool {
        self.dragging = false;
        self.db = fader_db(value, self.min_db, self.max_db, self.db);
        std::mem::replace(&mut self.timer, false)
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
    }

    /// Start a send: the body to PUT, or `None` when one is in flight (this one follows it).
    pub fn begin_send(&mut self) -> Option<PutLevel> {
        if self.inflight {
            self.dirty = true;
            return None;
        }
        self.inflight = true;
        self.dirty = false;
        Some(PutLevel {
            db: self.db,
            muted: self.muted,
        })
    }

    /// A send ended.
    pub fn finish_send(&mut self, outcome: SendOutcome) -> SendEffect {
        let mut effect = match outcome {
            SendOutcome::Answer(a) => SendEffect {
                status: Status::saved(a.saved),
                saved: Some(a.saved),
                apply: (!self.dirty && !self.dragging).then_some((a.db, a.muted)),
                resend: false,
            },
            SendOutcome::Refused(body) => SendEffect {
                status: Status::refused(&body),
                saved: None,
                apply: None,
                resend: false,
            },
            SendOutcome::Failed => SendEffect {
                status: Status::send_failed(),
                saved: None,
                apply: None,
                resend: false,
            },
        };
        if let Some((db, muted)) = effect.apply {
            self.apply_server(db, muted);
        }
        self.inflight = false;
        effect.resend = self.dirty;
        effect
    }

    /// The hub's value replaces the shown one.
    pub fn apply_server(&mut self, db: f64, muted: bool) {
        self.db = db;
        self.muted = muted;
    }

    /// A poll's value for this strip: applied unless the strip is busy; `true` = applied.
    pub fn poll(&mut self, level: &Level) -> bool {
        if self.busy() {
            return false;
        }
        self.apply_server(level.db, level.muted);
        true
    }
}
