//! intercom#36: the alive pip. The hub mixes a short soft tone into every listener leg (each cambox
//! return, the phones) every 10 s on its block clock; the cutters, the program and every other
//! output never get it; one live switch on the loopback level controls turns it off at once, and
//! the switch survives a restart in `levels_file`.

use std::sync::Arc;

use intercom_hub::dante_guard::DanteGuard;
use intercom_hub::engine::{Engine, InputBlock, OutputBlock};
use intercom_hub::levels_http::{control_router, levels_body, ControlState};
use intercom_hub::matrix::Matrix;
use intercom_hub::pip::{
    cycle_tick, interval_blocks, pip_peak, PipWave, PIP_FREQ_HZ, PIP_INTERVAL_S, PIP_LENGTH_MS,
    PIP_LEVEL_DBFS,
};
use intercom_hub::state::HubState;

const SNV: &str = include_str!("../../intercom.strih-snv.toml");
const PP: &str = include_str!("../../intercom.strih-pp.toml");
const STREAM_SNV: &str = include_str!("../../intercom.stream-snv.toml");
const STREAM_PP: &str = include_str!("../../intercom.stream-pp.toml");

const RATE: u32 = 48_000;
const BLOCK: usize = 256;

fn snv() -> Matrix {
    Matrix::from_toml(SNV).unwrap()
}

fn silent(e: &Engine) -> InputBlock {
    InputBlock::silent(e.participant_count())
}

/// Every output channel of a participant, concatenated.
fn out_of(o: &OutputBlock, id: usize, channels: usize) -> Vec<i16> {
    (1..=channels)
        .flat_map(|c| o.channel(id, c).unwrap().to_vec())
        .collect()
}

fn same(a: &OutputBlock, b: &OutputBlock, m: &Matrix) -> bool {
    m.participants
        .iter()
        .enumerate()
        .all(|(id, p)| out_of(a, id, p.out_channels) == out_of(b, id, p.out_channels))
}

// --- the shape -----------------------------------------------------------------------------------

#[test]
fn the_interval_is_ten_seconds_of_hub_blocks() {
    assert_eq!(PIP_INTERVAL_S, 10);
    assert_eq!(interval_blocks(RATE, BLOCK), 1875);
    assert_eq!(interval_blocks(RATE, BLOCK) * BLOCK as u64, 10 * 48_000);
    assert_eq!(interval_blocks(RATE, 4), 120_000);
    assert_eq!(PipWave::new(RATE, BLOCK).interval_blocks(), 1875);
}

#[test]
fn the_pip_is_a_short_soft_1_khz_tone_with_clickless_edges() {
    let w = PipWave::new(RATE, BLOCK);
    let s = w.samples();
    assert_eq!(PIP_LENGTH_MS, 60);
    assert_eq!(s.len(), 2880, "60 ms at 48 kHz");
    // About -30 dBFS peak, never above.
    assert_eq!(PIP_LEVEL_DBFS, -30.0);
    let peak = s.iter().fold(0f32, |m, v| m.max(v.abs()));
    let peak_dbfs = 20.0 * (peak / 32767.0).log10();
    assert!(peak <= pip_peak() + 1e-3, "{peak} > {}", pip_peak());
    assert!((-30.1..=-29.9).contains(&peak_dbfs), "{peak_dbfs}");
    assert!((1030.0..1040.0).contains(&pip_peak()));
    // 1 kHz: 60 cycles in 60 ms = 120 sign changes (+-1 at the zero ends).
    assert_eq!(PIP_FREQ_HZ, 1000.0);
    let crossings = s
        .windows(2)
        .filter(|p| (p[0] < 0.0) != (p[1] < 0.0) && p[0] != 0.0 && p[1] != 0.0)
        .count();
    assert!((118..=121).contains(&crossings), "{crossings}");
    // The raised-cosine ends: it starts and stops at zero, so neither edge clicks.
    assert_eq!(s[0], 0.0);
    assert!(s[s.len() - 1].abs() < 1e-3, "{}", s[s.len() - 1]);
    let first_ms = s[..48].iter().fold(0f32, |m, v| m.max(v.abs()));
    assert!(
        first_ms < 0.1 * pip_peak(),
        "the first ms rises softly: {first_ms}"
    );
    // No step anywhere is larger than the pure sine's own slope allows.
    let max_step = 2.0 * std::f32::consts::PI * PIP_FREQ_HZ / RATE as f32 * pip_peak();
    for p in s.windows(2) {
        assert!((p[1] - p[0]).abs() <= max_step * 1.01, "{p:?}");
    }
}

#[test]
fn a_block_carries_its_part_of_the_pip_and_nothing_between_pips() {
    let w = PipWave::new(RATE, BLOCK);
    let joined: Vec<f32> = (0..12).flat_map(|t| w.block_slice(t).to_vec()).collect();
    assert_eq!(
        joined,
        w.samples(),
        "ticks 0..12 carry the whole pip, in order"
    );
    assert_eq!(w.block_slice(11).len(), 2880 - 11 * 256);
    for t in [12, 13, 500, 1874] {
        assert!(w.block_slice(t).is_empty(), "tick {t}");
    }
    assert_eq!(w.block_slice(1875), w.block_slice(0));
    assert_eq!(w.block_slice(1875 * 7 + 3), w.block_slice(3));
}

// --- the engine ----------------------------------------------------------------------------------

#[test]
fn the_pip_lands_in_every_cambox_return_and_the_phones_never_the_cutters_or_the_program() {
    for (toml, listeners) in [(SNV, 8usize), (PP, 8)] {
        let m = Matrix::from_toml(toml).unwrap();
        let e = Engine::new(m.clone());
        assert_eq!(m.levels.pip().legs(), listeners);
        let out = e.mix_tick(&silent(&e), BLOCK, 0);
        let wave = PipWave::new(RATE, BLOCK);
        let first = &wave.samples()[..BLOCK];
        let want: Vec<i16> = first.iter().map(|v| v.round() as i16).collect();
        for (id, p) in m.participants.iter().enumerate() {
            let listener = (p.role == "cambox" && p.out_channels > 0) || p.name == "phones";
            assert_eq!(e.pip_targets()[id], listener, "{}", p.name);
            for ch in 1..=p.out_channels {
                let got = out.channel(id, ch).unwrap();
                if listener {
                    assert_eq!(got, want.as_slice(), "{} ch{ch}: the pip", p.name);
                } else {
                    assert!(
                        got.iter().all(|s| *s == 0),
                        "{} ch{ch} ({}) must never hear the pip",
                        p.name,
                        p.role
                    );
                }
            }
        }
        // The cutters, the program monitor / HDMI leg, the speakers: named, so a TOML change that
        // made one a listener fails here.
        for never in ["cutters", "vestibule", "speakers"] {
            if let Some(id) = m.id_of(never) {
                assert!(!e.pip_targets()[id], "{never}");
            }
        }
    }
}

#[test]
fn the_stream_boxes_have_no_listener_and_no_pip() {
    for toml in [STREAM_SNV, STREAM_PP] {
        let m = Matrix::from_toml(toml).unwrap();
        let e = Engine::new(m.clone());
        assert_eq!(m.levels.pip().legs(), 0);
        assert!(e.pip_targets().iter().all(|t| !t));
        assert!(same(
            &e.mix_tick(&silent(&e), BLOCK, 0),
            &e.mix_block(&silent(&e), BLOCK),
            &m
        ));
        let state = serde_json::to_value(HubState::snapshot(&m, "t", &[])).unwrap();
        assert!(state.get("pip").is_none(), "no pip facet without listeners");
    }
}

#[test]
fn two_pips_are_exactly_1875_blocks_apart() {
    let m = snv();
    let e = Engine::new(m.clone());
    let cam1 = m.id_of("cam1").unwrap();
    let audible: Vec<u64> = (0..2 * 1875 + 40)
        .filter(|t| {
            let o = e.mix_tick(&silent(&e), BLOCK, *t);
            o.channel(cam1, 1).unwrap().iter().any(|s| *s != 0)
        })
        .collect();
    let first: Vec<u64> = (0..12).collect();
    let second: Vec<u64> = (1875..1887).collect();
    let third: Vec<u64> = (3750..3762).collect();
    let want: Vec<u64> = first.into_iter().chain(second).chain(third).collect();
    assert_eq!(audible, want);
}

#[test]
fn off_the_output_is_bit_identical_to_the_mix_without_a_pip() {
    let m = snv();
    let e = Engine::new(m.clone());
    // A real signal on every input, so a stray +0.0 or a reordered sum would show.
    let mut input = silent(&e);
    for (id, p) in m.participants.iter().enumerate() {
        let chans = (0..p.in_channels)
            .map(|c| {
                (0..BLOCK)
                    .map(|i| ((i * 37 + id * 101 + c * 7) % 2001) as i16 - 1000)
                    .collect()
            })
            .collect();
        input.set(id, chans);
    }
    // On, in a block between pips: the plain mix.
    assert!(same(
        &e.mix_tick(&input, BLOCK, 500),
        &e.mix_block(&input, BLOCK),
        &m
    ));
    // On, in a pip block: the listeners differ, nothing else does.
    let with = e.mix_tick(&input, BLOCK, 0);
    let plain = e.mix_block(&input, BLOCK);
    assert!(!same(&with, &plain, &m));
    for (id, p) in m.participants.iter().enumerate() {
        if !e.pip_targets()[id] {
            assert_eq!(
                out_of(&with, id, p.out_channels),
                out_of(&plain, id, p.out_channels),
                "{}",
                p.name
            );
        }
    }
    // Off: every block, pip or not, is the plain mix bit for bit.
    assert!(m.levels.set_pip(false), "it was on");
    for t in [0, 5, 11, 12, 1875, 1880] {
        assert!(
            same(&e.mix_tick(&input, BLOCK, t), &plain, &m),
            "tick {t} off"
        );
    }
    // And back on at once, the next block.
    assert!(!m.levels.set_pip(true));
    assert!(!same(&e.mix_tick(&input, BLOCK, 1875), &plain, &m));
}

#[test]
fn no_slider_trims_the_pip() {
    let m = snv();
    let e = Engine::new(m.clone());
    let telefony = m.levels.index_of("telefony").unwrap();
    let master = m.levels.index_of("master").unwrap();
    m.levels.set(telefony, -60.0, true).unwrap();
    m.levels.set(master, -60.0, true).unwrap();
    let phones = m.id_of("phones").unwrap();
    // Tick 2 = a block past the 10 ms fade-in, at the full level.
    let out = e.mix_tick(&silent(&e), BLOCK, 2);
    let peak = out.peak_abs(phones);
    assert!((1000..=1037).contains(&peak), "{peak}");
}

// --- the state file ------------------------------------------------------------------------------

#[test]
fn the_switch_survives_a_reload_of_levels_file_and_is_on_when_nothing_is_stored() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("levels.toml");
    let m = snv();
    assert!(m.levels.pip().is_on(), "on by default");
    m.levels.set_pip(false);
    m.levels.save_file(&file).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("[pip]\nenabled = false"), "{text}");
    let fresh = snv();
    assert!(fresh.levels.pip().is_on());
    fresh.levels.load_file(&file);
    assert!(!fresh.levels.pip().is_on(), "the stored off is taken");
    // The sliders in the same file are untouched by it.
    assert_eq!(fresh.levels.states(), m.levels.states());
    // A file of an older hub (no [pip]) keeps it on.
    let old = snv();
    old.levels
        .apply_stored("[levels.cam1]\ndb = -3.0\nmuted = false\n")
        .unwrap();
    assert!(old.levels.pip().is_on());
    // A missing file keeps it on.
    let none = snv();
    none.levels.load_file(&dir.path().join("missing.toml"));
    assert!(none.levels.pip().is_on());
    // Stored on is read back on.
    m.levels.set_pip(true);
    m.levels.save_file(&file).unwrap();
    let back = snv();
    back.levels.set_pip(false);
    back.levels.load_file(&file);
    assert!(back.levels.pip().is_on());
}

// --- /api/state ----------------------------------------------------------------------------------

#[test]
fn api_state_shows_the_pip_additively() {
    let m = snv();
    let before = serde_json::to_value(HubState::snapshot(&m, "t", &[])).unwrap();
    assert_eq!(
        before["pip"],
        serde_json::json!({"enabled": true, "interval_s": 10, "legs": 8})
    );
    // The camera-box contract fields are all still there.
    for key in [
        "version",
        "sample_rate",
        "block_frames",
        "participants",
        "caught_up_ticks",
        "lost_ticks",
        "levels",
    ] {
        assert!(before.get(key).is_some(), "{key}");
    }
    // A snapshot taken before the switch reads the switch when it is serialized.
    let snap = HubState::snapshot(&m, "t", &[]);
    m.levels.set_pip(false);
    let after = serde_json::to_value(&snap).unwrap();
    assert_eq!(after["pip"]["enabled"], false);
}

// --- the control routes --------------------------------------------------------------------------

struct Control {
    base: String,
    file: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

async fn control(m: &Matrix) -> Control {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("levels.toml");
    let (_tx, rx) = tokio::sync::watch::channel(Arc::new(HubState::snapshot(m, "t", &[])));
    let router = control_router(ControlState {
        levels: m.levels.clone(),
        live: rx,
        levels_file: file.clone(),
        cameras: Default::default(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(intercom_hub::http_serve::serve(
        listener,
        router,
        DanteGuard::new(None, Vec::new()),
        std::future::pending(),
    ));
    Control {
        base: format!("http://{addr}"),
        file,
        _dir: dir,
    }
}

async fn post(c: &Control, body: &str) -> (u16, String) {
    let r = reqwest::Client::new()
        .post(format!("{}/api/pip", c.base))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

#[tokio::test]
async fn the_switch_turns_the_pip_off_live_and_stores_it() {
    let m = snv();
    let e = Engine::new(m.clone());
    let cam5 = m.id_of("cam5").unwrap();
    let c = control(&m).await;
    let v: serde_json::Value = reqwest::get(format!("{}/api/pip", c.base))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        v,
        serde_json::json!({"enabled": true, "interval_s": 10, "legs": 8})
    );
    assert!(e.mix_tick(&silent(&e), BLOCK, 2).peak_abs(cam5) > 1000);

    let (code, body) = post(&c, r#"{"enabled": false}"#).await;
    assert_eq!(code, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["enabled"], false);
    assert_eq!(v["saved"], true);
    // The running engine (a clone of the same matrix) is silent on the next block.
    assert_eq!(e.mix_tick(&silent(&e), BLOCK, 2).peak_abs(cam5), 0);
    // Stored: a hub restart keeps it off.
    let fresh = snv();
    fresh.levels.load_file(&c.file);
    assert!(!fresh.levels.pip().is_on());
    // /api/levels carries it for the page.
    let v: serde_json::Value = reqwest::get(format!("{}/api/levels", c.base))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["pip"]["enabled"], false);
    assert_eq!(v["pip"]["interval_s"], 10);

    let (code, _) = post(&c, r#"{"enabled": true}"#).await;
    assert_eq!(code, 200);
    assert!(e.mix_tick(&silent(&e), BLOCK, 2).peak_abs(cam5) > 1000);
}

#[tokio::test]
async fn a_bad_switch_body_is_refused_and_changes_nothing() {
    let m = snv();
    let c = control(&m).await;
    for body in [
        r#"{"enabled": "no"}"#,
        r#"{"enabled": false, "x": 1}"#,
        r#"{}"#,
        "off",
    ] {
        let (code, text) = post(&c, body).await;
        assert!(code == 400 || code == 415 || code == 422, "{body}: {code}");
        assert!(m.levels.pip().is_on(), "{body}: {text}");
    }
    assert!(!c.file.exists(), "nothing was written");
    // A web page elsewhere cannot flip it (the loopback Host guard covers the new route too).
    let r = reqwest::Client::new()
        .post(format!("{}/api/pip", c.base))
        .header("host", "evil.example")
        .header("content-type", "application/json")
        .body(r#"{"enabled": false}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);
    assert!(m.levels.pip().is_on());
}

#[tokio::test]
async fn a_hub_without_listeners_has_no_switch() {
    let m = Matrix::from_toml(
        r#"
[hub]
bind = "0.0.0.0:8790"
vban_bind = "0.0.0.0:6980"
sample_rate = 48000
block_frames = 4

[[participant]]
name = "prog"
role = "program_ref"
adapter = "vban"
in_stream = "prog"
in_channels = 1
out_channels = 0

[[participant]]
name = "cutters"
role = "cutters"
adapter = "none"
in_channels = 0
out_channels = 1

[[point]]
src = "prog"
in_ch = 1
dst = "cutters"
out_ch = 1

[[level]]
name = "prog"
label = "Program"
dst = "cutters"
sources = ["prog"]
"#,
    )
    .unwrap();
    assert_eq!(m.levels.pip().legs(), 0);
    let c = control(&m).await;
    let r = reqwest::get(format!("{}/api/pip", c.base)).await.unwrap();
    assert_eq!(r.status().as_u16(), 404);
    let (code, _) = post(&c, r#"{"enabled": false}"#).await;
    assert_eq!(code, 404);
    let body = levels_body(&m.levels, &HubState::snapshot(&m, "t", &[]));
    assert!(body.pip.is_none());
}

// --- the wiring ----------------------------------------------------------------------------------

#[test]
fn the_block_loop_mixes_with_the_pip_on_the_block_clock() {
    let main = include_str!("../src/main.rs");
    assert!(main.contains("let (tick, next) = intercom_hub::pip::cycle_tick(pip_tick, lost);"));
    assert!(main.contains("pip_tick = next;"));
    assert!(main.contains("engine.mix_tick(&input, block_frames, tick)"));
    assert!(
        !main.contains("engine.mix_block("),
        "the block loop must not mix without the pip"
    );
}

/// The block loop's cycles of one late wake (the grid's `run_batch`: the catch-up cycles with no
/// loss, then the current one with the lost ticks) keep the pip on the grid: the pip of tick 1875
/// still starts exactly where the grid says, whatever was lost before it.
#[test]
fn the_pip_clock_follows_the_grid_across_lost_ticks() {
    assert_eq!(cycle_tick(0, 0), (0, 1));
    assert_eq!(cycle_tick(7, 0), (7, 8));
    // A late wake: two catch-up cycles, then the current one after 3 lost ticks.
    let mut next = 1868;
    let mut mixed = Vec::new();
    for lost in [0, 0, 3] {
        let (t, n) = cycle_tick(next, lost);
        mixed.push(t);
        next = n;
    }
    assert_eq!(mixed, [1868, 1869, 1873]);
    // Then on time: 1874, 1875 (the next pip starts), 1876.
    for _ in 0..3 {
        let (t, n) = cycle_tick(next, 0);
        mixed.push(t);
        next = n;
    }
    assert_eq!(mixed[3..], [1874, 1875, 1876]);
    let w = PipWave::new(RATE, BLOCK);
    assert!(w.block_slice(mixed[4]) == w.block_slice(0) && !w.block_slice(1875).is_empty());
    assert!(w.block_slice(mixed[3]).is_empty());
    // Lost ticks over the pip's start: the blocks that remain still carry their own part.
    let (t, _) = cycle_tick(1874, 4);
    assert_eq!(t, 1878);
    assert_eq!(w.block_slice(t), w.block_slice(3));
}

#[test]
fn hub_alive_pip_sets_the_start_value_and_defaults_on() {
    // The deployed configs leave it out: the pip starts ON (owner 6.12.2026).
    assert!(snv().levels.pip().is_on(), "default on");
    // `[hub] alive_pip = false` starts it off: a config with no sliders (no live switch, e.g. a
    // test hub measuring silence) can still have it off. A value stored in levels_file still wins
    // at start on a hub with sliders.
    let off = SNV.replacen("[hub]\n", "[hub]\nalive_pip = false\n", 1);
    assert_ne!(off, SNV);
    let m = Matrix::from_toml(&off).unwrap();
    assert!(!m.levels.pip().is_on(), "alive_pip = false starts it off");
    assert!(!m.levels.pip().state().enabled);
}
