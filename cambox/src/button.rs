//! What the power button's events mean (intercom#55, design amendment 1 D). Pure: the events carry
//! their kernel times (CLOCK_MONOTONIC, microseconds) and the caller passes `now` on that clock.
//!
//! camera-box's preview switch reads the same button on its own and implements the same rule. The
//! two share no message, only `button-vectors.json`, which ships with the release:
//!
//! 1. A pass reads `now` first and then drains every device. Only when all were drained does the
//!    watermark move up to `now - 40 ms`.
//! 2. Events up to the watermark are handled in the order (time, device number).
//! 3. An event at or before the watermark from before this pass is late: a loss.
//! 4. Only KEY_POWER with value 1 is a press. A press less than 60 ms after the last accepted one,
//!    on another device, is its echo and is dropped.
//! 5. A second press less than 400 ms after the pending one makes a double. Otherwise the pending
//!    one is a single, decided once the watermark is 400 ms past it (about 440 ms after it).
//! 6. A loss drops the pending press, the echo and the waiting events. Nothing counts until all
//!    devices are open again.
//! 7. The first press that counts comes at least 400 ms after all devices were open, with no press
//!    (an echo counts as one) in the 400 ms before it.

/// How long an event of another device may still arrive.
pub const LATE_US: u64 = 40_000;
/// A press of another device closer than this is the same physical press.
pub const ECHO_US: u64 = 60_000;
/// A second press closer than this makes a double. It is also the quiet time of rule 7.
pub const WINDOW_US: u64 = 400_000;

pub const EV_SYN: u16 = 0;
pub const SYN_DROPPED: u16 = 3;
pub const EV_KEY: u16 = 1;
pub const KEY_POWER: u16 = 116;

/// The most presses waiting for the watermark. More can only come from a broken device.
pub const MAX_WAITING: usize = 1024;

/// One input event, as the kernel reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ButtonEvent {
    pub time_us: u64,
    /// The N of `/dev/input/eventN`.
    pub device: u32,
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Single,
    Double,
    /// Events may be missing: the mic is muted and every device has to be opened again.
    Loss,
}

#[derive(Debug, Default)]
pub struct Classifier {
    /// Presses above the watermark, as (time, device).
    waiting: Vec<(u64, u32)>,
    watermark: Option<u64>,
    state: State,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Not all devices are open: nothing counts.
    #[default]
    Closed,
    /// All are open, and the quiet time counts from here (rule 7).
    Quiet(u64),
    /// The last accepted press (time, device) and the one still waiting for its window.
    Ready {
        last: (u64, u32),
        pending: Option<u64>,
    },
}

impl Classifier {
    /// Every button device is open with its clock set, as of `at_us`.
    pub fn all_open(&mut self, at_us: u64) {
        self.waiting.clear();
        self.state = State::Quiet(at_us);
    }

    /// Rule 6: events may have been lost (or a device disappeared, appeared or was re-opened).
    pub fn loss(&mut self) {
        self.waiting.clear();
        self.state = State::Closed;
    }

    /// Whether nothing has to be decided soon.
    pub fn idle(&self) -> bool {
        let pending = matches!(
            self.state,
            State::Ready {
                pending: Some(_),
                ..
            }
        );
        self.waiting.is_empty() && !pending
    }

    /// One pass: `now_us` was read first, then `events` (in any order). `drained` = every device
    /// was read until it was empty.
    pub fn pass(&mut self, now_us: u64, events: &[ButtonEvent], drained: bool) -> Vec<Decision> {
        if self.state == State::Closed {
            return Vec::new();
        }
        for event in events {
            let late = self.watermark.is_some_and(|w| event.time_us <= w);
            if late || (event.kind, event.code) == (EV_SYN, SYN_DROPPED) {
                self.loss();
                return vec![Decision::Loss];
            }
            if (event.kind, event.code, event.value) == (EV_KEY, KEY_POWER, 1) {
                if self.waiting.len() == MAX_WAITING {
                    self.loss();
                    return vec![Decision::Loss];
                }
                self.waiting.push((event.time_us, event.device));
            }
        }
        if !drained {
            return Vec::new();
        }
        let watermark = self
            .watermark
            .unwrap_or(0)
            .max(now_us.saturating_sub(LATE_US));
        self.watermark = Some(watermark);
        self.waiting.sort_unstable();
        let due = self.waiting.partition_point(|&(time, _)| time <= watermark);
        let mut decisions = Vec::new();
        for press in self.waiting.drain(..due).collect::<Vec<_>>() {
            decisions.extend(self.press(press));
        }
        decisions.extend(self.expire(watermark));
        decisions
    }

    fn press(&mut self, (time, device): (u64, u32)) -> Option<Decision> {
        match self.state {
            State::Closed => None,
            State::Quiet(since) if time < since.saturating_add(WINDOW_US) => {
                // Ignored, but it starts the quiet time again.
                self.state = State::Quiet(since.max(time));
                None
            }
            State::Quiet(_) => {
                self.state = State::Ready {
                    last: (time, device),
                    pending: Some(time),
                };
                None
            }
            State::Ready { last, .. } if last.1 != device && time - last.0 < ECHO_US => None,
            State::Ready { .. } => {
                let single = self.expire(time);
                let State::Ready { pending, .. } = self.state else {
                    return single;
                };
                let double = pending.is_some();
                self.state = State::Ready {
                    last: (time, device),
                    pending: (!double).then_some(time),
                };
                single.or(double.then_some(Decision::Double))
            }
        }
    }

    /// The pending press is a single once `at` is past its window.
    fn expire(&mut self, at: u64) -> Option<Decision> {
        let State::Ready {
            pending: Some(first),
            last,
        } = self.state
        else {
            return None;
        };
        if at < first.saturating_add(WINDOW_US) {
            return None;
        }
        self.state = State::Ready {
            last,
            pending: None,
        };
        Some(Decision::Single)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        schema_version: u32,
        #[serde(rename = "about")]
        _about: Vec<String>,
        late_us: u64,
        echo_us: u64,
        window_us: u64,
        vectors: Vec<Vector>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Vector {
        name: String,
        steps: Vec<Step>,
        expect: Vec<Expect>,
        intercom_muted_at_end: bool,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Step {
        AllOpenUs(u64),
        Pass {
            now_us: u64,
            drained: bool,
            events: Vec<Event>,
        },
        #[allow(dead_code)] // the reason is for the reader of the file
        Loss(String),
    }

    #[derive(Deserialize, Clone, Copy)]
    struct Event {
        device: u32,
        time_us: u64,
        kind: u16,
        code: u16,
        value: i32,
    }

    #[derive(Deserialize, Debug, PartialEq)]
    struct Expect {
        step: usize,
        decision: String,
    }

    fn file() -> File {
        serde_json::from_str(include_str!("../button-vectors.json")).unwrap()
    }

    #[test]
    fn the_vector_file_has_this_codes_limits() {
        let f = file();
        assert_eq!(f.schema_version, 1);
        assert_eq!(
            (f.late_us, f.echo_us, f.window_us),
            (LATE_US, ECHO_US, WINDOW_US)
        );
    }

    #[test]
    fn every_vector_decides_as_expected() {
        for vector in file().vectors {
            let mut classifier = Classifier::default();
            let mut muted = true;
            let mut got = Vec::new();
            for (step, action) in vector.steps.iter().enumerate() {
                match action {
                    Step::AllOpenUs(at) => classifier.all_open(*at),
                    Step::Loss(_) => {
                        classifier.loss();
                        muted = true;
                    }
                    Step::Pass {
                        now_us,
                        drained,
                        events,
                    } => {
                        let events: Vec<ButtonEvent> = events
                            .iter()
                            .map(|e| ButtonEvent {
                                time_us: e.time_us,
                                device: e.device,
                                kind: e.kind,
                                code: e.code,
                                value: e.value,
                            })
                            .collect();
                        for decision in classifier.pass(*now_us, &events, *drained) {
                            let name = match decision {
                                Decision::Single => {
                                    muted = !muted;
                                    "single"
                                }
                                Decision::Double => "double",
                                Decision::Loss => {
                                    muted = true;
                                    "loss"
                                }
                            };
                            got.push(Expect {
                                step,
                                decision: name.to_string(),
                            });
                        }
                    }
                }
            }
            assert_eq!(got, vector.expect, "{}", vector.name);
            assert_eq!(muted, vector.intercom_muted_at_end, "{}", vector.name);
        }
    }

    #[test]
    fn a_flood_of_presses_that_never_drains_is_a_loss() {
        let mut classifier = Classifier::default();
        classifier.all_open(0);
        let press = |n: u64| ButtonEvent {
            time_us: 1_000_000 + n,
            device: 0,
            kind: EV_KEY,
            code: KEY_POWER,
            value: 1,
        };
        let flood: Vec<ButtonEvent> = (0..256).map(press).collect();
        for _ in 0..4 {
            assert_eq!(classifier.pass(2_000_000, &flood, false), []);
        }
        assert_eq!(
            classifier.pass(2_000_000, &[press(999)], false),
            [Decision::Loss]
        );
        assert!(classifier.idle());
    }

    #[test]
    fn it_is_idle_only_with_nothing_to_decide() {
        let mut classifier = Classifier::default();
        assert!(classifier.idle());
        classifier.all_open(0);
        let press = ButtonEvent {
            time_us: 1_000_000,
            device: 0,
            kind: EV_KEY,
            code: KEY_POWER,
            value: 1,
        };
        classifier.pass(1_000_000, &[press], true);
        assert!(!classifier.idle(), "waiting for late events");
        classifier.pass(1_100_000, &[], true);
        assert!(!classifier.idle(), "waiting for its window");
        assert_eq!(classifier.pass(2_000_000, &[], true), [Decision::Single]);
        assert!(classifier.idle());
    }
}
