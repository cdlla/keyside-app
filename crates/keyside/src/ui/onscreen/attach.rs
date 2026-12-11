//! Connects the on-screen keyboard to its viewer.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use adw::prelude::*;
use gtk::{gdk, glib};
use kvmd_client::hid::event::InputEvent;

use super::fingers::Fingers;
use crate::ui::input::{point_in, stops_macro};
use crate::ui::touch::FingerId;
use crate::ui::viewer::Viewer;

/// Stands for the mouse's left button.
const MOUSE: FingerId = FingerId::MAX;

/// The on-screen keyboard of one viewer.
struct Typing {
    viewer: Rc<Viewer>,
    fingers: RefCell<Fingers>,
    /// The finger on the key that hides the keyboard.
    hiding: Cell<Option<FingerId>>,
    /// The single pending `Fingers` deadline.
    timer: RefCell<Option<glib::SourceId>>,
}

pub(crate) fn attach(viewer: &Rc<Viewer>) {
    let keyboard = viewer.window().keyboard().clone();
    let typing = Rc::new(Typing {
        viewer: viewer.clone(),
        fingers: RefCell::default(),
        hiding: Cell::new(None),
        timer: RefCell::default(),
    });
    let events = gtk::EventControllerLegacy::new();
    {
        let typing = typing.clone();
        events.connect_event(move |_, event| typing.event(event));
    }
    keyboard.widget().add_controller(events);
    {
        let (viewer, shown) = (viewer.clone(), keyboard.clone());
        keyboard.on_refresh(move || {
            let caps_lock = viewer.hid().is_some_and(|hid| hid.caps_lock);
            shown.show(&viewer.tracker.borrow(), caps_lock);
        });
    }
    {
        let typing = typing.clone();
        keyboard.widget().connect_visible_notify(move |board| {
            if board.is_visible() {
                typing.viewer.window().keyboard().keys_changed();
            } else {
                typing.reset();
            }
        });
    }
    viewer.window().window().connect_is_active_notify(move |w| {
        if !w.is_active() {
            typing.reset();
        }
    });
}

impl Typing {
    fn event(self: &Rc<Self>, event: &gdk::Event) -> glib::Propagation {
        use gdk::EventType as E;
        let left_button =
            || event.downcast_ref::<gdk::ButtonEvent>().is_some_and(|b| b.button() == gdk::BUTTON_PRIMARY);
        let touch = || event.event_sequence().as_ptr() as FingerId;
        match event.event_type() {
            E::TouchBegin => {
                self.viewer.window().note_touch();
                self.begin(touch(), event);
            }
            E::TouchUpdate => self.fingers.borrow_mut().moved(touch(), Instant::now()),
            E::TouchEnd => self.end(touch()),
            // Names no finger that can be relied on.
            E::TouchCancel => self.reset(),
            E::ButtonPress if left_button() => self.begin(MOUSE, event),
            E::MotionNotify => self.fingers.borrow_mut().moved(MOUSE, Instant::now()),
            E::ButtonRelease if left_button() => self.end(MOUSE),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    fn begin(self: &Rc<Self>, finger: FingerId, event: &gdk::Event) {
        let window = self.viewer.window();
        let keyboard = window.keyboard();
        // The pointer has left the bar, and a bar that was tapped open is done with.
        window.pointer_off_bar();
        window.tap_outside_bar();
        if stops_macro(self.viewer.macro_playing(), true) {
            return self.viewer.stop_macro();
        }
        let Some(key) = point_in(keyboard.widget().upcast_ref(), event).and_then(|at| keyboard.key_at(at)) else {
            return;
        };
        let events = match key.code {
            None => return self.hiding.set(Some(finger)),
            Some(code) => {
                let tracker = &mut self.viewer.tracker.borrow_mut();
                self.fingers.borrow_mut().begin(finger, code, Instant::now(), tracker)
            }
        };
        self.send(events);
    }

    fn end(self: &Rc<Self>, finger: FingerId) {
        if self.hiding.get() == Some(finger) {
            self.hiding.set(None);
            return self.viewer.window().show_keyboard(false);
        }
        let events = self.fingers.borrow_mut().end(finger, Instant::now(), &mut self.viewer.tracker.borrow_mut());
        self.send(events);
    }

    /// Forgets the fingers and lets go of what they held or left held.
    fn reset(self: &Rc<Self>) {
        self.hiding.set(None);
        let events = self.fingers.borrow_mut().reset(&mut self.viewer.tracker.borrow_mut());
        self.send(events);
    }

    /// Sends `events`, shows which keys are held now, and waits for the next deadline.
    fn send(self: &Rc<Self>, events: Vec<InputEvent>) {
        for ev in events {
            self.viewer.send(ev);
        }
        self.viewer.window().keyboard().keys_changed();
        if let Some(old) = self.timer.borrow_mut().take() {
            old.remove();
        }
        let Some(deadline) = self.fingers.borrow().deadline() else { return };
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(deadline.saturating_duration_since(Instant::now()), move || {
            if let Some(this) = weak.upgrade() {
                // The source is gone once it has fired: forget it without removing it.
                *this.timer.borrow_mut() = None;
                let events = this.fingers.borrow_mut().poll(Instant::now(), &mut this.viewer.tracker.borrow_mut());
                this.send(events);
            }
        });
        *self.timer.borrow_mut() = Some(id);
    }
}
