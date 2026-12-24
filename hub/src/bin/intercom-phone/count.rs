//! What one phone got, and its line at the end. No network here.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// The packets of one RTP stream, by their numbers.
struct Numbers {
    first: u64,
    highest: u64,
    got: u64,
}

impl Numbers {
    fn note(&mut self, number: u16) {
        // the nearest place to the highest one so far
        let step = i64::from(number.wrapping_sub(self.highest as u16) as i16);
        let at = self.highest.saturating_add_signed(step);
        self.highest = self.highest.max(at);
        self.first = self.first.min(at);
        self.got += 1;
    }

    fn lost(&self) -> u64 {
        (self.highest - self.first + 1).saturating_sub(self.got)
    }
}

/// The figures of one phone over all its calls.
#[derive(Default)]
pub struct Count {
    pub pictures: u64,
    /// Times a picture could not be put together, so a phone would have waited for a key picture.
    pub skipped: u64,
    pub video_bytes: u64,
    pub sound: u64,
    pub reconnects: u64,
    longest_pause: Duration,
    pictures_from: Option<Instant>,
    last_picture: Option<Instant>,
    end: Option<Instant>,
    packets: u64,
    /// Of calls that are over.
    lost: u64,
    streams: HashMap<u32, Numbers>,
}

impl Count {
    /// A datagram as it came. RTP's number and stream are readable in SRTP too.
    pub fn datagram(&mut self, data: &[u8]) {
        let [first, kind, n1, n0, _, _, _, _, s3, s2, s1, s0, ..] = *data else {
            return;
        };
        // RFC 7983: 128..=191 is RTP or RTCP; RFC 5761: RTCP has 64..=95 in its second byte
        if !(128..=191).contains(&first) || (64..=95).contains(&(kind & 0x7f)) {
            return;
        }
        self.packets += 1;
        let number = u16::from_be_bytes([n1, n0]);
        // room below the first one for packets that come out of order
        let start = 0x1_0000 + u64::from(number);
        self.streams
            .entry(u32::from_be_bytes([s3, s2, s1, s0]))
            .or_insert(Numbers {
                first: start,
                highest: start,
                got: 0,
            })
            .note(number);
    }

    pub fn picture(&mut self, at: Instant, bytes: usize, whole: bool) {
        self.pictures += 1;
        self.skipped += u64::from(!whole);
        self.video_bytes += bytes as u64;
        self.pictures_from.get_or_insert(at);
        self.pause(at);
        self.last_picture = Some(at);
    }

    /// The end of the run; the pause up to it has no picture after it.
    pub fn end(&mut self, now: Instant) {
        self.pause(now);
        self.end = Some(now);
    }

    fn pause(&mut self, now: Instant) {
        if let Some(last) = self.last_picture {
            self.longest_pause = self.longest_pause.max(now - last);
        }
    }

    /// The call is over; the next one has streams of its own.
    pub fn call_ended(&mut self) {
        self.lost += self.streams.drain().map(|(_, n)| n.lost()).sum::<u64>();
    }

    /// The phone's line, after [`Count::end`].
    pub fn line(&self, phone: usize) -> String {
        let seconds = match (self.pictures_from, self.end) {
            (Some(from), Some(end)) => (end - from).as_secs_f64(),
            _ => 0.0,
        };
        let kbps = match seconds {
            s if s > 0.0 => (self.video_bytes as f64 * 8.0 / 1000.0 / s).round(),
            _ => 0.0,
        };
        let lost = self.lost + self.streams.values().map(Numbers::lost).sum::<u64>();
        format!(
            "phone={phone} pictures={} skipped={} longest_pause_ms={} video_kbps={kbps} \
             lost_packets={lost} packets={} sound={} reconnects={}",
            self.pictures,
            self.skipped,
            self.longest_pause.as_millis(),
            self.packets,
            self.sound,
            self.reconnects,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rtp(stream: u8, number: u16) -> [u8; 12] {
        let [n1, n0] = number.to_be_bytes();
        [0x80, 0x60, n1, n0, 0, 0, 0, 0, 0, 0, 0, stream]
    }

    fn figures(numbers: &[u16]) -> (u64, u64) {
        let mut count = Count::default();
        numbers.iter().for_each(|n| count.datagram(&rtp(1, *n)));
        count.call_ended();
        (count.packets, count.lost)
    }

    #[test]
    fn lost_packets_are_the_gaps_in_the_numbers() {
        assert_eq!(figures(&[5, 6, 7]), (3, 0));
        assert_eq!(figures(&[5, 7, 8, 11]), (4, 3));
        assert_eq!(figures(&[5, 7, 6, 4]), (4, 0), "out of order");
        assert_eq!(figures(&[65534, 65535, 1]), (3, 1), "past the end");
        assert_eq!(figures(&[0, 65535, 1]), (3, 0), "out of order at the end");
    }

    #[test]
    fn each_stream_and_each_call_counts_for_itself() {
        let mut count = Count::default();
        for (stream, number) in [(1, 10), (2, 900), (1, 12), (2, 901)] {
            count.datagram(&rtp(stream, number));
        }
        count.call_ended();
        count.datagram(&rtp(1, 40_000));
        count.datagram(&rtp(1, 40_002));
        assert!(count.line(1).contains(" lost_packets=2 packets=6 "));
    }

    #[test]
    fn what_is_not_rtp_is_not_counted() {
        let mut count = Count::default();
        count.datagram(&[0x80, 0xc8, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1]); // RTCP
        count.datagram(&[0x00, 0x01, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1]); // STUN
        count.datagram(&[0x16, 0xfe, 0xfd, 0, 0, 0, 0, 0, 0, 0, 0, 1]); // DTLS
        count.datagram(&[0x80, 0x60]);
        assert_eq!((count.packets, count.streams.len()), (0, 0));
    }

    #[test]
    fn the_line_has_the_rate_and_the_longest_pause_up_to_the_end() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut count = Count::default();
        for ms in [0, 33, 66, 500, 533] {
            count.picture(at(ms), 50_000, ms != 500);
        }
        count.end(at(1000));
        assert_eq!(
            count.line(3),
            "phone=3 pictures=5 skipped=1 longest_pause_ms=467 video_kbps=2000 lost_packets=0 \
             packets=0 sound=0 reconnects=0"
        );
        count.picture(at(1010), 1, true);
        count.end(at(1020));
        assert!(count.line(3).contains(" longest_pause_ms=477 "));
        let mut none = Count::default();
        none.end(at(0));
        let none = none.line(1);
        assert!(none.contains(" pictures=0 ") && none.contains(" video_kbps=0 "));
    }
}
