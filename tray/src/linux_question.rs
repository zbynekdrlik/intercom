//! The question about a new cameraman (intercom#115, owner 23.12.2026: "vyskočiť na strih pc otázka
//! napravo dole"): one small window in the bottom right corner, name + Áno / Nie. It never takes
//! the keyboard focus, lies over a full-screen window too (both: `WindowType::Popup`) and stays
//! until it is answered or the phone is gone. Which newcomer it shows is
//! `intercom_tray::question_for` (tested); this is the GTK shell.

use std::cell::RefCell;
use std::net::SocketAddr;
use std::rc::Rc;

use gtk::prelude::*;

use intercom_tray::mix_window::bottom_right;
use intercom_tray::{
    post_answer, question_for, record_use, Newcomer, POLL_TIMEOUT, USAGE_NO, USAGE_YES,
};

use crate::linux_mix::monitors;

/// The window's title (it has no frame; a window list and the tests read it).
const TITLE: &str = "Interkom — nový kameraman";
const WIDTH: i32 = 380;
/// A new question's buttons wait this long: it appears where the last one was, and the second
/// half of a double click (or a click meant for what was there before) must not answer it.
const ARM_DELAY: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Default)]
struct State {
    shown: Option<String>,
    /// Answered here; the hub may list them for one more read.
    answered: Vec<String>,
}

pub struct Question {
    window: gtk::Window,
    name: gtk::Label,
    buttons: gtk::Box,
    state: Rc<RefCell<State>>,
}

impl Question {
    pub fn new(addr: SocketAddr) -> Self {
        // Popup = the window manager does not manage it. Openbox puts the focused full-screen window
        // (vswitcher) over every managed one, also over `keep_above` (29.12.2026).
        let window = gtk::Window::new(gtk::WindowType::Popup);
        window.set_title(TITLE);
        window.set_type_hint(gtk::gdk::WindowTypeHint::Notification);
        window.set_decorated(false);
        window.set_resizable(false);
        window.set_default_size(WIDTH, -1);

        let text = gtk::Label::new(Some("Pustiť do interkomu nového kameramana?"));
        text.set_xalign(0.0);
        let name = gtk::Label::new(None);
        name.set_xalign(0.0);
        name.set_line_wrap(true);
        name.set_line_wrap_mode(gtk::pango::WrapMode::WordChar);
        name.set_max_width_chars(30);
        let yes = gtk::Button::with_label("Áno");
        let no = gtk::Button::with_label("Nie");
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.pack_start(&yes, true, true, 0);
        buttons.pack_start(&no, true, true, 0);
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 8);
        rows.set_border_width(14);
        rows.pack_start(&text, false, false, 0);
        rows.pack_start(&name, false, false, 0);
        rows.pack_start(&buttons, false, false, 0);
        let frame = gtk::Frame::new(None);
        frame.add(&rows);
        window.add(&frame);
        window.connect_delete_event(|_, _| glib::Propagation::Stop);
        // The height follows the name's length: keep the corner.
        window.connect_size_allocate(|w, a| to_the_corner(w, (a.width(), a.height())));

        let state = Rc::new(RefCell::new(State::default()));
        for (button, answer, control) in [(&yes, true, USAGE_YES), (&no, false, USAGE_NO)] {
            let (state, window) = (Rc::clone(&state), window.clone());
            button.connect_clicked(move |_| {
                let Some(id) = state.borrow_mut().shown.take() else {
                    return;
                };
                window.hide();
                record_use(addr, control);
                state.borrow_mut().answered.push(id.clone());
                send(addr, id, answer, &state);
            });
        }
        Question {
            window,
            name,
            buttons,
            state,
        }
    }

    /// Show what the hub's last read asks for (GTK's tick).
    pub fn show(&self, waiting: &[Newcomer]) {
        let mut s = self.state.borrow_mut();
        s.answered.retain(|id| waiting.iter().any(|n| n.id == *id));
        let next = question_for(waiting, s.shown.as_deref(), &s.answered);
        match next {
            None => {
                if s.shown.take().is_some() {
                    tracing::info!("question: the newcomer is not waiting any more");
                    self.window.hide();
                }
            }
            Some(n) => {
                // The screen can change while the question is up, and nobody else moves this window.
                if s.shown.is_some() {
                    to_the_corner(&self.window, self.window.size());
                }
                if self.name.text() != n.name {
                    self.name.set_markup(&format!(
                        "<span size='x-large' weight='bold'>{}</span>",
                        glib::markup_escape_text(&n.name)
                    ));
                }
                if s.shown.as_deref() != Some(&n.id) {
                    tracing::info!(phone = %n.id, name = %n.name, "question: a new cameraman");
                    s.shown = Some(n.id.clone());
                    self.buttons.set_sensitive(false);
                    self.window.show_all();
                    let (buttons, state) = (self.buttons.clone(), Rc::clone(&self.state));
                    let id = n.id.clone();
                    glib::timeout_add_local_once(ARM_DELAY, move || {
                        if state.borrow().shown.as_ref() == Some(&id) {
                            buttons.set_sensitive(true);
                        }
                    });
                }
            }
        }
    }
}

fn to_the_corner(window: &gtk::Window, size: (i32, i32)) {
    if let Some((x, y)) = bottom_right(size, &monitors()) {
        if window.position() != (x, y) {
            window.move_(x, y);
        }
    }
}

/// Post the answer off the GTK loop; when it fails the question comes back.
fn send(addr: SocketAddr, id: String, yes: bool, state: &Rc<RefCell<State>>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let phone = id.clone();
    std::thread::spawn(move || {
        let sent = post_answer(addr, &phone, yes, POLL_TIMEOUT);
        let _ = tx.send(sent);
    });
    let state = Rc::clone(state);
    glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
        match rx.try_recv() {
            Ok(Ok(())) => tracing::info!(phone = %id, yes, "question: answered"),
            Err(std::sync::mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
            failed => {
                tracing::warn!(phone = %id, ?failed, "question: the answer did not reach the hub");
                state.borrow_mut().answered.retain(|a| *a != id);
            }
        }
        glib::ControlFlow::Break
    });
}
