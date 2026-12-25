//! The Linux shell around the library: wstack's icon beside the clock (`wstack-tray`, intercom#131:
//! the lock of the session, the menu, the clipboard, the browser) with the tray's own two windows in
//! its GTK loop: the mix window (`linux_mix`, intercom#39), whose fallback is the browser, and the
//! question about a new cameraman (`linux_question`, intercom#115).

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use glib::ControlFlow;
use wstack_tray::{copy, open, Ended, Picture, Shown, Tray};

use intercom_tray::{
    fetch_newcomers, fetch_version, icon_pixel, now_ms, record_use, record_use_now, status_from,
    ControlUrl, HubStatus, Newcomer, ICON_SIZE, POLL_TIMEOUT, USAGE_COPY_URL, USAGE_EXIT,
    USAGE_OPEN,
};

/// How often GTK looks whether a phone waits.
const TICK: Duration = Duration::from_millis(200);
/// The lock's name in `XDG_RUNTIME_DIR` and the X class of the windows (the taskbar groups by it).
const NAME: &str = "intercom-tray";

fn shown(status: &HubStatus) -> Shown {
    let up = status.is_up();
    Shown {
        picture: Picture::draw(ICON_SIZE, |x, y| icon_pixel(up, x, y)),
        line: status.line(),
    }
}

/// What the icon asks every two seconds, on its own thread: the hub's version, and the phones that
/// wait for the cutter's yes.
fn look(control: &ControlUrl, newcomers: &Mutex<Vec<Newcomer>>, before: &mut HubStatus) -> Shown {
    let now = status_from(fetch_version(control.addr, POLL_TIMEOUT));
    if now != *before {
        match &now {
            HubStatus::Up(v) => tracing::info!(version = %v, "hub answers"),
            HubStatus::Down(why) => tracing::warn!(reason = %why, "hub does not answer"),
            HubStatus::Unknown => {}
        }
    }
    // A failed read keeps the open question; the status line shows a hub that is down.
    if now.is_up() {
        match fetch_newcomers(control.addr, POLL_TIMEOUT) {
            Ok(n) => *newcomers.lock().unwrap_or_else(|p| p.into_inner()) = n,
            Err(e) => tracing::debug!(error = %e, "the waiting phones were not read"),
        }
    }
    let answer = shown(&now);
    *before = now;
    answer
}

pub fn run(control: ControlUrl, open_at_start: bool) -> Result<(), String> {
    // Before GTK starts: `Tray::run` starts it too, but the windows are made first.
    glib::set_prgname(Some(NAME));
    glib::set_application_name("Interkom");
    gtk::init().map_err(|e| format!("no desktop to show the tray on (GTK): {e}"))?;

    let mix = crate::linux_mix::MixWindow::new(&control.url);
    let question = crate::linux_question::Question::new(control.addr);
    let newcomers = Arc::new(Mutex::new(Vec::<Newcomer>::new()));
    // Both wait for GTK's loop, which only the session's one tray gets to.
    if open_at_start {
        let mix = Rc::clone(&mix);
        glib::idle_add_local_once(move || mix.open(open));
    }
    {
        let newcomers = Arc::clone(&newcomers);
        glib::timeout_add_local(TICK, move || {
            question.show(&newcomers.lock().unwrap_or_else(|p| p.into_inner()));
            ControlFlow::Continue
        });
    }

    let (addr, url) = (control.addr, control.url.clone());
    // intercom#75: every menu item's use goes to the hub's usage log.
    let tray = Tray::new(NAME, shown(&HubStatus::Unknown))
        .line("Otvoriť hlasitosti", {
            let mix = Rc::clone(&mix);
            move || {
                record_use(addr, USAGE_OPEN);
                mix.open(open);
            }
        })
        .line("Kopírovať URL", move || {
            record_use(addr, USAGE_COPY_URL);
            copy(&url);
        })
        .gap()
        .end("Ukončiť ikonu (hub beží ďalej)");
    let mut before = HubStatus::Unknown;
    let ended = tray.run(move || look(&control, &newcomers, &mut before));
    match ended {
        Ok(Ended::ByHand) => {
            tracing::info!("exit from the menu (the hub keeps running)");
            record_use_now(addr, USAGE_EXIT, now_ms());
            mix.save();
            Ok(())
        }
        Ok(Ended::ThereIsOne) => {
            tracing::info!("another intercom-tray runs in this session; leaving");
            Ok(())
        }
        Err(e) => {
            mix.save();
            Err(format!("the tray icon: {e}"))
        }
    }
}
