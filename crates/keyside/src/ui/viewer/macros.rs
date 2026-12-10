//! Playing saved macros on the viewer.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use kvmd_client::hid::event::InputEvent;
use tracing::debug;

use super::Viewer;
use crate::ui::keys::playable_schedule;

impl Viewer {
    /// Rebuilds the bar's Keys menu from the profile; call after any edit to its shortcuts or macros. A playing
    /// macro that the edit deleted or renamed is stopped.
    pub fn rebuild_keys_menu(&self) {
        let released = self.playback.borrow_mut().stop_if_removed(&self.profile.borrow().macros);
        if let Some(released) = released {
            self.end_playback(released);
        }
        let menu = crate::ui::keys::keys_menu(&self.profile.borrow());
        self.win.bar().set_keys_menu(menu.upcast_ref());
    }

    /// Plays the profile's macro at `index`, stopping (and releasing) any macro already playing first. A macro that
    /// can't be played (unknown key, over the event limit) is ignored.
    /// While "Typing…" shows (kvmd hasn't yet accepted text sent to its typer), macros don't play. kvmd queues HID
    /// events in order, so this mainly keeps the bar's activity simple: it doesn't stop a macro's keys from following
    /// text that kvmd accepted but is still typing.
    pub fn play_macro(self: &Rc<Self>, index: usize) {
        if self.activity.borrow().typing() {
            debug!("not playing macro {index}: text is being sent to the typer");
            return;
        }
        let Some(saved) = self.profile.borrow().macros.get(index).cloned() else { return };
        let Some(schedule) = playable_schedule(&saved) else { return };
        debug!("playing macro {index} ({} steps)", schedule.len());
        self.cancel_macro_timer();
        let released = self.playback.borrow_mut().start(&saved, schedule);
        for ev in released {
            self.send(ev);
        }
        self.activity.borrow_mut().macro_started(&saved.name);
        self.refresh_activity();
        self.schedule_macro_step();
    }

    /// Stops the playing macro, if any: releases what it holds and clears the bar's activity.
    pub fn stop_macro(&self) {
        let released = self.playback.borrow_mut().stop();
        if let Some(released) = released {
            self.end_playback(released);
        }
    }

    pub fn macro_playing(&self) -> bool {
        self.playback.borrow().is_playing()
    }

    /// After playback has stopped: cancels its timer, sends `released` and takes "Playing…" off the bar.
    pub(super) fn end_playback(&self, released: Vec<InputEvent>) {
        self.cancel_macro_timer();
        for ev in released {
            self.send(ev);
        }
        self.activity.borrow_mut().macro_ended();
        self.refresh_activity();
    }

    pub(super) fn cancel_macro_timer(&self) {
        if let Some(id) = self.macro_timer.borrow_mut().take() {
            id.remove();
        }
    }

    /// Waits for the next step of the playing macro, or ends playback after the last one.
    pub(super) fn schedule_macro_step(self: &Rc<Self>) {
        let Some(delay) = self.playback.borrow().next_delay() else {
            self.stop_macro();
            return;
        };
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(delay, move || {
            let Some(v) = weak.upgrade() else { return };
            // The source is gone once it has fired: forget it without removing it.
            v.macro_timer.borrow_mut().take();
            let ev = v.playback.borrow_mut().next_event();
            if let Some(ev) = ev {
                v.send(ev);
            }
            v.schedule_macro_step();
        });
        *self.macro_timer.borrow_mut() = Some(id);
    }
}
