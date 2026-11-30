//! The phones' ICE grace (intercom#42, the 29.11.2026 SNV drops; design issuecomment-7294358437).
//!
//! str0m's ICE-lite agent reads 15 s without a STUN check from the phone as `Disconnected`, a
//! transient state: a phone whose checks resume (Wi-Fi power save, a roam, a short radio gap)
//! goes back to connected. The hub keeps such a phone's session and slot for a 10 s grace and
//! ends it only when the grace runs out. A real str0m phone over localhost drives the REAL network
//! task: one that goes quiet and comes back keeps its session, one that stays quiet is ended.

mod webrtc_phone;

use webrtc_phone::*;

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use intercom_hub::webrtc_leg::PhoneFacet;

/// str0m's ICE-lite pair timeout (`is` 0.12 `RECENT_BINDING_REQUEST`).
const ICE_LITE_TIMEOUT: Duration = Duration::from_secs(15);
/// The hub's grace after `Disconnected` (the design's 10 s).
const GRACE: Duration = Duration::from_secs(10);

fn only_phone(hub: &Hub) -> Option<PhoneFacet> {
    let f = hub.shared.snapshot();
    assert!(f.phones.len() <= 1, "{f:?}");
    f.phones.into_iter().next()
}

/// Start a phone that goes quiet `after` its connect, for `len`; the run lasts `run_for`.
fn spawn_gapped_phone(
    hub: &Hub,
    display: &str,
    after: Duration,
    len: Duration,
    run_for: Duration,
) -> tokio::task::JoinHandle<(String, ClientRun)> {
    let opts = ClientOpts {
        base: hub.base.clone(),
        display: display.to_string(),
        run_for,
        stop: Arc::new(AtomicBool::new(false)),
        id_out: Arc::new(Mutex::new(None)),
        gap: Some((after, len)),
        ..Default::default()
    };
    tokio::task::spawn_blocking(move || run_client_with(opts))
}

/// Wait until the phone shows `disconnected` on the facet (it went quiet past str0m's 15 s);
/// returns that facet and when it was seen.
async fn wait_disconnected(hub: &Hub, within: Duration) -> (PhoneFacet, Instant) {
    let deadline = Instant::now() + within;
    loop {
        let p = only_phone(hub);
        if let Some(p) = p.as_ref().filter(|p| p.ice_state == "disconnected") {
            return (p.clone(), Instant::now());
        }
        assert!(
            Instant::now() < deadline,
            "the quiet phone never showed ice_state disconnected (kept in its grace) on /api/state: {p:?}, sessions_ended {}",
            hub.shared.snapshot().sessions_ended
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// A phone that goes Disconnected and recovers within the 10 s grace keeps its session and slot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_phone_whose_ice_comes_back_within_the_grace_keeps_its_session_and_slot() {
    let hub = start_hub(2).await;
    // Quiet 1 s after the connect for 17 s: the hub's ICE goes Disconnected ~15 s after the
    // phone's last check, the phone's checks resume ~2 s into the grace.
    let client = spawn_gapped_phone(
        &hub,
        "Simon",
        Duration::from_secs(1),
        ICE_LITE_TIMEOUT + Duration::from_secs(2),
        Duration::from_secs(30),
    );
    wait_for("the phone to connect", 5, || {
        only_phone(&hub).is_some_and(|p| p.connected)
    })
    .await;
    let before = only_phone(&hub).unwrap();

    let (quiet, _) = wait_disconnected(&hub, ICE_LITE_TIMEOUT + Duration::from_secs(5)).await;
    assert_eq!(quiet.id, before.id, "the same session, kept in its grace");
    assert_eq!(quiet.slot, before.slot);
    assert_eq!(hub.shared.snapshot().sessions_ended, 0);

    // The phone's checks resume: ICE is back, the session and its slot never went away.
    wait_for("ICE to recover", GRACE.as_secs(), || {
        only_phone(&hub).is_some_and(|p| matches!(p.ice_state, "connected" | "completed"))
    })
    .await;
    let back = only_phone(&hub).unwrap();
    assert_eq!(back.id, before.id, "recovered in place, no new session");
    assert_eq!(back.slot, before.slot, "the slot was kept");
    assert!(back.connected);
    let f = hub.shared.snapshot();
    assert_eq!(f.sessions_ended, 0, "{f:?}");
    assert_eq!(f.sessions_started, 1, "{f:?}");

    // The phone's audio reaches its slot again after the recovery.
    let rx_back = hub.jitter.lock().unwrap()[1].rx_packets;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let rx_later = hub.jitter.lock().unwrap()[1].rx_packets;
    assert!(
        rx_later > rx_back + 20,
        "the hub hears the phone again: {rx_back} -> {rx_later}"
    );
    // ... and past the grace it is still there.
    tokio::time::sleep(GRACE).await;
    let still = only_phone(&hub).expect("kept past the grace once recovered");
    assert_eq!(still.id, before.id);
    assert_eq!(hub.shared.snapshot().sessions_ended, 0);
    let (_, run) = client.await.unwrap();
    assert!(run.connected);
}

// A phone that stays Disconnected past the 10 s grace is ended and its slot freed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_phone_whose_ice_stays_quiet_past_the_grace_is_ended() {
    let hub = start_hub(2).await;
    // Quiet 1 s after the connect until the run ends: a phone that vanished.
    let client = spawn_gapped_phone(
        &hub,
        "Simon",
        Duration::from_secs(1),
        Duration::from_secs(120),
        ICE_LITE_TIMEOUT + GRACE + Duration::from_secs(10),
    );
    wait_for("the phone to connect", 5, || {
        only_phone(&hub).is_some_and(|p| p.connected)
    })
    .await;
    let before = only_phone(&hub).unwrap();

    let (quiet, seen) = wait_disconnected(&hub, ICE_LITE_TIMEOUT + Duration::from_secs(5)).await;
    assert_eq!(quiet.id, before.id);

    // Most of the grace later it still holds its session and slot ...
    tokio::time::sleep(GRACE - Duration::from_secs(2)).await;
    let held = only_phone(&hub).expect("still in its grace");
    assert_eq!(held.id, before.id);
    assert_eq!(held.ice_state, "disconnected");
    assert_eq!(hub.shared.snapshot().sessions_ended, 0);

    // ... and once the grace ran out it is ended, its slot free.
    wait_for("the grace to end the session", 5, || {
        only_phone(&hub).is_none()
    })
    .await;
    assert!(
        seen.elapsed() >= GRACE - Duration::from_millis(500),
        "ended {:?} after it showed disconnected, before the grace ran out",
        seen.elapsed()
    );
    let f = hub.shared.snapshot();
    assert_eq!(f.sessions_ended, 1, "{f:?}");
    assert_eq!(f.phones_connected, 0, "{f:?}");
    let (_, run) = client.await.unwrap();
    assert!(run.connected);
}
