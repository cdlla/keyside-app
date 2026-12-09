//! The Send combination… dialog.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use kvmd_client::hid::combo::{combo_events, combo_label};
use kvmd_client::hid::keyboard::{KeyMapper, KeyPlatform};
use tracing::debug;

use super::ask_name;
use super::capture::{CaptureOutcome, ComboCapture, release_before_capture};
use super::saved::add_shortcut;
use crate::ui::dialogs::{close_on_click, dialog_view};
use crate::ui::viewer::Viewer;

/// The Send combination… dialog: captures one combination from the local keyboard and sends it, optionally saving
/// it to the profile. Captured keys never reach the remote machine.
pub(super) fn open_send_combo(viewer: &Rc<Viewer>, platform: KeyPlatform) {
    let released = release_before_capture(&mut viewer.tracker.borrow_mut());
    for ev in released {
        viewer.send(ev);
    }
    let mapper = KeyMapper { platform, swap_cmd_ctrl: viewer.profile.borrow().swap_cmd_ctrl };
    let capture = Rc::new(RefCell::new(ComboCapture::default()));

    let shown = gtk::Label::new(Some("Press a key combination"));
    shown.add_css_class("title-2");
    shown.set_wrap(true);
    let send = gtk::Button::with_label("Send");
    send.add_css_class("suggested-action");
    let save = gtk::Button::with_label("Send & save");
    let cancel = gtk::Button::with_label("Cancel");
    for b in [&send, &save] {
        b.set_sensitive(false);
    }
    let view = dialog_view(&[shown.upcast_ref()], &[&cancel, &save, &send]);
    let dialog = adw::Dialog::builder().title("Send combination").content_width(360).child(&view).build();

    // Capture phase on the dialog: every key goes to the capture, none activates a button or closes the dialog.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let on_key = {
        let (capture, shown, send, save) = (capture.clone(), shown.clone(), send.clone(), save.clone());
        let dialog = dialog.downgrade();
        move |keycode: u32, pressed: bool| {
            let mut c = capture.borrow_mut();
            if c.key(mapper, keycode, pressed) == CaptureOutcome::Cancel {
                drop(c);
                if let Some(d) = dialog.upgrade() {
                    d.close();
                }
                return;
            }
            if let Some(label) = c.label() {
                shown.set_label(&label);
            }
            let complete = c.codes().is_some();
            send.set_sensitive(complete);
            save.set_sensitive(complete);
        }
    };
    let on_press = on_key.clone();
    keys.connect_key_pressed(move |_, _, keycode, _| {
        on_press(keycode, true);
        glib::Propagation::Stop
    });
    keys.connect_key_released(move |_, _, keycode, _| on_key(keycode, false));
    dialog.add_controller(keys);

    let captured = {
        let capture = capture.clone();
        move || capture.borrow().codes().map(<[_]>::to_vec)
    };
    close_on_click(&cancel, &dialog);
    {
        let (weak, dialog, captured) = (Rc::downgrade(viewer), dialog.downgrade(), captured.clone());
        send.connect_clicked(move |_| {
            let (Some(v), Some(codes)) = (weak.upgrade(), captured()) else { return };
            send_combo(&v, &codes);
            if let Some(d) = dialog.upgrade() {
                d.close();
            }
        });
    }
    {
        let (weak, dialog) = (Rc::downgrade(viewer), dialog.downgrade());
        save.connect_clicked(move |_| {
            let (Some(v), Some(codes)) = (weak.upgrade(), captured()) else { return };
            send_combo(&v, &codes);
            if let Some(d) = dialog.upgrade() {
                d.close();
            }
            glib::spawn_future_local(async move { save_shortcut(&v, codes).await });
        });
    }
    viewer.window().track_bar_dialog(&dialog);
    dialog.present(Some(viewer.window().window()));
}

fn send_combo(viewer: &Viewer, codes: &[&'static str]) {
    debug!("sending combination {}", combo_label(codes));
    for ev in combo_events(codes) {
        viewer.send(ev);
    }
}

/// Asks for a name (default: the combination's label) and saves the shortcut to the profile.
async fn save_shortcut(viewer: &Rc<Viewer>, codes: Vec<&'static str>) {
    let Some(name) = ask_name(viewer, "Save combination", &combo_label(&codes), "Save").await else { return };
    viewer.edit_profile(|p| add_shortcut(p, &name, &codes));
    viewer.rebuild_keys_menu();
}
