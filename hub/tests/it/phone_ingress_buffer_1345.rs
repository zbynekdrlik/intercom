//! Issue 1345 live (24.9.2026, after the capture-buffer fix): the `phones` leg (then Janus) arrived
//! as 960-frame chunks, bursty from its mixer timer, into the default 8-block (2048-frame) VBAN ring
//! -> ~60 overruns/s = the phones' voice was chopped before it reached the operator and the
//! camboxes. The phones' ingress must use the same target-fill ring as the local capture input.
//!
//! Issue 1401 moved the buffer choice out of the daemon's `main` into `inputs::input_buffers`, so
//! this is checked on the real deployed matrices instead of on the text of `main.rs`. Issue 1461
//! (lane 2) gives that ingress the resampler leg every other foreign-clock input has; since
//! intercom#42 the phones-room thread feeds it (the Janus leg was removed in 1.9.43).

use intercom_hub::inputs::input_buffers;
use intercom_hub::matrix::{Matrix, ADAPTER_WEBRTC};
use intercom_hub::vban_io::BufferKind;

#[test]
fn the_phones_ingress_gets_the_resampler_leg_on_both_strih_hubs() {
    for (name, toml) in [
        (
            "strih-snv",
            include_str!("../../../intercom.strih-snv.toml"),
        ),
        ("strih-pp", include_str!("../../../intercom.strih-pp.toml")),
    ] {
        let m = Matrix::from_toml(toml).unwrap();
        let buffers = input_buffers(&m);
        let phones: Vec<usize> = m
            .participants
            .iter()
            .enumerate()
            .filter(|(_, p)| p.adapter == ADAPTER_WEBRTC)
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            phones.len(),
            1,
            "{name}: the deployed matrix has the phones leg"
        );
        for id in phones {
            // Issue 1461 lane 2: the phones run on the browsers' clocks, a foreign clock like a
            // VBAN sender's, so their ingress is the same resampler leg with a fixed target (the
            // local-capture ring only trimmed).
            assert_eq!(
                buffers[id].kind(),
                BufferKind::PhoneCapture,
                "{name}: the phones' ingress is not the trim-only local-capture ring"
            );
            let fill = buffers[id]
                .network_stats()
                .expect("the phones' ingress is a resampler leg");
            assert_eq!(
                fill.target_frames, 2048,
                "{name}: its fixed target: 42.7 ms"
            );
        }
    }
}
