//! How far ahead of the headset the playback is written (intercom#55, owner 6.12.2026: the
//! sidetone, the cameraman's own voice in his headphones, must be fast).
//!
//! **Why the lead is the sidetone's latency.** The loop reads one capture period and writes one
//! block. Sample `i` of a block was captured `P - i` frames before the read returned, and it plays
//! `D - P + i` frames after the write, where `D` is `snd_pcm_delay` right after the write. So EVERY
//! sample's sidetone latency is `D` plus the time between the read and the write plus the capture's
//! USB transport (at most one 1 ms packet: snd-usb-audio makes capture URBs at most 1 ms,
//! `sound/usb/endpoint.c` `data_ep_set_params`). The capture period itself cancels out.
//!
//! **Why it has to be held.** Nothing held `D` before: it was whatever the start left. On cam7
//! (6.12.2026, the in-program intercom with the same 256-frame periods) `snd_pcm_delay` read
//! 256..768 frames, median 576, so the sidetone ran at about 16 ms after the write. snd-usb-audio
//! in its low-latency mode moves the ring's frames into URBs as soon as a whole URB is there
//! (`pcm.c` `prepare_playback_urb`, `snd_usb_pcm_playback_ack`; 3 URBs of 256 frames for a
//! 256-frame period), and `snd_pcm_delay` counts both the ring and those URBs (`snd_usb_pcm_delay`),
//! so `D` is the whole lead, and it does not drift back on its own.
//!
//! **What this does.** Before each write the loop reads `D` (the trough, just before new frames
//! arrive). [`PlaybackLead`] holds the lowest of the last [`TROUGH_WRITES`] troughs at
//! [`LEAD_MARGIN_FRAMES`]: above the band it drops ONE frame from the next block, below it it
//! repeats one; a stream that is not playing (just opened or recovered after an underrun, `D` = 0)
//! gets the margin as silence in front of the block. One frame per 5.3 ms block is 3900 ppm, far
//! more than any card's drift, and a stalled card still fills the ring (`crate::playback_stall`
//! needs it full to see the stall). With equal clocks it acts only after a start.
//!
//! The margin is what covers the audio thread waking late (it runs at nice 10, no real-time
//! priority). After the write `D` = margin + one block = 384 frames = 8.0 ms.

/// The lead kept in the ring and the URBs just before a write: 2.7 ms for the thread to wake late.
pub const LEAD_MARGIN_FRAMES: i64 = 128;
/// No correction while the trough is this close to the margin (the USB delay estimate moves in
/// 1 ms steps of 48 frames).
pub const LEAD_BAND_FRAMES: i64 = 32;
/// The troughs whose lowest is held at the margin.
pub const TROUGH_WRITES: usize = 8;

/// What the next write does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeadPlan {
    /// The block as it is.
    Keep,
    /// The block without its last frame.
    Trim,
    /// The block with its last frame twice.
    Pad,
    /// This many frames of silence, then the block: the stream is not playing.
    Prime(usize),
}

#[derive(Debug)]
pub struct PlaybackLead {
    troughs: [i64; TROUGH_WRITES],
    seen: usize,
}

impl Default for PlaybackLead {
    fn default() -> Self {
        PlaybackLead {
            troughs: [0; TROUGH_WRITES],
            seen: 0,
        }
    }
}

impl PlaybackLead {
    /// Forget the troughs (a new playback stream).
    pub fn restart(&mut self) {
        self.seen = 0;
    }

    /// The plan for the next write, from `snd_pcm_delay` read just before it. `None` = it could
    /// not be read: the block goes as it is and the troughs start over.
    pub fn plan(&mut self, delay_before: Option<i64>) -> LeadPlan {
        let Some(delay) = delay_before else {
            self.seen = 0;
            return LeadPlan::Keep;
        };
        if delay <= 0 {
            self.seen = 0;
            return LeadPlan::Prime(LEAD_MARGIN_FRAMES as usize);
        }
        self.troughs[self.seen % TROUGH_WRITES] = delay;
        self.seen += 1;
        if self.seen < TROUGH_WRITES {
            return LeadPlan::Keep;
        }
        let lowest = self.troughs.iter().copied().min().unwrap_or(delay);
        if lowest > LEAD_MARGIN_FRAMES + LEAD_BAND_FRAMES {
            LeadPlan::Trim
        } else if lowest < LEAD_MARGIN_FRAMES - LEAD_BAND_FRAMES {
            LeadPlan::Pad
        } else {
            LeadPlan::Keep
        }
    }
}

/// The frames to write for `block` (interleaved stereo) under `plan`, in `out`. Returns the
/// interleaved slice to write.
pub fn apply<'a>(plan: LeadPlan, block: &[i16], out: &'a mut Vec<i16>) -> &'a [i16] {
    out.clear();
    match plan {
        LeadPlan::Keep => out.extend_from_slice(block),
        LeadPlan::Trim => out.extend_from_slice(&block[..block.len().saturating_sub(2)]),
        LeadPlan::Pad => {
            out.extend_from_slice(block);
            if let [.., left, right] = block {
                out.extend_from_slice(&[*left, *right]);
            }
        }
        LeadPlan::Prime(frames) => {
            out.resize(frames * 2, 0);
            out.extend_from_slice(block);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(lead: &mut PlaybackLead, delays: &[i64]) -> Vec<LeadPlan> {
        delays.iter().map(|&d| lead.plan(Some(d))).collect()
    }

    #[test]
    fn a_stream_that_is_not_playing_is_primed_with_the_margin() {
        let mut lead = PlaybackLead::default();
        assert_eq!(lead.plan(Some(0)), LeadPlan::Prime(128));
        assert_eq!(lead.plan(Some(-3)), LeadPlan::Prime(128));
    }

    #[test]
    fn it_waits_for_a_whole_window_of_troughs_before_it_corrects() {
        let mut lead = PlaybackLead::default();
        let plans = run(&mut lead, &[576; TROUGH_WRITES]);
        assert_eq!(
            plans[..TROUGH_WRITES - 1],
            [LeadPlan::Keep; TROUGH_WRITES - 1]
        );
        assert_eq!(plans[TROUGH_WRITES - 1], LeadPlan::Trim);
    }

    #[test]
    fn the_lowest_trough_decides_and_the_band_holds_still() {
        let mut lead = PlaybackLead::default();
        run(&mut lead, &[400; TROUGH_WRITES]);
        // One low trough in the window: no trim, the margin is what it is there for.
        assert_eq!(lead.plan(Some(150)), LeadPlan::Keep);
        assert_eq!(lead.plan(Some(400)), LeadPlan::Keep);
        let mut lead = PlaybackLead::default();
        let edges = [96, 160, 96, 160, 96, 160, 96, 160];
        assert_eq!(run(&mut lead, &edges).last(), Some(&LeadPlan::Keep));
        let mut lead = PlaybackLead::default();
        assert_eq!(
            run(&mut lead, &[95; TROUGH_WRITES]).last(),
            Some(&LeadPlan::Pad)
        );
        let mut lead = PlaybackLead::default();
        assert_eq!(
            run(&mut lead, &[161; TROUGH_WRITES]).last(),
            Some(&LeadPlan::Trim)
        );
    }

    #[test]
    fn an_unreadable_delay_keeps_the_block_and_starts_the_window_over() {
        let mut lead = PlaybackLead::default();
        run(&mut lead, &[576; TROUGH_WRITES - 1]);
        assert_eq!(lead.plan(None), LeadPlan::Keep);
        assert_eq!(lead.plan(Some(576)), LeadPlan::Keep, "a new window");
        lead.restart();
        assert_eq!(
            run(&mut lead, &[576; TROUGH_WRITES]).last(),
            Some(&LeadPlan::Trim)
        );
    }

    #[test]
    fn each_plan_writes_the_frames_it_says() {
        let block: Vec<i16> = (1..=8).collect(); // 4 stereo frames
        let mut out = Vec::new();
        assert_eq!(apply(LeadPlan::Keep, &block, &mut out), &block[..]);
        assert_eq!(apply(LeadPlan::Trim, &block, &mut out), &block[..6]);
        assert_eq!(
            apply(LeadPlan::Pad, &block, &mut out),
            &[1, 2, 3, 4, 5, 6, 7, 8, 7, 8]
        );
        assert_eq!(
            apply(LeadPlan::Prime(2), &block, &mut out),
            &[0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]
        );
    }
}
