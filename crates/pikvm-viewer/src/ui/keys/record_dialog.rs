//! The Record macro… dialog.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use adw::prelude::*;
use gtk::glib;
use kvmd_client::hid::keyboard::{KeyMapper, KeyPlatform};
use tracing::debug;

use super::ask_name;
use super::capture::{CaptureOutcome, MacroCapture, RecordState};
use super::saved::{add_macro, default_macro_name};
use crate::ui::dialogs::{close_on_click, dialog_view};
use crate::ui::viewer::Viewer;

/// Shown in the Record macro dialog when a limit stops the recording.
const LIMIT_REACHED: &str = "Limit reached — recording stopped";

fn event_count(n: usize) -> String {
    if n == 1 { "1 event".to_owned() } else { format!("{n} events") }
}

/// The Record macro… dialog: records key presses and releases, with their timing, until Save, Cancel, a bare Esc
/// or a limit. Recorded keys never reach the remote machine.
pub(super) fn open_record_macro(viewer: &Rc<Viewer>, platform: KeyPlatform) {
    let mapper = KeyMapper { platform, swap_cmd_ctrl: viewer.profile.borrow().swap_cmd_ctrl };
    let capture = Rc::new(RefCell::new(Some(MacroCapture::new(Instant::now()))));

    let count = gtk::Label::new(Some("Type the keys to record"));
    count.add_css_class("title-2");
    let state = gtk::Label::new(Some("Recording… Esc stops"));
    state.add_css_class("dim-label");
    state.set_wrap(true);
    let save = gtk::Button::with_label("Save");
    save.add_css_class("suggested-action");
    save.set_sensitive(false);
    let cancel = gtk::Button::with_label("Cancel");
    let view = dialog_view(&[count.upcast_ref(), state.upcast_ref()], &[&cancel, &save]);
    let dialog = adw::Dialog::builder().title("Record macro").content_width(360).child(&view).build();

    let refresh = {
        let (capture, count, state, save) = (capture.clone(), count.clone(), state.clone(), save.clone());
        move || {
            let c = capture.borrow();
            let Some(c) = c.as_ref() else { return };
            if !c.is_empty() {
                count.set_label(&event_count(c.len()));
            }
            save.set_sensitive(!c.is_empty());
            match c.state() {
                RecordState::Recording => {}
                RecordState::Stopped => state.set_label("Recording stopped"),
                RecordState::LimitReached => {
                    state.set_label(LIMIT_REACHED);
                    state.remove_css_class("dim-label");
                    state.add_css_class("error");
                }
            }
        }
    };

    // Capture phase on the dialog: while recording, every key goes to the recorder and none activates a button or
    // closes the dialog. Once stopped, keys work the dialog as usual (Esc closes it).
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let on_key = {
        let (capture, refresh, dialog) = (capture.clone(), refresh.clone(), dialog.downgrade());
        move |keycode: u32, pressed: bool| -> glib::Propagation {
            let outcome = {
                let mut c = capture.borrow_mut();
                let Some(c) = c.as_mut().filter(|c| c.state() == RecordState::Recording) else {
                    return glib::Propagation::Proceed;
                };
                c.key(mapper, keycode, pressed, Instant::now())
            };
            if outcome == CaptureOutcome::Cancel {
                if let Some(d) = dialog.upgrade() {
                    d.close();
                }
            } else {
                refresh();
            }
            glib::Propagation::Stop
        }
    };
    let on_press = on_key.clone();
    keys.connect_key_pressed(move |_, _, keycode, _| on_press(keycode, true));
    keys.connect_key_released(move |_, _, keycode, _| {
        on_key(keycode, false);
    });
    dialog.add_controller(keys);

    // The time limit can pass without a key event: check it every second while recording.
    let closed = Rc::new(Cell::new(false));
    {
        let (capture, closed) = (capture.clone(), closed.clone());
        glib::timeout_add_seconds_local(1, move || {
            if closed.get() {
                return glib::ControlFlow::Break;
            }
            let recording = {
                let mut c = capture.borrow_mut();
                let Some(c) = c.as_mut() else { return glib::ControlFlow::Break };
                c.tick(Instant::now());
                c.state() == RecordState::Recording
            };
            refresh();
            if recording { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
        });
    }
    dialog.connect_closed(move |_| closed.set(true));

    close_on_click(&cancel, &dialog);
    {
        let (weak, dialog) = (Rc::downgrade(viewer), dialog.downgrade());
        save.connect_clicked(move |_| {
            let Some(v) = weak.upgrade() else { return };
            let Some(recorded) = capture.borrow_mut().take().filter(|c| !c.is_empty()) else { return };
            if let Some(d) = dialog.upgrade() {
                d.close();
            }
            glib::spawn_future_local(async move { save_macro(&v, recorded).await });
        });
    }
    viewer.window().track_bar_dialog(&dialog);
    dialog.present(Some(viewer.window().window()));
}

/// Asks for a name (default "Macro <n>") and saves the recording to the profile.
async fn save_macro(viewer: &Rc<Viewer>, recorded: MacroCapture) {
    let initial = default_macro_name(&viewer.profile.borrow());
    let Some(name) = ask_name(viewer, "Save macro", &initial, "Save").await else { return };
    debug!("saving a macro of {} events", recorded.len());
    viewer.edit_profile(|p| add_macro(p, &name, recorded));
    viewer.rebuild_keys_menu();
}
