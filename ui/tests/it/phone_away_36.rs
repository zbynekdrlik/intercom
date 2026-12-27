//! intercom#36 (owner 7.12.2026): the phone page tells the hub on every reconnect WHY it was
//! gone. The away episode's decisions (`intercom_ui::phone_away`) on the host.

use intercom_ui::phone_away::{
    AliveRecord, Away, AwayCause, PageLife, Trigger, LAST_PAGE_WINDOW_MS, NET_RECENT_MS,
    RELOAD_WINDOW_MS,
};
use intercom_ui::phone_logic::offer_body_with_reports;

#[test]
fn no_episode_no_report() {
    let a = Away::default();
    assert!(!a.open());
    assert_eq!(a.report(1000.0, None), None);
}

#[test]
fn a_hidden_page_that_lost_its_session_is_phone_side_with_its_hidden_time() {
    let mut a = Away::default();
    a.hidden(10_000.0);
    a.lost(30_000.0, Trigger::PcFailed); // the hub dropped it while the screen was locked
    a.visible(70_000.0);
    a.lost(70_100.0, Trigger::ResumeProbe); // the first trigger is the one kept
    let r = a.report(72_000.0, Some("wifi")).unwrap();
    assert_eq!(r.cause, AwayCause::Hidden.as_str());
    assert_eq!(r.away_ms, 62_000);
    assert_eq!(r.hidden_ms, 60_000);
    assert_eq!(r.trigger, Some("pc_failed"));
    assert_eq!(r.net_type.as_deref(), Some("wifi"));
    assert!(!r.reload);
}

#[test]
fn a_report_while_still_hidden_counts_the_open_span() {
    let mut a = Away::default();
    a.hidden(0.0);
    assert_eq!(a.report(5000.0, None).unwrap().hidden_ms, 5000);
}

#[test]
fn a_return_that_kept_the_session_ends_the_episode() {
    let mut a = Away::default();
    a.hidden(0.0);
    a.visible(9000.0);
    a.end();
    assert!(!a.open());
    // A later loss while visible is not blamed on that old hidden phase.
    a.lost(60_000.0, Trigger::MediaStall);
    let r = a.report(61_000.0, None).unwrap();
    assert_eq!(r.cause, "link_lost");
    assert_eq!(r.hidden_ms, 0);
    assert_eq!(r.away_ms, 1000);
}

#[test]
fn a_frozen_page_is_phone_side_from_the_start_of_its_gap() {
    let mut a = Away::default();
    a.frozen(20_000.0, 8000.0);
    a.lost(21_200.0, Trigger::ResumeProbe);
    let r = a.report(22_000.0, None).unwrap();
    assert_eq!(r.cause, "frozen");
    assert_eq!(r.frozen_ms, 8000);
    assert_eq!(r.away_ms, 10_000);
}

#[test]
fn offline_during_the_episode_is_network() {
    let mut a = Away::default();
    a.lost(1000.0, Trigger::IceGrace);
    a.offline(2000.0);
    a.online(7000.0);
    let r = a.report(8000.0, None).unwrap();
    assert_eq!(r.cause, "network");
    assert_eq!(r.offline_ms, 5000);
    assert_eq!(r.net_changes, 2);
}

#[test]
fn a_net_change_shortly_before_the_loss_is_its_cause_an_old_one_is_not() {
    let mut a = Away::default();
    a.net_change(0.0);
    a.lost(NET_RECENT_MS - 1.0, Trigger::MediaStall);
    assert_eq!(a.report(NET_RECENT_MS, None).unwrap().cause, "network");

    let mut b = Away::default();
    b.net_change(0.0);
    b.lost(NET_RECENT_MS + 1000.0, Trigger::MediaStall);
    assert_eq!(
        b.report(NET_RECENT_MS + 2000.0, None).unwrap().cause,
        "link_lost"
    );
}

#[test]
fn the_loss_while_offline_is_network_with_the_open_offline_span() {
    let mut a = Away::default();
    a.offline(0.0);
    a.lost(20_000.0, Trigger::PcFailed); // offline long before: still the network
    let r = a.report(30_000.0, None).unwrap();
    assert_eq!(r.cause, "network");
    assert_eq!(r.offline_ms, 10_000); // counted from the loss
}

#[test]
fn failed_offers_while_visible_are_the_hub_hidden_ones_are_not() {
    let mut a = Away::default();
    a.lost(0.0, Trigger::PcFailed);
    a.offer_failed(1.0, false);
    assert_eq!(a.report(1.0, None).unwrap().cause, "link_lost");
    a.offer_failed(2.0, true);
    a.offer_failed(3.0, true);
    let r = a.report(9000.0, None).unwrap();
    assert_eq!(r.cause, "hub_unreachable");
    assert_eq!(r.failed_offers, 2);
    assert_eq!(r.trigger, Some("pc_failed"));
}

#[test]
fn an_offer_failure_opens_the_episode_and_counts_itself() {
    let mut a = Away::default();
    a.offer_failed(5000.0, true);
    let r = a.report(9000.0, None).unwrap();
    assert_eq!(r.cause, "hub_unreachable");
    assert_eq!(r.failed_offers, 1);
    assert_eq!(r.trigger, Some("offer_failed"));
    assert_eq!(r.away_ms, 4000);
}

#[test]
fn spans_before_the_episode_count_from_its_start() {
    let mut a = Away::default();
    a.offline(0.0);
    a.lost(10_000.0, Trigger::MediaStall);
    assert_eq!(a.report(12_000.0, None).unwrap().offline_ms, 2000);
    a.online(13_000.0);
    let r = a.report(14_000.0, None).unwrap();
    assert_eq!((r.offline_ms, r.away_ms), (3000, 4000));
}

#[test]
fn the_network_wins_over_the_hub() {
    let mut a = Away::default();
    a.lost(0.0, Trigger::MediaStall);
    a.offer_failed(50.0, true);
    a.offline(100.0);
    assert_eq!(a.report(200.0, None).unwrap().cause, "network");
}

#[test]
fn a_reload_after_a_hidden_phase_is_hidden_and_marked_reload() {
    let mut a = Away::default();
    // The previous page was hidden at 100 s and seen alive last at 160 s (iOS then killed it).
    a.reloaded(400_000.0, 160_000.0, Some(100_000.0), false);
    let r = a.report(401_000.0, None).unwrap();
    assert_eq!(r.cause, "hidden");
    assert!(r.reload);
    assert_eq!(r.away_ms, 301_000);
    assert_eq!(r.hidden_ms, 300_000);
}

#[test]
fn a_plain_reload_is_reload_from_the_last_sign_of_life() {
    let mut a = Away::default();
    a.reloaded(10_000.0, 8000.0, None, true);
    let r = a.report(11_000.0, None).unwrap();
    assert_eq!(r.cause, "reload");
    assert!(r.reload);
    assert_eq!(r.away_ms, 3000);
}

#[test]
fn an_old_or_future_previous_page_is_a_fresh_join() {
    let mut a = Away::default();
    a.reloaded(RELOAD_WINDOW_MS + 2.0, 1.0, None, true);
    assert!(!a.open());
    a.reloaded(1000.0, 5000.0, None, true); // a clock that went back: no claim
    assert!(!a.open());
    a.reloaded(1000.0, 0.0, None, true);
    assert!(!a.open());
}

fn page(t: f64) -> PageLife {
    PageLife {
        t,
        hidden: None,
        online: true,
        connected: true,
        closed: false,
        phone: Some("96bf6dd7".into()),
        reload: false,
    }
}

fn record(page: PageLife) -> AliveRecord {
    AliveRecord { page, last: None }
}

#[test]
fn the_alive_record_round_trips_and_broken_values_are_none() {
    let r = AliveRecord {
        page: PageLife {
            hidden: Some(1000.0),
            closed: true,
            ..page(1234.0)
        },
        last: Some(page(99.0)),
    };
    assert_eq!(AliveRecord::parse(&r.to_json()), Some(r));
    for bad in ["", "{\"hidden\":1}", "nope"] {
        assert_eq!(AliveRecord::parse(bad), None);
    }
}

#[test]
fn a_record_of_an_older_page_still_opens_a_comeback_and_claims_nothing_else() {
    let r = AliveRecord::parse("{\"t\":160000,\"hidden\":100000}").unwrap();
    let mut a = Away::default();
    let old = r.old_page(false);
    a.found(400_000.0, &old);
    assert_eq!(a.report(401_000.0, None).unwrap().cause, "hidden");
    assert_eq!(old.report(401_000.0), None); // no session id: nothing the hub could tie
}

#[test]
fn a_visible_page_gone_for_an_hour_is_reported_as_plain_facts() {
    let mut a = Away::default();
    let old = record(page(1000.0)).old_page(true);
    let now = 1000.0 + 65.0 * 60_000.0;
    a.found(now, &old);
    assert!(!a.open(), "no cause is claimed");
    let last = old.report(now).unwrap();
    assert_eq!((last.phone.as_str(), last.age_ms), ("96bf6dd7", 3_900_000));
    assert_eq!(last.hidden_ms, None);
    assert!(last.online && last.connected && !last.closed);

    let body = offer_body_with_reports("v=0", "Simon", None, None, Some(&last));
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        v["last_page"],
        serde_json::json!({ "phone": "96bf6dd7", "age_ms": 3_900_000, "online": true,
            "connected": true, "closed": false })
    );
}

#[test]
fn the_facts_reach_back_one_event_day_and_never_into_the_future() {
    let p = page(1000.0);
    assert!(p.report(1000.0 + LAST_PAGE_WINDOW_MS).is_some());
    assert_eq!(p.report(1001.0 + LAST_PAGE_WINDOW_MS), None);
    assert_eq!(p.report(999.0), None);
    assert_eq!(page(0.0).report(1000.0), None);
    let hidden = PageLife {
        hidden: Some(400.0),
        ..p
    };
    assert_eq!(hidden.report(5000.0).unwrap().hidden_ms, Some(600));
}

#[test]
fn a_page_that_never_connected_passes_on_what_it_found() {
    let unconnected = PageLife {
        phone: None,
        connected: false,
        ..page(9000.0)
    };
    let passing = |last: PageLife| AliveRecord {
        page: unconnected.clone(),
        last: Some(last),
    };
    // Reloading a page that never connected explains nothing: the first page's end counts, and
    // whether the load after IT was a reload.
    let old = passing(page(1000.0)).old_page(true);
    assert_eq!(old, page(1000.0));
    let mut a = Away::default();
    a.found(10_000.0, &old);
    assert!(!a.open(), "a visible page that stopped is no reload");
    let reloaded = PageLife {
        reload: true,
        closed: true,
        ..page(1000.0)
    };
    a.found(10_000.0, &passing(reloaded).old_page(false));
    let r = a.report(10_000.0, None).unwrap();
    assert_eq!((r.cause, r.away_ms), ("reload", 9000));
    // Once connected itself, its own end is the one that matters.
    let r = AliveRecord {
        page: page(9000.0),
        last: Some(page(1000.0)),
    };
    assert_eq!(r.old_page(false), page(9000.0));
}

#[test]
fn a_closed_page_is_a_comeback_only_on_a_reload_even_if_it_was_hidden() {
    for hidden in [None, Some(7000.0)] {
        let r = record(PageLife {
            hidden,
            closed: true,
            ..page(8000.0)
        });
        let mut a = Away::default();
        a.found(10_000.0, &r.clone().old_page(false));
        assert!(!a.open(), "closed and opened again: a fresh join");
        a.found(10_000.0, &r.old_page(true));
        assert!(a.report(11_000.0, None).unwrap().reload);
    }
}

#[test]
fn the_offer_body_carries_the_report_only_when_there_is_one() {
    let plain = offer_body_with_reports("v=0", "Cam 1", Some("ab"), None, None);
    let v: serde_json::Value = serde_json::from_str(&plain).unwrap();
    assert!(v.get("away").is_none() && v.get("last_page").is_none());

    let mut a = Away::default();
    a.hidden(0.0);
    a.lost(1.0, Trigger::PcFailed);
    let r = a.report(2000.0, Some("cellular")).unwrap();
    let body = offer_body_with_reports("v=0", "Cam 1", Some("ab"), Some(&r), None);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let away = &v["away"];
    assert_eq!(away["cause"], "hidden");
    assert_eq!(away["away_ms"], 2000);
    assert_eq!(away["hidden_ms"], 2000);
    assert_eq!(away["trigger"], "pc_failed");
    assert_eq!(away["net_type"], "cellular");
    assert_eq!(away["reload"], false);
    assert_eq!(v["replaces"], "ab");
}

#[test]
fn every_cause_and_trigger_name_is_one_the_hub_accepts() {
    // Mirrors hub/src/phone_away.rs CAUSES / TRIGGERS (the hub maps anything else to "other").
    let causes = [
        "hidden",
        "frozen",
        "network",
        "hub_unreachable",
        "link_lost",
        "reload",
    ];
    for c in [
        AwayCause::Hidden,
        AwayCause::Frozen,
        AwayCause::Network,
        AwayCause::HubUnreachable,
        AwayCause::LinkLost,
        AwayCause::Reload,
    ] {
        assert!(causes.contains(&c.as_str()), "{c:?}");
    }
    let triggers = [
        "pc_failed",
        "ice_grace",
        "media_stall",
        "resume_probe",
        "connect_timeout",
        "offer_failed",
        "page_return",
    ];
    for t in [
        Trigger::PcFailed,
        Trigger::IceGrace,
        Trigger::MediaStall,
        Trigger::ResumeProbe,
        Trigger::ConnectTimeout,
        Trigger::OfferFailed,
        Trigger::PageReturn,
    ] {
        assert!(triggers.contains(&t.as_str()), "{t:?}");
    }
}

#[test]
fn a_page_closed_on_purpose_and_opened_again_is_no_comeback() {
    // Visible when it went, and this load is a plain navigation: a fresh join, nothing to report.
    let mut a = Away::default();
    a.reloaded(10_000.0, 8000.0, None, false);
    assert!(!a.open());
}

#[test]
fn a_loss_while_the_page_is_still_hidden_stays_the_hidden_phase() {
    let mut a = Away::default();
    a.hidden(0.0);
    a.lost(20_000.0, Trigger::PcFailed);
    a.end(); // it reconnected while still hidden
    a.lost(50_000.0, Trigger::MediaStall); // and lost it again, still hidden
    let r = a.report(52_000.0, None).unwrap();
    assert_eq!(r.cause, "hidden");
    // Counted from this loss: the session was up from its reconnect until then.
    assert_eq!((r.away_ms, r.hidden_ms), (2000, 2000));
}

#[test]
fn a_freeze_on_a_hidden_page_is_not_counted_twice() {
    let mut a = Away::default();
    a.hidden(0.0);
    a.frozen(9000.0, 8000.0);
    a.visible(10_000.0);
    a.frozen(20_000.0, 6000.0); // a hidden episode: still the hidden phase's time
    let r = a.report(21_000.0, None).unwrap();
    assert_eq!((r.cause, r.frozen_ms, r.hidden_ms), ("hidden", 0, 10_000));
}

#[test]
fn a_page_loaded_in_the_background_is_no_absence_but_its_losses_are_hidden_ones() {
    let mut a = Away::default();
    a.loaded_hidden(1000.0);
    assert!(!a.open(), "a first load has nothing to report");
    a.lost(5000.0, Trigger::PcFailed);
    let r = a.report(7000.0, None).unwrap();
    assert_eq!((r.cause, r.away_ms, r.hidden_ms), ("hidden", 2000, 2000));
}
