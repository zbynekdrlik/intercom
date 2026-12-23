//! Every integration test of the hub, linked into ONE program (intercom#104): Cargo builds one
//! program per file directly in `tests/`, and each links the whole hub again (59 files, ~74 MB each).
//! A new test file goes here with its `mod` line; without it the file is never compiled
//! (`every_test_file_is_in_the_program` below).
//!
//! `cargo test -p intercom-hub --test it <file>::` runs one file. A test that changes the whole
//! process stays a file of its own in `tests/`, with the reason in it (`dlink_late_pass_56.rs`).

mod support;

mod coturn;
mod fake_turn;
mod webrtc_phone;

mod alsa_card_1438;
mod alsa_matrix_1438;
mod api_status_69;
mod api_status_73;
mod aplay_pipe_1424;
mod aplay_pipe_bench_1424;
mod asrc_1461;
mod asrc_leg_1461;
mod cambox_mute_80;
mod check_config_1438;
mod config_api_69;
mod dante_guard_25;
mod deployed_matrix;
mod deployed_matrix_pp_1412;
mod dlink_5;
mod dlink_late_burst_56;
mod dlink_work_margin_56;
mod egress_asrc_1461;
mod egress_fill_1401;
mod egress_servo_1401;
mod headset_proof_53;
mod hub_catchup_1401;
mod hub_unit_provisioning_1345;
mod jitter_capture_1345;
mod levels_34;
mod levels_38;
mod local_egress_1345;
mod memory_lock_1401;
mod mix_thread_1401;
mod mjpeg_pacer_36;
mod ndi_video_1345;
mod no_cpu_pinning_5;
mod phone_access_115;
mod phone_away_36;
mod phone_codec_1345;
mod phone_ingress_buffer_1345;
mod phone_pacing_1345;
mod pip_36;
mod program_audio_1344;
mod return_addr_1431;
mod rig_contract_86;
mod rig_process_86;
mod turn_ice_1453;
mod ui_embed_48;
mod ui_usage_75;
mod vban_decode_rejects_1467;
mod vban_jitter_1401;
mod vban_jitter_bench_1401;
mod vban_jitter_state_1401;
mod vban_pcm24_1462;
mod vban_program_target_1401;
mod vban_rate_1345;
mod webrtc_ice_grace_42;
mod webrtc_leg_42;
mod webrtc_room_42;
mod webrtc_signal_42;
mod webrtc_turn_42;
mod webrtc_turn_relay_42;
mod webui_assets_1345;

/// A file without its `mod` line would drop out of the run with every check still green.
#[test]
fn every_test_file_is_in_the_program() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it");
    let main = include_str!("main.rs");
    let missing: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter_map(|f| f.strip_suffix(".rs").map(str::to_string))
        .filter(|m| m != "main" && !main.lines().any(|l| l == format!("mod {m};")))
        .collect();
    assert!(missing.is_empty(), "no `mod` line in main.rs: {missing:?}");
}
