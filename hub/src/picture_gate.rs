//! Which phone gets which picture (intercom#103). `intercom-picture` makes two streams of the same
//! pictures and every phone gets one of them as it is: the large one on the LAN, the small one over
//! the internet, where the phones share the strih's uplink with the live stream (issue 36). A phone
//! whose line does not carry its stream goes one step down, at the end to no picture. The sound goes
//! on in any case.
//!
//! A phone starts with a key picture, and again after any gap. Its line is judged by one number:
//! how long what was written to it would take at str0m's estimate of its line. A picture that is
//! [`MAX_BEHIND`] behind is of no use to a cameraman and takes the line from the sound, so the phone
//! goes down; after a pause its line is probed, and it goes up again when the line carries that.

use std::time::{Duration, Instant};

use intercom_picture::wire::Stream;

/// How far behind a phone's picture may fall.
pub const MAX_BEHIND: Duration = Duration::from_secs(1);
/// The first pause of a phone whose line did not carry its picture; it doubles up to
/// [`LONGEST_PAUSE`], and starts anew after [`STEADY`] without a step down.
pub const FIRST_PAUSE: Duration = Duration::from_secs(5);
pub const LONGEST_PAUSE: Duration = Duration::from_secs(40);
pub const STEADY: Duration = Duration::from_secs(60);
/// How long a line may be padded while it is probed. str0m's two short bursts tell at once, unless a busy
/// phone takes them in late; then the estimate climbs with the padding, by a sixth each second.
pub const PROBE_FOR: Duration = Duration::from_secs(10);
/// The padding ends early when the line shows its limit, before it fills the line's queue, in which
/// the sound waits too: the estimate falls, or it does not climb for [`PROBE_STALLS`]. The first
/// [`PROBE_SETTLES`] do not count, the estimate still has older values in it.
pub const PROBE_SETTLES: Duration = Duration::from_secs(1);
pub const PROBE_STALLS: Duration = Duration::from_secs(2);
const PROBE_FALLS: f64 = 0.95;
/// How long after its last climb an estimate can still answer the probing. str0m tells the average of
/// the different values of the last 3 s, so after a jump it stands still, too low, until the older
/// ones are gone.
pub const PROBE_ANSWERS: Duration = Duration::from_millis(3_250);
/// str0m tells a new estimate only when it differs by a twentieth, so this much of a stream's rate is
/// enough to say that the line carries it.
const ENOUGH: f64 = 0.95;

/// What to do with a picture for this phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Send,
    /// Not this one; the phone waits for a key picture of this stream.
    NeedsKey,
    /// Not of this phone's stream.
    Skip,
}

/// What changed, for the caller to act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Its line did not carry the picture: this is what it gets now.
    Down(Option<Stream>),
    /// The line is probed for this stream now ([`PictureGate::aim`]).
    Probe(Stream),
    /// The line carries this one.
    Up(Stream),
}

/// One step up from what a phone gets.
fn above(stream: Option<Stream>) -> Stream {
    match stream {
        None => Stream::Small,
        Some(_) => Stream::Large,
    }
}

fn below(stream: Stream) -> Option<Stream> {
    match stream {
        Stream::Large => Some(Stream::Small),
        Stream::Small => None,
    }
}

/// A line that is being probed.
#[derive(Debug, Clone, Copy)]
struct Probing {
    since: Instant,
    /// The highest estimate and its time.
    best: u64,
    best_at: Instant,
    /// The line is filled up with padding; without it the probing only waits for its answer.
    pads: bool,
}

impl Probing {
    fn estimate(&mut self, now: Instant, line: u64) {
        let settling = now.saturating_duration_since(self.since) < PROBE_SETTLES;
        if settling || line > self.best {
            self.best = line;
            self.best_at = now;
        }
    }

    /// Move the time on; whether the probing is over without a step up.
    fn over(&mut self, now: Instant, line: u64) -> bool {
        let took = now.saturating_duration_since(self.since);
        let stands = now.saturating_duration_since(self.best_at);
        if took >= PROBE_FOR || (took >= PROBE_SETTLES && stands >= PROBE_STALLS) {
            self.pads = false;
        }
        (line as f64) < self.best as f64 * PROBE_FALLS || (!self.pads && stands >= PROBE_ANSWERS)
    }
}

/// One phone's picture.
#[derive(Debug)]
pub struct PictureGate {
    /// The best it may get on its path.
    best: Stream,
    /// What it gets; `None` = its line carries neither.
    stream: Option<Stream>,
    /// It has every picture of its stream up to this number; `None` = it waits for a key picture.
    has: Option<u64>,
    /// str0m's estimate of the line, bits a second; `None` = the phone reports nothing to estimate
    /// from, and is never judged.
    line: Option<u64>,
    /// Bits written that the line has not carried yet by that estimate.
    behind: f64,
    counted_at: Instant,
    /// When the line is probed for the next step up.
    try_at: Option<Instant>,
    probing: Option<Probing>,
    pause: Duration,
    /// The last step down.
    down_at: Option<Instant>,
}

impl PictureGate {
    pub fn new(best: Stream, now: Instant) -> Self {
        Self {
            best,
            stream: Some(best),
            has: None,
            line: None,
            behind: 0.0,
            counted_at: now,
            try_at: None,
            probing: None,
            pause: FIRST_PAUSE,
            down_at: None,
        }
    }

    /// The stream it gets now.
    pub fn stream(&self) -> Option<Stream> {
        self.stream
    }

    /// The stream str0m looks for on its line: the one it gets, or the one it is probed for. None
    /// while a probing waits for its answer: a burst of str0m's own for the small stream would
    /// measure less than the line carries, and the average would fall.
    pub fn aim(&self) -> Option<Stream> {
        match self.probing {
            Some(p) if p.pads => Some(above(self.stream)),
            Some(_) => None,
            None => self.stream,
        }
    }

    /// Whether its line is filled up now, to see if it carries the next step up.
    pub fn probing(&self) -> bool {
        self.probing.is_some_and(|p| p.pads)
    }

    /// Whether its pictures come.
    pub fn flows(&self) -> bool {
        self.has.is_some()
    }

    /// The phone's path changed: it may get `best` at most. A better path is not taken on trust; it
    /// is probed like any step up.
    pub fn set_best(&mut self, now: Instant, best: Stream) {
        if best == self.best {
            return;
        }
        self.best = best;
        match (self.stream, best) {
            (Some(stream), Stream::Small) => {
                if stream != best {
                    self.take(Some(best));
                }
                // no step up any more, also not one planned or probed for on the better path
                self.try_at = None;
                self.probing = None;
            }
            (Some(Stream::Small), Stream::Large) => self.try_at = Some(now),
            _ => {}
        }
    }

    /// A new estimate of the line.
    pub fn estimate(&mut self, now: Instant, bits_a_second: u64) {
        self.drain(now);
        if self.line.is_none() {
            // nothing is known of what went before
            self.behind = 0.0;
        }
        self.line = Some(bits_a_second);
        if let Some(p) = &mut self.probing {
            p.estimate(now, bits_a_second);
        }
    }

    /// The phone lost something it cannot do without.
    pub fn lost(&mut self) {
        self.has = None;
    }

    fn take(&mut self, stream: Option<Stream>) {
        self.stream = stream;
        self.has = None;
        self.behind = 0.0;
    }

    fn drain(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.counted_at);
        self.counted_at = now;
        let carried = self.line.unwrap_or(0) as f64 * dt.as_secs_f64();
        self.behind = (self.behind - carried).max(0.0);
    }

    fn pause(&mut self, now: Instant) {
        self.try_at = Some(now + self.pause);
        self.probing = None;
        self.pause = (self.pause * 2).min(LONGEST_PAUSE);
    }

    /// Move the time on. `rates` are what the streams take, bits a second.
    pub fn tick(&mut self, now: Instant, rates: [u32; 2]) -> Option<Change> {
        self.drain(now);
        let line = self.line?;
        if let Some(stream) = self.stream {
            if self.behind > line as f64 * MAX_BEHIND.as_secs_f64() {
                if self
                    .down_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= STEADY)
                {
                    self.pause = FIRST_PAUSE;
                }
                self.down_at = Some(now);
                self.take(below(stream));
                self.pause(now);
                return Some(Change::Down(self.stream));
            }
        }
        let next = above(self.stream);
        if let Some(probing) = &mut self.probing {
            if line as f64 >= f64::from(rates[next.index()]) * ENOUGH {
                self.take(Some(next));
                self.probing = None;
                // the step after this one, if there is one
                self.try_at = (next != self.best).then_some(now + FIRST_PAUSE);
                return Some(Change::Up(next));
            }
            if probing.over(now, line) {
                self.pause(now);
            }
        } else if self.try_at.is_some_and(|t| now >= t) {
            self.try_at = None;
            self.probing = Some(Probing {
                since: now,
                best: 0,
                best_at: now,
                pads: true,
            });
            return Some(Change::Probe(next));
        }
        None
    }

    /// Picture `number` of `stream` is there: does this phone get it?
    pub fn offer(
        &mut self,
        now: Instant,
        stream: Stream,
        number: u64,
        key: bool,
        bytes: usize,
    ) -> Verdict {
        if self.stream != Some(stream) {
            return Verdict::Skip;
        }
        if !key && self.has.is_none_or(|last| number != last + 1) {
            self.has = None;
            return Verdict::NeedsKey;
        }
        self.drain(now);
        self.behind += bytes as f64 * 8.0;
        self.has = Some(number);
        Verdict::Send
    }

    /// The `/api/state` name.
    pub fn name(&self) -> &'static str {
        match (self.stream, self.has) {
            (None, _) => "off",
            (Some(_), None) => "waiting",
            (Some(Stream::Large), _) => "large",
            (Some(Stream::Small), _) => "small",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Stream::{Large, Small};
    use super::*;

    const RATES: [u32; 2] = [4_000_000, 600_000];
    const STEP: Duration = Duration::from_micros(33_333);

    struct Rig {
        gate: PictureGate,
        now: Instant,
        number: u64,
        /// What to feed: does the gate wait for a key picture?
        key: bool,
        changes: Vec<Change>,
        sent: [u64; 2],
    }

    fn rig(best: Stream) -> Rig {
        let now = Instant::now();
        Rig {
            gate: PictureGate::new(best, now),
            now,
            number: 0,
            key: false,
            changes: vec![],
            sent: [0; 2],
        }
    }

    impl Rig {
        /// Both streams at their full rates, a key picture whenever one is asked for.
        fn play(&mut self, time: Duration) -> Vec<Change> {
            let end = self.now + time;
            while self.now < end {
                self.now += STEP;
                self.number += 1;
                self.changes.extend(self.gate.tick(self.now, RATES));
                let key = std::mem::take(&mut self.key);
                for s in Stream::ALL {
                    let bytes = RATES[s.index()] as usize / 8 / 30;
                    match self.gate.offer(self.now, s, self.number, key, bytes) {
                        Verdict::Send => self.sent[s.index()] += 1,
                        Verdict::NeedsKey => self.key = true,
                        Verdict::Skip => {}
                    }
                }
            }
            std::mem::take(&mut self.changes)
        }

        fn line(&mut self, bits: u64) {
            self.gate.estimate(self.now, bits);
        }
    }

    const fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn a_phone_starts_with_a_key_picture_and_needs_one_after_a_gap() {
        let now = Instant::now();
        let mut g = PictureGate::new(Large, now);
        assert_eq!((g.name(), g.flows()), ("waiting", false));
        assert_eq!(g.offer(now, Large, 4, false, 1), Verdict::NeedsKey);
        assert_eq!(g.offer(now, Small, 5, true, 1), Verdict::Skip);
        assert_eq!(g.offer(now, Large, 5, true, 1), Verdict::Send);
        assert_eq!((g.name(), g.flows()), ("large", true));
        assert_eq!(g.offer(now, Large, 6, false, 1), Verdict::Send);
        assert_eq!(g.offer(now, Large, 8, false, 1), Verdict::NeedsKey);
        assert_eq!(g.offer(now, Large, 9, false, 1), Verdict::NeedsKey);
        // a new encoder counts from 1 again
        assert_eq!(g.offer(now, Large, 1, true, 1), Verdict::Send);
        assert_eq!(g.offer(now, Large, 2, false, 1), Verdict::Send);
        g.lost();
        assert_eq!(g.offer(now, Large, 3, false, 1), Verdict::NeedsKey);
    }

    #[test]
    fn a_good_line_and_a_short_dip_never_change_the_picture() {
        let mut r = rig(Large);
        r.line(6_000_000);
        assert_eq!(r.play(s(10)), []);
        // what an estimate does after a moment of jitter: 15 % below the stream, for two seconds
        r.line(3_400_000);
        assert_eq!(r.play(s(2)), []);
        r.line(6_000_000);
        assert_eq!(r.play(s(10)), []);
        assert_eq!(r.sent[Small.index()], 0);
    }

    #[test]
    fn what_was_written_before_the_first_estimate_is_not_held_against_the_phone() {
        let mut r = rig(Large);
        r.play(s(3));
        r.line(4_500_000);
        assert_eq!(r.play(s(10)), []);
    }

    #[test]
    fn a_phone_that_reports_nothing_is_not_judged() {
        let mut r = rig(Large);
        assert_eq!(r.play(s(30)), []);
        assert!(r.sent[Large.index()] > 890);
    }

    #[test]
    fn a_weak_wifi_gets_the_small_picture_within_two_seconds_and_keeps_it() {
        let mut r = rig(Large);
        r.line(2_000_000);
        assert_eq!(r.play(s(2)), [Change::Down(Some(Small))]);
        assert_eq!(r.gate.name(), "small");
        let before = r.sent[Small.index()];
        let changes = r.play(s(60));
        assert!(
            changes.iter().all(|c| *c == Change::Probe(Large)),
            "{changes:?}"
        );
        // after 5, 10 and 20 s
        assert_eq!(changes.len(), 3);
        assert!(r.sent[Small.index()] - before > 1790);
    }

    #[test]
    fn a_line_that_carries_neither_keeps_only_the_sound_and_climbs_back_step_by_step() {
        let mut r = rig(Large);
        r.line(300_000);
        let down = [Change::Down(Some(Small)), Change::Down(None)];
        assert_eq!(r.play(s(5)), down);
        assert_eq!(r.gate.name(), "off");
        let sent = r.sent;
        r.play(s(4));
        assert_eq!(r.sent, sent, "nothing is sent");

        assert_eq!(r.gate.aim(), None);
        r.line(1_000_000);
        let up = [Change::Probe(Small), Change::Up(Small)];
        assert_eq!(r.play(s(10))[..2], up);
        assert_eq!(r.gate.name(), "small");
        r.line(5_000_000);
        let changes = r.play(s(60));
        assert_eq!(changes.last(), Some(&Change::Up(Large)));
        assert_eq!(r.gate.name(), "large");
    }

    #[test]
    fn over_the_internet_the_small_picture_is_the_best() {
        let mut r = rig(Small);
        r.line(50_000_000);
        assert_eq!(r.play(s(120)), []);
        assert_eq!(r.sent[Large.index()], 0);

        // it comes onto the LAN: probed first, then the large one
        r.gate.set_best(r.now, Large);
        assert_eq!(r.gate.name(), "small");
        assert_eq!(r.play(s(1)), [Change::Probe(Large), Change::Up(Large)]);
        // and leaves it: down at once, and never tried again
        r.gate.set_best(r.now, Small);
        assert_eq!(r.gate.stream(), Some(Small));
        assert_eq!(r.play(s(120)), []);
    }

    /// A step up was already planned on the Wi-Fi, or the line was just being probed for it.
    #[test]
    fn a_phone_that_leaves_the_lan_never_climbs_to_the_large_picture() {
        for on_wifi in [s(2), s(7)] {
            let mut r = rig(Large);
            r.line(2_000_000);
            r.play(on_wifi);
            assert_eq!(r.gate.name(), "small");
            r.gate.set_best(r.now, Small);
            r.line(50_000_000);
            let large = r.sent[Large.index()];
            assert_eq!(r.play(s(120)), []);
            assert_eq!(r.sent[Large.index()], large);
            // and its small picture still comes back after a bad moment
            r.line(300_000);
            r.play(s(4));
            assert_eq!(r.gate.name(), "off");
            r.line(50_000_000);
            r.play(s(12));
            assert_eq!(r.gate.name(), "small");
            assert_eq!(r.sent[Large.index()], large);
        }
    }

    #[test]
    fn a_probing_ends_when_the_line_shows_its_limit() {
        // the estimate in each half second of the probing, and when it must be over
        for (line, over) in [
            // climbs all the time, too slowly
            ((0..40).map(|n| 700 + n * 60).collect::<Vec<u64>>(), 10.0),
            // climbs, then stands
            (vec![600, 650, 700, 750, 800, 800, 800, 800, 800, 800], 4.0),
            // climbs, then falls
            (vec![600, 700, 800, 900, 800, 800], 2.0),
            // what it was before the probing still shows at first
            (vec![900, 700, 700, 760, 820, 700], 2.5),
        ] {
            let mut r = rig(Large);
            r.line(2_000_000);
            r.play(s(2));
            while !r.gate.probing() {
                r.play(STEP);
            }
            let from = r.now;
            for bits in &line {
                r.line(bits * 1_000);
                for _ in 0..15 {
                    if r.gate.probing() {
                        r.play(STEP);
                    }
                }
            }
            assert!(!r.gate.probing());
            let took = (r.now - from).as_secs_f64();
            assert!(
                (took - over).abs() < 0.2,
                "{took} instead of {over}: {line:?}"
            );
            assert_eq!(r.gate.name(), "small");
        }
    }

    /// As str0m told it on a good line (25.12.2026): its average climbs, stands still while the old
    /// values are in it, and shows the line three seconds after the last climb.
    #[test]
    fn the_answer_that_comes_after_the_padding_still_counts() {
        let mut r = rig(Large);
        r.line(2_000_000);
        r.play(s(2));
        while !r.gate.probing() {
            r.play(STEP);
        }
        r.play(s(1));
        r.line(2_900_000);
        r.play(Duration::from_millis(2_100));
        assert!(!r.gate.probing(), "no padding while it waits");
        assert_eq!(r.gate.aim(), None, "no burst of str0m's own either");
        r.play(Duration::from_millis(900));
        r.line(4_600_000);
        assert_eq!(r.play(STEP), [Change::Up(Large)]);
    }

    /// The estimate falls while the probing waits for its answer: this line has shown its limit.
    #[test]
    fn a_fall_ends_the_waiting() {
        let mut r = rig(Large);
        r.line(2_000_000);
        r.play(s(2));
        while !r.gate.probing() {
            r.play(STEP);
        }
        r.play(s(1));
        r.line(1_500_000);
        r.play(Duration::from_millis(2_100));
        r.line(1_400_000);
        r.play(STEP);
        assert_eq!(r.gate.aim(), Some(Small));
        r.line(4_600_000);
        assert_eq!(r.play(s(1)), []);
    }

    /// A good estimate long after a probing is no answer to it: the line is probed again first.
    #[test]
    fn a_late_estimate_is_no_answer() {
        let mut r = rig(Large);
        r.line(2_000_000);
        r.play(s(2));
        while !r.gate.probing() {
            r.play(STEP);
        }
        r.play(s(6));
        r.line(4_600_000);
        assert_eq!(r.play(s(1)), []);
        assert_eq!(r.play(s(10)), [Change::Probe(Large), Change::Up(Large)]);
    }

    #[test]
    fn after_a_steady_minute_the_pause_is_short_again() {
        let mut r = rig(Large);
        let mut waits = vec![];
        for steady in [0, 0, 61] {
            r.line(6_000_000);
            r.play(s(steady));
            r.line(2_000_000);
            while r.gate.stream() == Some(Large) {
                r.play(STEP);
            }
            let from = r.now;
            r.line(6_000_000);
            while r.gate.stream() == Some(Small) {
                r.play(STEP);
            }
            waits.push((r.now - from).as_secs());
        }
        assert_eq!(waits, [5, 10, 5]);
    }
}
