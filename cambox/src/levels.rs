//! What the headset path played, second by second (intercom#59, #53). The audio loop and the
//! receiver only keep peaks and counters with plain arithmetic; the monitor thread takes them once
//! a second, hands them to [`HeadsetWatch`] and logs what it returns. Only levels, never audio,
//! leave this module.
//!
//! - **`headset_path`**: `silent_while_fed` = the hub's return audio arrived above
//!   [`FED_DBFS`] but what was written to the card stayed at the floor ([`SILENT_DBFS`]) for more
//!   than [`SILENT_SECONDS`] s; `no_feed` = no second above [`FED_DBFS`] for [`NO_FEED_SECONDS`]
//!   s (a hub from v1.9.42 sends a -30 dBFS pip every 10 s, so a live hub is never `no_feed`);
//!   `ok` otherwise.
//! - **`playback_starved`**: the card took fewer than [`STARVED_RATIO`] of the frames a second
//!   holds, 47520 (cam5 6.12.2026: 38 dips to 47472..47898 samples/s with a clean hub feed; this
//!   catches the deepest, 47472..47505, not the shallow ones).
//!
//! Each change of either is ONE log line (a warn going bad, an info coming back), never a line a
//! second.

use crate::wire::SAMPLE_RATE;

/// The quietest level shown.
pub const FLOOR_DBFS: f64 = -120.0;
/// A second of return audio above this is "fed". The hub's alive pip alone is -30 dBFS.
pub const FED_DBFS: f64 = -50.0;
/// A written peak at or below this is silence (a sample of 1 is -90.3 dBFS).
pub const SILENT_DBFS: f64 = -90.0;
/// `silent_while_fed` after more silent seconds than this.
pub const SILENT_SECONDS: u32 = 3;
/// `no_feed` after this many seconds without a fed one (the pip comes every 10 s).
pub const NO_FEED_SECONDS: u32 = 12;
/// A second in which the card took fewer frames than this share of the rate is starved.
pub const STARVED_RATIO: f64 = 0.99;
/// Seconds per window (one journal line each).
pub const WINDOW_SECONDS: u32 = 10;

/// The peak of 16-bit samples as dBFS, never below [`FLOOR_DBFS`].
pub fn dbfs(peak: u32) -> f64 {
    let level = (f64::from(peak) / 32_768.0).log10() * 20.0;
    let level = (level * 10.0).round() / 10.0;
    level.max(FLOOR_DBFS)
}

/// The largest absolute sample.
pub fn peak(samples: &[i16]) -> u16 {
    samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0)
}

/// One second of the headset path. `None` = not measured in that second.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Second {
    /// The hub's return audio as it arrived, before the queue.
    pub received_dbfs: Option<f64>,
    /// What was written to the card.
    pub written_dbfs: Option<f64>,
    /// Frames the card took, per second.
    pub consumed_per_s: Option<f64>,
    pub underruns: u64,
    pub short_writes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadsetPath {
    Ok,
    SilentWhileFed,
    NoFeed,
}

impl HeadsetPath {
    /// The headset report's code for it (intercom#53).
    pub fn wire(self) -> intercom_vban::BoxPath {
        match self {
            HeadsetPath::Ok => intercom_vban::BoxPath::Ok,
            HeadsetPath::SilentWhileFed => intercom_vban::BoxPath::SilentWhileFed,
            HeadsetPath::NoFeed => intercom_vban::BoxPath::NoFeed,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            HeadsetPath::Ok => "ok",
            HeadsetPath::SilentWhileFed => "silent_while_fed",
            HeadsetPath::NoFeed => "no_feed",
        }
    }
}

/// Something to log.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Return audio arrives, the card is written silence.
    SilentWhileFed {
        seconds: u32,
        received_dbfs: f64,
    },
    /// The path plays again (or the feed stopped).
    PathBack {
        now: HeadsetPath,
    },
    Starved {
        consumed_per_s: f64,
        expected: f64,
    },
    StarvedOver {
        consumed_per_s: f64,
    },
}

impl Event {
    /// Going bad is a warning, coming back an info line.
    pub fn is_warning(&self) -> bool {
        matches!(self, Event::SilentWhileFed { .. } | Event::Starved { .. })
    }
}

/// The lowest and highest of a value over a window.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize)]
pub struct Range {
    pub min: Option<f64>,
    pub max: Option<f64>,
}

impl Range {
    fn add(&mut self, value: Option<f64>) {
        let Some(value) = value else { return };
        self.min = Some(self.min.map_or(value, |m| m.min(value)));
        self.max = Some(self.max.map_or(value, |m| m.max(value)));
    }
}

/// One finished window. A `null` min/max = not measured in any of its seconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize)]
pub struct Window {
    pub seconds: u32,
    pub received_peak_dbfs: Range,
    pub written_peak_dbfs: Range,
    pub consumed_frames_per_s: Range,
    pub underruns: u64,
    pub short_writes: u64,
    /// Seconds in which the path was `silent_while_fed`, and starved.
    pub silent_while_fed_seconds: u32,
    pub starved_seconds: u32,
}

#[derive(Debug)]
pub struct HeadsetWatch {
    path: HeadsetPath,
    starved: bool,
    silent_run: u32,
    /// The loudest fed second of the silent run whose NEXT second was silent too.
    fed_in_run: Option<f64>,
    /// The last second's received level, when it was fed and silent: it counts once the next
    /// second is silent too. Return audio plays ~25 ms after it arrives (the queue and the lead),
    /// so audio that arrives at the end of a second is written in the next one.
    pending_fed: Option<f64>,
    since_fed: Option<u32>,
    window: Window,
}

impl Default for HeadsetWatch {
    fn default() -> Self {
        HeadsetWatch {
            path: HeadsetPath::NoFeed,
            starved: false,
            silent_run: 0,
            fed_in_run: None,
            pending_fed: None,
            since_fed: None,
            window: Window::default(),
        }
    }
}

fn fmt(value: Option<f64>) -> String {
    value.map_or("-".to_string(), |v| format!("{v:.1}"))
}

impl Window {
    /// The journal line.
    pub fn line(&self) -> String {
        let range = |r: &Range| format!("{}..{}", fmt(r.min), fmt(r.max));
        format!(
            "levels {} s: received {} dBFS, written {} dBFS, consumed {} frames/s, underruns {}, short writes {}, silent while fed {} s, starved {} s",
            self.seconds,
            range(&self.received_peak_dbfs),
            range(&self.written_peak_dbfs),
            range(&self.consumed_frames_per_s),
            self.underruns,
            self.short_writes,
            self.silent_while_fed_seconds,
            self.starved_seconds
        )
    }
}

impl HeadsetWatch {
    pub fn path(&self) -> HeadsetPath {
        self.path
    }

    pub fn starved(&self) -> bool {
        self.starved
    }

    /// One more second. Returns what changed and, every [`WINDOW_SECONDS`], the finished window.
    pub fn observe(&mut self, second: &Second) -> (Vec<Event>, Option<Window>) {
        let mut events = Vec::new();
        let fed = second.received_dbfs.filter(|&d| d > FED_DBFS);
        self.since_fed = if fed.is_some() {
            Some(0)
        } else {
            self.since_fed.map(|s| s.saturating_add(1))
        };
        // Nothing written (the card is not open) tells nothing about the path: the run waits.
        match second.written_dbfs.map(|d| d <= SILENT_DBFS) {
            Some(true) => {
                self.silent_run += 1;
                if let Some(level) = self.pending_fed.take() {
                    self.fed_in_run = Some(self.fed_in_run.map_or(level, |l: f64| l.max(level)));
                }
                self.pending_fed = fed;
            }
            Some(false) => {
                self.silent_run = 0;
                self.fed_in_run = None;
                self.pending_fed = None;
            }
            None => {}
        }
        // A hub that stopped sending: no longer "fed".
        if self.since_fed.is_none_or(|s| s >= NO_FEED_SECONDS) {
            self.fed_in_run = None;
            self.pending_fed = None;
        }

        let path = match (self.fed_in_run, self.since_fed) {
            (Some(_), _) if self.silent_run > SILENT_SECONDS => HeadsetPath::SilentWhileFed,
            (_, Some(s)) if s < NO_FEED_SECONDS => HeadsetPath::Ok,
            _ => HeadsetPath::NoFeed,
        };
        if path != self.path {
            if path == HeadsetPath::SilentWhileFed {
                events.push(Event::SilentWhileFed {
                    seconds: self.silent_run,
                    received_dbfs: self.fed_in_run.unwrap_or(FLOOR_DBFS),
                });
            } else if self.path == HeadsetPath::SilentWhileFed {
                events.push(Event::PathBack { now: path });
            }
            self.path = path;
        }

        if let Some(consumed) = second.consumed_per_s {
            let expected = f64::from(SAMPLE_RATE);
            let starved = consumed < expected * STARVED_RATIO;
            if starved && !self.starved {
                events.push(Event::Starved {
                    consumed_per_s: consumed,
                    expected,
                });
            } else if !starved && self.starved {
                events.push(Event::StarvedOver {
                    consumed_per_s: consumed,
                });
            }
            self.starved = starved;
        }

        let w = &mut self.window;
        w.seconds += 1;
        w.received_peak_dbfs.add(second.received_dbfs);
        w.written_peak_dbfs.add(second.written_dbfs);
        w.consumed_frames_per_s.add(second.consumed_per_s);
        w.underruns += second.underruns;
        w.short_writes += second.short_writes;
        w.silent_while_fed_seconds += u32::from(self.path == HeadsetPath::SilentWhileFed);
        w.starved_seconds += u32::from(self.starved);
        let done = (w.seconds >= WINDOW_SECONDS).then(|| std::mem::take(w));
        (events, done)
    }
}

/// The log line of an event.
pub fn event_line(event: &Event) -> String {
    match event {
        Event::SilentWhileFed {
            seconds,
            received_dbfs,
        } => format!(
            "headset path silent while fed: return audio arrives (up to {received_dbfs:.1} dBFS) but the card was written silence for {seconds} s"
        ),
        Event::PathBack { now } => match now {
            HeadsetPath::NoFeed => format!(
                "headset path no longer silent while fed: no return audio above {FED_DBFS} dBFS for {NO_FEED_SECONDS} s (now no_feed)"
            ),
            _ => format!("headset path plays again (now {})", now.code()),
        },
        Event::Starved {
            consumed_per_s,
            expected,
        } => format!(
            "playback starved: the card took {consumed_per_s:.1} of {expected:.0} frames in a second"
        ),
        Event::StarvedOver { consumed_per_s } => {
            format!("playback no longer starved: the card took {consumed_per_s:.1} frames in a second")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FED: Second = Second {
        received_dbfs: Some(-30.0),
        written_dbfs: Some(-12.0),
        consumed_per_s: Some(48_000.0),
        underruns: 0,
        short_writes: 0,
    };

    fn silent(received: Option<f64>) -> Second {
        Second {
            received_dbfs: received,
            written_dbfs: Some(FLOOR_DBFS),
            ..FED
        }
    }

    fn feed(watch: &mut HeadsetWatch, seconds: &[Second]) -> Vec<Event> {
        seconds.iter().flat_map(|s| watch.observe(s).0).collect()
    }

    #[test]
    fn the_level_math() {
        assert_eq!(dbfs(0), FLOOR_DBFS);
        assert_eq!(dbfs(32_768), 0.0);
        assert_eq!(dbfs(16_384), -6.0);
        assert_eq!(dbfs(1), -90.3);
        assert_eq!(dbfs(104), -50.0);
        assert_eq!(peak(&[3, -7, 5]), 7);
        assert_eq!(peak(&[i16::MIN]), 32_768);
        assert_eq!(peak(&[]), 0);
    }

    #[test]
    fn a_fed_path_that_writes_silence_warns_once_after_more_than_three_seconds_and_recovers_once() {
        let mut watch = HeadsetWatch::default();
        assert_eq!(feed(&mut watch, &[FED]), []);
        assert_eq!(watch.path(), HeadsetPath::Ok);
        let quiet = silent(Some(-120.0));
        // The pip arrives in the first silent second, then only silence comes in.
        let events = feed(&mut watch, &[silent(Some(-30.0)), quiet, quiet]);
        assert_eq!(events, []);
        assert_eq!(watch.path(), HeadsetPath::Ok, "3 s is not more than 3 s");
        let events = feed(&mut watch, &[quiet]);
        assert_eq!(
            events,
            [Event::SilentWhileFed {
                seconds: 4,
                received_dbfs: -30.0
            }]
        );
        assert_eq!(watch.path(), HeadsetPath::SilentWhileFed);
        assert_eq!(feed(&mut watch, &[silent(Some(-20.0)); 20]), [], "once");
        let back = feed(&mut watch, &[FED, FED]);
        assert_eq!(
            back,
            [Event::PathBack {
                now: HeadsetPath::Ok
            }]
        );
    }

    #[test]
    fn a_silent_card_without_feed_is_no_feed_not_silent_while_fed() {
        let mut watch = HeadsetWatch::default();
        assert_eq!(feed(&mut watch, &[silent(None); 30]), []);
        assert_eq!(watch.path(), HeadsetPath::NoFeed);
        // Quiet return audio (below -50 dBFS) is no feed either.
        assert_eq!(feed(&mut watch, &[silent(Some(-60.0)); 30]), []);
        assert_eq!(watch.path(), HeadsetPath::NoFeed);
    }

    #[test]
    fn the_pip_every_ten_seconds_keeps_a_quiet_hub_ok_and_twelve_without_is_no_feed() {
        let mut watch = HeadsetWatch::default();
        let pip = Second {
            received_dbfs: Some(-30.0),
            written_dbfs: Some(-6.5),
            ..FED
        };
        let quiet = Second {
            received_dbfs: Some(-120.0),
            written_dbfs: Some(FLOOR_DBFS),
            ..FED
        };
        for _ in 0..6 {
            feed(&mut watch, &[pip]);
            for _ in 0..9 {
                feed(&mut watch, &[quiet]);
                assert_eq!(watch.path(), HeadsetPath::Ok);
            }
        }
        feed(&mut watch, &[quiet; 2]);
        assert_eq!(watch.path(), HeadsetPath::Ok, "11 s since the pip");
        assert_eq!(feed(&mut watch, &[quiet]), [], "no_feed is no log line");
        assert_eq!(watch.path(), HeadsetPath::NoFeed);
    }

    #[test]
    fn a_dead_path_is_seen_at_the_first_pip_it_does_not_play() {
        let mut watch = HeadsetWatch::default();
        let quiet = silent(Some(-120.0));
        feed(&mut watch, &[FED]);
        // The path dies: 9 silent seconds without a pip, then a pip that is not played, in its
        // second and in the next.
        assert_eq!(feed(&mut watch, &[quiet; 9]), []);
        assert_eq!(feed(&mut watch, &[silent(Some(-30.0))]), []);
        let events = feed(&mut watch, &[quiet]);
        assert!(matches!(
            events[..],
            [Event::SilentWhileFed { seconds: 11, .. }]
        ));
    }

    /// Review finding: a pip that arrives at the very end of a second on a quiet channel is
    /// written in the next second. That is a working path, never a warning.
    #[test]
    fn a_pip_played_in_the_next_second_is_no_warning() {
        let mut watch = HeadsetWatch::default();
        let quiet = silent(Some(-120.0));
        feed(&mut watch, &[FED]);
        for _ in 0..30 {
            assert_eq!(feed(&mut watch, &[quiet; 9]), []);
            assert_eq!(feed(&mut watch, &[silent(Some(-30.0))]), []);
            let played = Second {
                received_dbfs: Some(-120.0),
                written_dbfs: Some(-6.5),
                ..FED
            };
            assert_eq!(feed(&mut watch, &[played]), []);
            assert_eq!(watch.path(), HeadsetPath::Ok);
        }
    }

    #[test]
    fn a_hub_that_stops_while_the_path_is_silent_becomes_no_feed_with_one_line() {
        let mut watch = HeadsetWatch::default();
        feed(&mut watch, &[FED]);
        feed(&mut watch, &[silent(Some(-20.0)); 6]);
        assert_eq!(watch.path(), HeadsetPath::SilentWhileFed);
        let events = feed(&mut watch, &[silent(None); 12]);
        assert_eq!(
            events,
            [Event::PathBack {
                now: HeadsetPath::NoFeed
            }]
        );
        assert!(event_line(&events[0]).contains("no_feed"));
    }

    #[test]
    fn a_card_that_writes_nothing_neither_counts_as_silence_nor_ends_the_run() {
        let mut watch = HeadsetWatch::default();
        let closed = Second {
            received_dbfs: Some(-20.0),
            written_dbfs: None,
            ..FED
        };
        assert_eq!(feed(&mut watch, &[FED]), []);
        assert_eq!(
            feed(&mut watch, &[closed; 10]),
            [],
            "nothing written: no warning"
        );
        assert_eq!(watch.path(), HeadsetPath::Ok);
        // A silent run goes on across it.
        feed(&mut watch, &[silent(Some(-20.0)); 2]);
        feed(&mut watch, &[closed; 3]);
        let events = feed(&mut watch, &[silent(Some(-20.0)); 2]);
        assert!(matches!(
            events[..],
            [Event::SilentWhileFed { seconds: 4, .. }]
        ));
    }

    #[test]
    fn starved_seconds_warn_once_with_the_numbers_and_recover_once() {
        let mut watch = HeadsetWatch::default();
        let at = |consumed| Second {
            consumed_per_s: consumed,
            ..FED
        };
        assert_eq!(feed(&mut watch, &[at(Some(47_521.0))]), []);
        let events = feed(&mut watch, &[at(Some(47_472.0)), at(Some(47_000.0))]);
        assert_eq!(
            events,
            [Event::Starved {
                consumed_per_s: 47_472.0,
                expected: 48_000.0
            }]
        );
        assert!(watch.starved());
        assert_eq!(
            feed(&mut watch, &[at(None)]),
            [],
            "unmeasured keeps the state"
        );
        assert!(watch.starved());
        let events = feed(&mut watch, &[at(Some(48_001.0)), at(Some(48_000.0))]);
        assert_eq!(
            events,
            [Event::StarvedOver {
                consumed_per_s: 48_001.0
            }]
        );
        let line = event_line(&Event::Starved {
            consumed_per_s: 47_472.0,
            expected: 48_000.0,
        });
        assert!(line.contains("47472.0 of 48000"), "{line}");
    }

    #[test]
    fn a_window_of_ten_seconds_holds_the_min_and_max_and_the_counts() {
        let mut watch = HeadsetWatch::default();
        for n in 0..9 {
            let second = Second {
                received_dbfs: (n != 4).then_some(-40.0 + n as f64),
                written_dbfs: Some(-20.0 - n as f64),
                consumed_per_s: Some(47_990.0 + n as f64),
                underruns: u64::from(n == 2),
                short_writes: 2,
            };
            assert_eq!(watch.observe(&second).1, None);
        }
        let (_, window) = watch.observe(&Second {
            consumed_per_s: None,
            ..FED
        });
        let w = window.unwrap();
        assert_eq!(w.seconds, 10);
        assert_eq!(
            w.received_peak_dbfs,
            Range {
                min: Some(-40.0),
                max: Some(-30.0)
            }
        );
        assert_eq!(
            w.written_peak_dbfs,
            Range {
                min: Some(-28.0),
                max: Some(-12.0)
            }
        );
        assert_eq!(
            w.consumed_frames_per_s,
            Range {
                min: Some(47_990.0),
                max: Some(47_998.0)
            }
        );
        assert_eq!((w.underruns, w.short_writes), (1, 18));
        assert_eq!(w.starved_seconds, 0);
        assert!(w.line().starts_with(
            "levels 10 s: received -40.0..-30.0 dBFS, written -28.0..-12.0 dBFS, consumed 47990.0..47998.0 frames/s, underruns 1, short writes 18"
        ), "{}", w.line());
        // The next window starts empty.
        let (_, next) = watch.observe(&Second::default());
        assert_eq!(next, None);
        let empty = Window::default();
        assert_eq!(
            empty.received_peak_dbfs,
            Range {
                min: None,
                max: None
            }
        );
        assert!(empty.line().contains("received -..- dBFS"));
    }
}
