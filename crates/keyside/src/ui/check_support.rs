//! Helpers for the GTK checks run by `tests/gtk_widgets.rs`, which build windows without showing them.
//!
//! libadwaita before 1.7 opens a dialog only once the dialog is drawn, and closing a dialog that never opened does
//! nothing: no `closed` signal, and closing its window turns into closing that dialog. Ubuntu 24.04 ships 1.5. On
//! those versions the checks show their windows (CI runs them on Xvfb) and wait for each dialog to open. From 1.7
//! on, windows are only realized and never appear.
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::glib;
use gtk::prelude::*;

/// Whether this libadwaita opens a dialog only once it is drawn (before 1.7).
pub(crate) fn dialogs_open_only_when_drawn() -> bool {
    adw::major_version() == 1 && adw::minor_version() < 7
}

/// Gets `window` ready to close the way a shown window does. GTK only closes a realized window, so it is always
/// realized. Before libadwaita 1.7 it is also shown, and drawn before this returns.
pub(crate) fn ready(window: &impl IsA<gtk::Window>) {
    let window: &gtk::Window = window.upcast_ref();
    if dialogs_open_only_when_drawn() {
        window.present();
        run_until(|| window.is_mapped(), "the window to be drawn");
    } else {
        WidgetExt::realize(window);
    }
}

/// Call after presenting a dialog on `window`. Before libadwaita 1.7, this waits three frames: the dialog opens on
/// its second.
pub(crate) fn settle(window: &impl IsA<gtk::Widget>) {
    let window: &gtk::Widget = window.upcast_ref();
    if !dialogs_open_only_when_drawn() {
        return;
    }
    let frames = Rc::new(Cell::new(0));
    let count = frames.clone();
    window.add_tick_callback(move |_, _| {
        count.set(count.get() + 1);
        if count.get() < 3 { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
    });
    run_until(|| frames.get() >= 3, "three frames");
}

fn run_until(done: impl Fn() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let context = glib::MainContext::default();
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
