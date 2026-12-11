//! The camera box's headset report to its hub (intercom#53): once a second, what the box really
//! played, as the body of a VBAN TEXT packet ([`crate::VbanText`]) on the camera's own mic stream
//! name, sent to the hub's VBAN port. Both sides use this one codec, so the body is defined once.
//!
//! Body (ASCII, at most [`crate::VBAN_TEXT_MAX_BODY`] bytes):
//! `hs1 w=<dBFS|-> r=<dBFS|-> p=<ok|swf|nf> m=<0|1> st=<0|1> c=<0|1>`
//!
//! - `w`: the peak written to the headset card in the last second (`-` = nothing was written);
//! - `r`: the peak of the hub's return audio as it arrived (`-` = no return packet);
//! - `p`: the box's own verdict, `ok` / `swf` (silent while fed) / `nf` (no feed);
//! - `m`: the mic is muted; `st`: playback starved; `c`: the card is open and running.
//!
//! A reader takes the keys in any order and ignores a key it does not know (a later box may add
//! one), but refuses a body without the `hs1` tag or without any of the six keys.

/// The first word of every report body.
pub const HEADSET_REPORT_TAG: &str = "hs1";

/// The lowest level a report carries; anything quieter is written as this.
pub const HEADSET_FLOOR_DBFS: f32 = -120.0;

/// The box's own verdict on its headset path (`cambox/src/levels.rs` `HeadsetPath`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxPath {
    Ok,
    SilentWhileFed,
    NoFeed,
}

impl BoxPath {
    /// The wire code.
    pub fn wire(self) -> &'static str {
        match self {
            BoxPath::Ok => "ok",
            BoxPath::SilentWhileFed => "swf",
            BoxPath::NoFeed => "nf",
        }
    }

    /// The box's status name (`headset_path`).
    pub fn code(self) -> &'static str {
        match self {
            BoxPath::Ok => "ok",
            BoxPath::SilentWhileFed => "silent_while_fed",
            BoxPath::NoFeed => "no_feed",
        }
    }

    fn from_wire(s: &str) -> Option<Self> {
        match s {
            "ok" => Some(BoxPath::Ok),
            "swf" => Some(BoxPath::SilentWhileFed),
            "nf" => Some(BoxPath::NoFeed),
            _ => None,
        }
    }
}

/// One second of what a camera box played.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeadsetReport {
    /// The peak written to the card, dBFS; `None` = nothing was written.
    pub written_dbfs: Option<f32>,
    /// The peak of the hub's return audio as it arrived, dBFS; `None` = no return packet.
    pub received_dbfs: Option<f32>,
    pub path: BoxPath,
    pub muted: bool,
    pub starved: bool,
    pub card_running: bool,
}

fn level(value: Option<f32>) -> String {
    match value {
        // One decimal, clamped to the floor and to 0 dBFS (a peak is never above full scale).
        Some(v) if v.is_finite() => format!("{:.1}", v.clamp(HEADSET_FLOOR_DBFS, 0.0)),
        _ => "-".to_string(),
    }
}

fn parse_level(s: &str) -> Option<Option<f32>> {
    if s == "-" {
        return Some(None);
    }
    let v: f32 = s.parse().ok()?;
    (v.is_finite() && (HEADSET_FLOOR_DBFS..=0.0).contains(&v)).then_some(Some(v))
}

fn parse_flag(s: &str) -> Option<bool> {
    match s {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

impl HeadsetReport {
    /// The TEXT body. The longest one is 53 bytes, under the TEXT limit.
    pub fn to_body(&self) -> String {
        format!(
            "{HEADSET_REPORT_TAG} w={} r={} p={} m={} st={} c={}",
            level(self.written_dbfs),
            level(self.received_dbfs),
            self.path.wire(),
            u8::from(self.muted),
            u8::from(self.starved),
            u8::from(self.card_running)
        )
    }

    /// Read a body. `None`: not a report (another tag), a missing key or a bad value.
    pub fn parse(body: &str) -> Option<Self> {
        let mut words = body.split(' ');
        if words.next()? != HEADSET_REPORT_TAG {
            return None;
        }
        let (mut w, mut r, mut p, mut m, mut st, mut c) = (None, None, None, None, None, None);
        for word in words {
            let (key, value) = word.split_once('=')?;
            match key {
                "w" => w = Some(parse_level(value)?),
                "r" => r = Some(parse_level(value)?),
                "p" => p = Some(BoxPath::from_wire(value)?),
                "m" => m = Some(parse_flag(value)?),
                "st" => st = Some(parse_flag(value)?),
                "c" => c = Some(parse_flag(value)?),
                _ => {}
            }
        }
        Some(HeadsetReport {
            written_dbfs: w?,
            received_dbfs: r?,
            path: p?,
            muted: m?,
            starved: st?,
            card_running: c?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{VbanText, VBAN_TEXT_MAX_BODY};

    fn report() -> HeadsetReport {
        HeadsetReport {
            written_dbfs: Some(-23.44),
            received_dbfs: Some(-30.0),
            path: BoxPath::Ok,
            muted: true,
            starved: false,
            card_running: true,
        }
    }

    #[test]
    fn a_report_round_trips_through_a_text_packet_53() {
        let body = report().to_body();
        assert_eq!(body, "hs1 w=-23.4 r=-30.0 p=ok m=1 st=0 c=1");
        let packet = VbanText::encode("cam5", 7, &body);
        let text = VbanText::decode(&packet).unwrap();
        assert_eq!(text.stream_name_str(), "cam5");
        let back = HeadsetReport::parse(&text.body).unwrap();
        assert_eq!(back.written_dbfs, Some(-23.4));
        assert_eq!(back.received_dbfs, Some(-30.0));
        assert_eq!(
            (back.path, back.muted, back.starved, back.card_running),
            (BoxPath::Ok, true, false, true)
        );
    }

    #[test]
    fn the_longest_body_fits_the_text_limit_53() {
        let longest = HeadsetReport {
            written_dbfs: Some(-120.0),
            received_dbfs: Some(-120.0),
            path: BoxPath::SilentWhileFed,
            muted: true,
            starved: true,
            card_running: true,
        }
        .to_body();
        assert!(
            longest.len() <= VBAN_TEXT_MAX_BODY,
            "{} bytes",
            longest.len()
        );
        let packet = VbanText::encode("cam7", 1, &longest);
        assert!(VbanText::decode(&packet).is_ok());
    }

    #[test]
    fn nothing_written_and_out_of_range_levels_53() {
        let r = HeadsetReport {
            written_dbfs: None,
            received_dbfs: Some(-200.0),
            path: BoxPath::NoFeed,
            muted: false,
            starved: true,
            card_running: false,
        };
        assert_eq!(r.to_body(), "hs1 w=- r=-120.0 p=nf m=0 st=1 c=0");
        let back = HeadsetReport::parse(&r.to_body()).unwrap();
        assert_eq!(back.written_dbfs, None);
        assert_eq!(back.received_dbfs, Some(-120.0));
        let nan = HeadsetReport {
            written_dbfs: Some(f32::NAN),
            ..r
        };
        assert!(nan.to_body().contains("w=-"));
    }

    #[test]
    fn a_reader_takes_any_order_and_unknown_keys_53() {
        let r = HeadsetReport::parse("hs1 c=1 st=0 x=9 m=0 p=swf r=- w=-90.5").unwrap();
        assert_eq!(r.path, BoxPath::SilentWhileFed);
        assert_eq!(r.written_dbfs, Some(-90.5));
        assert_eq!(r.received_dbfs, None);
    }

    #[test]
    fn what_is_not_a_report_is_refused_53() {
        for bad in [
            "mute",
            "hs2 w=- r=- p=ok m=0 st=0 c=0",
            "hs1 w=- r=- p=ok m=0 st=0",
            "hs1 w=- r=- p=maybe m=0 st=0 c=0",
            "hs1 w=5.0 r=- p=ok m=0 st=0 c=0",
            "hs1 w=loud r=- p=ok m=0 st=0 c=0",
            "hs1 w=- r=- p=ok m=2 st=0 c=0",
            "hs1 w=- r=- p=ok m=0 st=0 c=0 junk",
            "hs1  w=- r=- p=ok m=0 st=0 c=0",
            "",
        ] {
            assert!(HeadsetReport::parse(bad).is_none(), "{bad:?}");
        }
        assert_eq!(BoxPath::SilentWhileFed.code(), "silent_while_fed");
    }
}
