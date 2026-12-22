//! The aplay egress pipe (issue 1424 part 3, kept for the card leg of issue 1438 when the HDMI leg
//! went in intercom#85): aplay reads one ALSA period at a time, so its pipe fill controller is
//! built for that read size, its ALSA buffer is the reserve after the prime, and its stderr lines
//! count xruns. Std-only.

use intercom_hub::alsa_card::{
    is_banner_line, is_xrun_line, ALSA_CARD_DEFAULT_PERIOD_FRAMES, ALSA_CARD_PERIODS,
};
use intercom_hub::alsa_leg::aplay_pipe_control_for;
use intercom_hub::asrc::ASRC_LOOKAHEAD;
use intercom_hub::pipe_fill::{
    pipe_setpoint, pipe_setpoint_for, PipeFillControl, PipeFillPlan, PIPE_HIGH_FRAMES,
    PIPE_TARGET_FRAMES, PW_GRAPH_BURST_FRAMES,
};

/// The card leg's default ALSA period (one hub block) and its four-period buffer.
const PERIOD: usize = ALSA_CARD_DEFAULT_PERIOD_FRAMES;
const BUFFER: usize = ALSA_CARD_PERIODS * ALSA_CARD_DEFAULT_PERIOD_FRAMES;

#[test]
fn an_aplay_underrun_line_counts_as_an_xrun() {
    assert!(is_xrun_line("underrun!!! (at least 3.211 ms long)"));
    assert!(!is_xrun_line(
        "Playing raw data 'stdin' : Signed 16 bit Little Endian, Rate 48000 Hz, Stereo"
    ));
    assert!(!is_xrun_line(
        "aplay: main:850: audio open error: Device or resource busy"
    ));
}

#[test]
fn the_aplay_leg_holds_its_pipe_at_its_own_read_size_and_pw_cat_keeps_1024() {
    // pw-cat reads a 1024-frame graph quantum: unchanged
    assert_eq!(PIPE_TARGET_FRAMES, 2 * PW_GRAPH_BURST_FRAMES);
    assert_eq!(PIPE_HIGH_FRAMES, 4 * PW_GRAPH_BURST_FRAMES);
    assert_eq!(pipe_setpoint(256), 1792);
    assert_eq!(pipe_setpoint_for(256, PW_GRAPH_BURST_FRAMES), 1792);
    // aplay reads one period (256 frames): two periods primed, 640 frames held (13.3 ms)
    assert_eq!(pipe_setpoint_for(256, PERIOD), 640);
    let mut c = PipeFillControl::with_quantum(48000, PERIOD);
    // Issue 1461: the prime's silence also covers the resampler's 16-frame look-ahead the first
    // rendered block falls short of a block, so the pipe still holds two periods + a block.
    let prime = c.plan_block(0, 0, 256);
    assert_eq!(
        prime.plan,
        PipeFillPlan::TopUp {
            silence_frames: 512 + ASRC_LOOKAHEAD
        },
        "the prime is two aplay periods, not two pw-cat quanta"
    );
    assert_eq!(prime.written_frames(), 512 + 256);
    assert_eq!(
        c.plan_block(5_333_333, 768, 256).plan,
        PipeFillPlan::StartHold,
        "aplay has not read yet: the block would take the fill above the target"
    );
    c.sample(6_000_000, 512);
    assert!(c.started(), "aplay's first read ends the start hold");
    let r = c.plan_block(10_666_666, 512, 256);
    assert_eq!(r.plan, PipeFillPlan::Write);
    assert_eq!(c.asrc_stats().map(|d| d.setpoint_frames), Some(640));
    assert_eq!(
        c.plan_block(16_000_000, 1100, 256).plan,
        PipeFillPlan::Drop,
        "above target + two periods (1024) the block is trimmed"
    );
    // the pw-cat controller is untouched
    let mut pw = PipeFillControl::new(48000);
    assert_eq!(
        pw.plan_block(0, 0, 256).plan,
        PipeFillPlan::TopUp {
            silence_frames: 2048 + ASRC_LOOKAHEAD
        }
    );
}

#[test]
fn aplays_start_banner_is_never_its_exit_reason() {
    assert!(is_banner_line(
        "Playing raw data 'stdin' : Signed 16 bit Little Endian, Rate 48000 Hz, Stereo"
    ));
    assert!(!is_banner_line(
        "aplay: main:850: audio open error: Device or resource busy"
    ));
}

#[test]
fn before_aplays_first_read_a_block_is_held_never_trimmed() {
    let mut c = aplay_pipe_control_for(48000, PERIOD, BUFFER);
    // the prime: pipe target + aplay's ALSA buffer (+ the period it holds, less the one read it
    // keeps taking in step with the hub, issue 1461) + the resampler's look-ahead the first
    // rendered block falls short of a block
    assert_eq!(
        c.plan_block(0, 0, 256).plan,
        PipeFillPlan::TopUp {
            silence_frames: 512 + 1024 + ASRC_LOOKAHEAD
        }
    );
    // aplay has not read: the prime still sits in the pipe, the block is the start hold
    assert_eq!(
        c.plan_block(5_333_333, 2048, 256).plan,
        PipeFillPlan::StartHold
    );
    // even above the trim mark (2304 = 1024 + aplay's buffer) it is the start hold, never a trim
    assert_eq!(
        c.plan_block(10_666_666, 2400, 256).plan,
        PipeFillPlan::StartHold
    );
}

#[test]
fn an_aplay_xrun_rearms_one_prime_and_otherwise_never_tops_up() {
    let mut c = aplay_pipe_control_for(48000, PERIOD, BUFFER);
    let _ = c.plan_block(0, 0, 256);
    c.sample(1_000_000, 0); // aplay's first read
    assert!(c.started());
    // a pipe left near empty for a long time is NOT topped up: aplay's ALSA buffer is the reserve
    for k in 1..20u64 {
        c.sample(k * 5_333_333 - 1_000_000, 10);
        let r = c.plan_block(k * 5_333_333, 10, 256);
        assert!(
            !matches!(r.plan, PipeFillPlan::TopUp { .. }),
            "{k}: {:?}",
            r.plan
        );
    }
    // after aplay's own xrun the next write is a prime again (inside the gap that already happened)
    c.rearm_prime();
    let r = c.plan_block(20 * 5_333_333, 10, 256);
    assert!(r.first);
    assert_eq!(
        r.plan,
        PipeFillPlan::TopUp {
            silence_frames: 512 - 10 + 1024
        }
    );
}
