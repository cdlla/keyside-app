//! The Keys menu: built-in combinations, saved shortcuts and macros, and its dialogs (Send combination…,
//! Record macro…, Manage…).

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use kvmd_client::hid::combo::{combo_events, combo_label};
use kvmd_client::hid::keyboard::KeyPlatform;
use tracing::debug;

use crate::ui::viewer::Viewer;

mod capture;
mod combo_dialog;
mod manage_dialog;
mod menu;
mod playback;
mod record_dialog;
mod saved;

pub use capture::{CaptureOutcome, ComboCapture, MacroCapture, RecordState, release_before_capture};
pub use menu::{keys_menu, keys_target, parse_keys_target};
pub use playback::{MacroPlayer, Playback, playable_schedule};
pub use saved::{SavedKind, add_macro, add_shortcut, delete_saved, rename_saved};

/// Installs the Keys menu's window actions and the menu itself.
pub(crate) fn install(viewer: &Rc<Viewer>) {
    let window = viewer.window().window().clone();

    let send_keys = gio::SimpleAction::new("send-keys", Some(glib::VariantTy::STRING));
    let weak = Rc::downgrade(viewer);
    send_keys.connect_activate(move |_, target| {
        let Some(v) = weak.upgrade() else { return };
        let Some(codes) = target.and_then(|t| t.str()).and_then(parse_keys_target) else { return };
        debug!("sending combination {}", combo_label(&codes));
        for ev in combo_events(&codes) {
            v.send(ev);
        }
    });
    window.add_action(&send_keys);

    let send_combo = gio::SimpleAction::new("send-combo", None);
    match KeyPlatform::current() {
        Some(platform) => {
            let weak = Rc::downgrade(viewer);
            send_combo.connect_activate(move |_, _| {
                if let Some(v) = weak.upgrade() {
                    combo_dialog::open_send_combo(&v, platform);
                }
            });
        }
        None => send_combo.set_enabled(false),
    }
    window.add_action(&send_combo);

    // The target of saved entries that can't be sent; never enabled.
    let unavailable = gio::SimpleAction::new("keys-unavailable", None);
    unavailable.set_enabled(false);
    window.add_action(&unavailable);

    let play = gio::SimpleAction::new("play-macro", Some(glib::VariantTy::UINT32));
    let weak = Rc::downgrade(viewer);
    play.connect_activate(move |_, target| {
        let (Some(v), Some(index)) = (weak.upgrade(), target.and_then(|t| t.get::<u32>())) else { return };
        if let Ok(index) = usize::try_from(index) {
            v.play_macro(index);
        }
    });
    window.add_action(&play);

    let record = gio::SimpleAction::new("record-macro", None);
    match KeyPlatform::current() {
        Some(platform) => {
            let weak = Rc::downgrade(viewer);
            record.connect_activate(move |_, _| {
                if let Some(v) = weak.upgrade() {
                    record_dialog::open_record_macro(&v, platform);
                }
            });
        }
        None => record.set_enabled(false),
    }
    window.add_action(&record);

    let manage = gio::SimpleAction::new("manage-keys", None);
    let weak = Rc::downgrade(viewer);
    manage.connect_activate(move |_, _| {
        if let Some(v) = weak.upgrade() {
            manage_dialog::open_manage(&v);
        }
    });
    window.add_action(&manage);

    viewer.rebuild_keys_menu();
}

/// A name prompt: `heading`, a Name field holding `initial`, Cancel and `accept`. Counts as a bar dialog while open.
/// Returns the entered name, or `None` if cancelled.
async fn ask_name(viewer: &Viewer, heading: &str, initial: &str, accept: &str) -> Option<String> {
    let dialog = adw::AlertDialog::new(Some(heading), None);
    dialog.add_responses(&[("cancel", "Cancel"), ("ok", accept)]);
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("cancel");
    let name = adw::EntryRow::builder().title("Name").text(initial).activates_default(true).build();
    let group = adw::PreferencesGroup::new();
    group.add(&name);
    dialog.set_extra_child(Some(&group));
    viewer.window().track_bar_dialog(&dialog);
    let response = dialog.choose_future(Some(viewer.window().window())).await;
    (response == "ok").then(|| name.text().to_string())
}

/// Test helpers shared by the submodules' tests.
#[cfg(test)]
pub(super) mod test_support {
    use std::time::{Duration, Instant};

    use kvmd_client::hid::combo::{MacroStep, SavedMacro};
    use kvmd_client::hid::event::InputEvent;
    use kvmd_client::hid::keyboard::{KeyMapper, KeyPlatform};

    use super::{CaptureOutcome, MacroCapture};
    use crate::profiles::{BarPosition, Profile};

    // Linux hardware keycodes (evdev + 8).
    pub(super) const CTRL: u32 = 29 + 8;
    pub(super) const ESC: u32 = 1 + 8;
    pub(super) const ALT: u32 = 56 + 8;
    pub(super) const F2: u32 = 60 + 8;
    pub(super) const KEY_A: u32 = 30 + 8;
    pub(super) const KEY_B: u32 = 48 + 8;
    pub(super) const KEY_C: u32 = 46 + 8;
    pub(super) const LEFT_META: u32 = 125 + 8;

    pub(super) const LINUX: KeyMapper = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: false };

    pub(super) fn key(code: &'static str, pressed: bool) -> InputEvent {
        InputEvent::Key { code, pressed }
    }

    pub(super) fn profile() -> Profile {
        Profile {
            name: "work".into(),
            host: "kvm.example".into(),
            port: 443,
            user: "admin".into(),
            fingerprint: None,
            uses_2fa: false,
            swap_cmd_ctrl: false,
            stream: Default::default(),
            bar_pinned: false,
            bar_position: BarPosition::Top,
            shortcuts: vec![],
            macros: vec![],
            play_audio: false,
            touchpad: false,
            paste_keymap: None,
        }
    }

    pub(super) fn sched(steps: &[(&'static str, bool)]) -> Vec<(Duration, InputEvent)> {
        steps.iter().map(|&(c, p)| (Duration::from_millis(30), key(c, p))).collect()
    }

    pub(super) fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Records `keys` (hardware keycode, pressed) 100 ms apart through the dialog's capture.
    pub(super) fn record(mapper: KeyMapper, keys: &[(u32, bool)]) -> (MacroCapture, Instant) {
        let start = Instant::now();
        let mut c = MacroCapture::new(start);
        let mut at = start;
        for &(keycode, pressed) in keys {
            at += ms(100);
            assert_eq!(c.key(mapper, keycode, pressed, at), CaptureOutcome::Continue);
        }
        (c, at)
    }

    pub(super) fn typed_abc() -> Vec<(u32, bool)> {
        [KEY_A, KEY_B, KEY_C].iter().flat_map(|&k| [(k, true), (k, false)]).collect()
    }

    pub(super) fn saved(name: &str, steps: &[(&str, bool)]) -> SavedMacro {
        SavedMacro {
            name: name.into(),
            steps: steps.iter().map(|&(c, p)| MacroStep { code: c.into(), pressed: p, delay_ms: 30 }).collect(),
        }
    }
}
