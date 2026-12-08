//! The Keys menu: built-in combinations, saved shortcuts, and the Send combination… dialog.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use kvmd_client::hid::combo::{BUILTIN_SHORTCUTS, SavedShortcut, combo_events, combo_label, ctrl_alt_f, resolve_code};
use kvmd_client::hid::event::InputEvent;
use kvmd_client::hid::keyboard::{KeyMapper, KeyPlatform};
use kvmd_client::hid::tracker::PressedTracker;
use tracing::debug;

use crate::profiles::Profile;
use crate::ui::viewer::Viewer;

/// Tooltip on a saved shortcut that names a key code this build doesn't know.
const UNAVAILABLE_TOOLTIP: &str = "Contains a key this version doesn't know";

/// The `win.send-keys` target for `codes`: the codes joined with "+".
pub fn keys_target(codes: &[&str]) -> String {
    codes.join("+")
}

/// The key codes of a `win.send-keys` target; `None` if it is empty or names an unknown key.
pub fn parse_keys_target(s: &str) -> Option<Vec<&'static str>> {
    if s.is_empty() {
        return None;
    }
    s.split('+').map(resolve_code).collect()
}

fn send_keys_item(label: &str, codes: &[&str]) -> gio::MenuItem {
    let item = gio::MenuItem::new(Some(label), None);
    item.set_action_and_target_value(Some("win.send-keys"), Some(&keys_target(codes).to_variant()));
    item
}

/// The Keys menu for `profile`, in four sections: built-ins, saved shortcuts, macros (filled by the macro work),
/// and the dialogs.
pub fn keys_menu(profile: &Profile) -> gio::Menu {
    let builtins = gio::Menu::new();
    for (label, codes) in BUILTIN_SHORTCUTS {
        builtins.append_item(&send_keys_item(label, codes));
    }
    let f_keys = gio::Menu::new();
    for n in 1..=12 {
        f_keys.append_item(&send_keys_item(&format!("Ctrl+Alt+F{n}"), &ctrl_alt_f(n)));
    }
    builtins.append_submenu(Some("Ctrl+Alt+F1…F12"), &f_keys);

    let saved = gio::Menu::new();
    for shortcut in &profile.shortcuts {
        let item = match shortcut.resolve() {
            Some(codes) => send_keys_item(&shortcut.name, &codes),
            None => {
                let item = gio::MenuItem::new(Some(&shortcut.name), Some("win.keys-unavailable"));
                item.set_attribute_value("tooltip", Some(&UNAVAILABLE_TOOLTIP.to_variant()));
                item
            }
        };
        saved.append_item(&item);
    }

    let macros = gio::Menu::new();

    let tools = gio::Menu::new();
    tools.append(Some("Send combination…"), Some("win.send-combo"));
    tools.append(Some("Record macro…"), Some("win.record-macro"));
    tools.append(Some("Manage…"), Some("win.manage-keys"));

    let menu = gio::Menu::new();
    for section in [&builtins, &saved, &macros, &tools] {
        menu.append_section(None, section);
    }
    menu
}

/// Captures one key combination from local key events: the remote codes of the presses, in order, until every key
/// is released. A press after a complete combination starts a new one.
#[derive(Default)]
pub struct ComboCapture {
    /// Scratch tracker: filters auto-repeat and releases of keys pressed before the capture began.
    tracker: PressedTracker,
    codes: Vec<&'static str>,
    held: Vec<&'static str>,
}

/// What a key event means to the capture dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureOutcome {
    /// Keep capturing.
    Continue,
    /// A bare Esc (no other key held): close the dialog like Cancel.
    Cancel,
}

impl ComboCapture {
    /// Feeds one local key event, mapped to remote codes the way the session would map it. A bare Esc is not
    /// recorded and asks for the dialog to close; Esc with another key held is captured like any key.
    pub fn key(&mut self, mapper: KeyMapper, keycode: u32, pressed: bool) -> CaptureOutcome {
        let Some(events) = mapper.handle(&mut self.tracker, keycode, pressed, true) else {
            return CaptureOutcome::Continue;
        };
        for ev in events {
            let InputEvent::Key { code, pressed } = ev else { continue };
            if pressed && code == "Escape" && self.held.is_empty() {
                self.tracker.key(code, false);
                return CaptureOutcome::Cancel;
            }
            if pressed {
                if self.held.is_empty() {
                    self.codes.clear();
                }
                self.held.push(code);
                if !self.codes.contains(&code) {
                    self.codes.push(code);
                }
            } else {
                self.held.retain(|c| *c != code);
            }
        }
        CaptureOutcome::Continue
    }

    /// The captured codes once every key is released; `None` while keys are held or nothing has been pressed.
    pub fn codes(&self) -> Option<&[&'static str]> {
        (self.held.is_empty() && !self.codes.is_empty()).then_some(&self.codes[..])
    }

    /// The combination so far, as shown to the user.
    pub fn label(&self) -> Option<String> {
        (!self.codes.is_empty()).then(|| combo_label(&self.codes))
    }
}

/// Adds a saved shortcut for `codes`; a blank name falls back to the combination's label.
pub fn add_shortcut(profile: &mut Profile, name: &str, codes: &[&str]) {
    let name = name.trim();
    let name = if name.is_empty() { combo_label(codes) } else { name.to_owned() };
    profile.shortcuts.push(SavedShortcut { name, keys: codes.iter().map(|c| (*c).to_owned()).collect() });
}

/// What opening a capture dialog sends first: everything held on the remote machine is released, since the keys
/// that follow go to the dialog.
pub fn release_before_capture(tracker: &mut PressedTracker) -> Vec<InputEvent> {
    tracker.release_all()
}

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
                    open_send_combo(&v, platform);
                }
            });
        }
        None => send_combo.set_enabled(false),
    }
    window.add_action(&send_combo);

    // Placeholders: greyed-out items until the macro and manage dialogs exist.
    for name in ["keys-unavailable", "record-macro", "manage-keys"] {
        let action = gio::SimpleAction::new(name, None);
        action.set_enabled(false);
        window.add_action(&action);
    }

    viewer.rebuild_keys_menu();
}

/// The Send combination… dialog: captures one combination from the local keyboard and sends it, optionally saving
/// it to the profile. Captured keys never reach the remote machine.
fn open_send_combo(viewer: &Rc<Viewer>, platform: KeyPlatform) {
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
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    for b in [&cancel, &save, &send] {
        buttons.append(b);
    }
    let body = gtk::Box::new(gtk::Orientation::Vertical, 18);
    body.set_margin_top(12);
    body.set_margin_bottom(18);
    body.set_margin_start(18);
    body.set_margin_end(18);
    body.append(&shown);
    body.append(&buttons);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&body));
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
    {
        let dialog = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(d) = dialog.upgrade() {
                d.close();
            }
        });
    }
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
    let label = combo_label(&codes);
    let dialog = adw::AlertDialog::new(Some("Save combination"), None);
    dialog.add_responses(&[("cancel", "Cancel"), ("save", "Save")]);
    dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("save"));
    dialog.set_close_response("cancel");
    let name = adw::EntryRow::builder().title("Name").text(&label).activates_default(true).build();
    let group = adw::PreferencesGroup::new();
    group.add(&name);
    dialog.set_extra_child(Some(&group));
    if dialog.choose_future(Some(viewer.window().window())).await != "save" {
        return;
    }
    viewer.edit_profile(|p| add_shortcut(p, &name.text(), &codes));
    viewer.rebuild_keys_menu();
}

#[cfg(test)]
mod tests {
    use gtk::glib;
    use kvmd_client::hid::combo::{SavedShortcut, combo_events};
    use kvmd_client::hid::keyboard::KeyPlatform;

    use super::*;
    use crate::profiles::{BarPosition, ProfileStore};
    use crate::ui::input::route_key;
    use crate::ui::viewer::BarUse;

    // Linux hardware keycodes (evdev + 8).
    const CTRL: u32 = 29 + 8;
    const ESC: u32 = 1 + 8;
    const ALT: u32 = 56 + 8;
    const F2: u32 = 60 + 8;
    const KEY_A: u32 = 30 + 8;
    const LEFT_META: u32 = 125 + 8;

    const LINUX: KeyMapper = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: false };

    fn key(code: &'static str, pressed: bool) -> InputEvent {
        InputEvent::Key { code, pressed }
    }

    fn profile() -> Profile {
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
        }
    }

    fn section(menu: &gio::Menu, i: i32) -> gio::MenuModel {
        menu.item_link(i, gio::MENU_LINK_SECTION).expect("section")
    }

    fn attr(model: &gio::MenuModel, i: i32, name: &str) -> Option<glib::Variant> {
        model.item_attribute_value(i, name, None)
    }

    fn action(model: &gio::MenuModel, i: i32) -> Option<String> {
        attr(model, i, gio::MENU_ATTRIBUTE_ACTION).and_then(|v| v.get::<String>())
    }

    fn target(model: &gio::MenuModel, i: i32) -> Option<String> {
        attr(model, i, gio::MENU_ATTRIBUTE_TARGET).and_then(|v| v.get::<String>())
    }

    fn label(model: &gio::MenuModel, i: i32) -> Option<String> {
        attr(model, i, gio::MENU_ATTRIBUTE_LABEL).and_then(|v| v.get::<String>())
    }

    #[test]
    fn keys_target_round_trips() {
        let codes = ["ControlLeft", "AltLeft", "Delete"];
        let t = keys_target(&codes);
        assert_eq!(t, "ControlLeft+AltLeft+Delete");
        assert_eq!(parse_keys_target(&t), Some(codes.to_vec()));
        assert_eq!(parse_keys_target("PrintScreen"), Some(vec!["PrintScreen"]));
    }

    #[test]
    fn parse_rejects_unknown_codes() {
        assert_eq!(parse_keys_target("ControlLeft+Nope"), None);
        assert_eq!(parse_keys_target(""), None);
        assert_eq!(parse_keys_target("ControlLeft++Delete"), None);
    }

    #[test]
    fn ctrl_alt_del_target_parses_to_six_events() {
        let menu = keys_menu(&profile());
        let builtins = section(&menu, 0);
        assert_eq!(label(&builtins, 0).as_deref(), Some("Ctrl+Alt+Del"));
        assert_eq!(action(&builtins, 0).as_deref(), Some("win.send-keys"));
        let codes = parse_keys_target(&target(&builtins, 0).unwrap()).unwrap();
        assert_eq!(
            combo_events(&codes),
            vec![
                key("ControlLeft", true),
                key("AltLeft", true),
                key("Delete", true),
                key("Delete", false),
                key("AltLeft", false),
                key("ControlLeft", false),
            ]
        );
    }

    #[test]
    fn menu_lists_builtins_and_f_keys() {
        let menu = keys_menu(&profile());
        assert_eq!(menu.n_items(), 4);
        let builtins = section(&menu, 0);
        assert_eq!(builtins.n_items(), 7);
        for i in 0..6 {
            assert_eq!(action(&builtins, i).as_deref(), Some("win.send-keys"));
            assert!(parse_keys_target(&target(&builtins, i).unwrap()).is_some());
        }
        assert_eq!(label(&builtins, 6).as_deref(), Some("Ctrl+Alt+F1…F12"));
        let f_keys = builtins.item_link(6, gio::MENU_LINK_SUBMENU).expect("submenu");
        assert_eq!(f_keys.n_items(), 12);
        assert_eq!(label(&f_keys, 1).as_deref(), Some("Ctrl+Alt+F2"));
        assert_eq!(target(&f_keys, 11).as_deref(), Some("ControlLeft+AltLeft+F12"));
        assert_eq!(section(&menu, 1).n_items(), 0);
        assert_eq!(section(&menu, 2).n_items(), 0);
    }

    #[test]
    fn last_section_has_dialog_items() {
        let tools = section(&keys_menu(&profile()), 3);
        let items: Vec<_> =
            (0..tools.n_items()).map(|i| (label(&tools, i).unwrap(), action(&tools, i).unwrap())).collect();
        assert_eq!(
            items,
            vec![
                ("Send combination…".to_owned(), "win.send-combo".to_owned()),
                ("Record macro…".to_owned(), "win.record-macro".to_owned()),
                ("Manage…".to_owned(), "win.manage-keys".to_owned()),
            ]
        );
    }

    #[test]
    fn unresolved_shortcut_is_disabled() {
        let mut p = profile();
        p.shortcuts = vec![SavedShortcut { name: "Odd".into(), keys: vec!["ControlLeft".into(), "Bogus".into()] }];
        let saved = section(&keys_menu(&p), 1);
        assert_eq!(saved.n_items(), 1);
        assert_eq!(label(&saved, 0).as_deref(), Some("Odd"));
        assert_eq!(action(&saved, 0).as_deref(), Some("win.keys-unavailable"));
        assert_eq!(target(&saved, 0), None);
        assert_eq!(
            attr(&saved, 0, "tooltip").and_then(|v| v.get::<String>()).as_deref(),
            Some("Contains a key this version doesn't know")
        );
    }

    #[test]
    fn capture_records_presses_until_all_released() {
        let mut c = ComboCapture::default();
        assert_eq!(c.codes(), None);
        assert_eq!(c.label(), None);
        c.key(LINUX, CTRL, true);
        c.key(LINUX, ALT, true);
        c.key(LINUX, ALT, true); // auto-repeat
        c.key(LINUX, F2, true);
        assert_eq!(c.codes(), None, "not complete while keys are held");
        assert_eq!(c.label().as_deref(), Some("Ctrl + Alt + F2"));
        c.key(LINUX, F2, false);
        c.key(LINUX, CTRL, false);
        assert_eq!(c.codes(), None);
        c.key(LINUX, ALT, false);
        assert_eq!(c.codes(), Some(&["ControlLeft", "AltLeft", "F2"][..]));
        assert_eq!(c.label().as_deref(), Some("Ctrl + Alt + F2"));
        // A new press after a complete combination starts over.
        c.key(LINUX, KEY_A, true);
        assert_eq!(c.codes(), None);
        assert_eq!(c.label().as_deref(), Some("A"));
        c.key(LINUX, KEY_A, false);
        assert_eq!(c.codes(), Some(&["KeyA"][..]));
    }

    #[test]
    fn bare_esc_cancels_without_recording() {
        let mut session = PressedTracker::new();
        let mut c = ComboCapture::default();
        let (sent, _) = route_key(LINUX, &mut session, ESC, true, true, BarUse::default());
        assert!(sent.is_empty());
        assert_eq!(c.key(LINUX, ESC, true), CaptureOutcome::Cancel);
        assert_eq!(c.codes(), None);
        assert_eq!(c.label(), None);
        // Its release, if it arrives before the dialog is gone, records and sends nothing either.
        let (sent, _) = route_key(LINUX, &mut session, ESC, false, true, BarUse::default());
        assert!(sent.is_empty());
        assert_eq!(c.key(LINUX, ESC, false), CaptureOutcome::Continue);
        assert_eq!(c.codes(), None);
    }

    #[test]
    fn esc_with_another_key_held_is_captured() {
        let mut c = ComboCapture::default();
        for (keycode, pressed) in [(CTRL, true), (ESC, true), (ESC, false), (CTRL, false)] {
            assert_eq!(c.key(LINUX, keycode, pressed), CaptureOutcome::Continue);
        }
        assert_eq!(c.codes(), Some(&["ControlLeft", "Escape"][..]));
        assert_eq!(c.label().as_deref(), Some("Ctrl + Escape"));
    }

    #[test]
    fn capture_ignores_releases_of_keys_held_before_it_opened() {
        let mut c = ComboCapture::default();
        c.key(LINUX, CTRL, false);
        assert_eq!(c.label(), None);
        c.key(LINUX, KEY_A, true);
        c.key(LINUX, KEY_A, false);
        assert_eq!(c.codes(), Some(&["KeyA"][..]));
    }

    #[test]
    fn capture_stores_codes_after_the_mapper() {
        let swapped = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: true };
        let mut c = ComboCapture::default();
        c.key(swapped, LEFT_META, true);
        c.key(swapped, KEY_A, true);
        c.key(swapped, KEY_A, false);
        c.key(swapped, LEFT_META, false);
        assert_eq!(c.codes(), Some(&["ControlLeft", "KeyA"][..]));
    }

    #[test]
    fn capture_never_reaches_the_remote() {
        // The session's tracker holds Ctrl when the dialog opens.
        let mut session = PressedTracker::new();
        let (sent, _) = route_key(LINUX, &mut session, CTRL, true, false, BarUse::default());
        assert_eq!(sent, vec![key("ControlLeft", true)]);
        assert_eq!(release_before_capture(&mut session), vec![key("ControlLeft", false)]);
        // While the dialog is visible the window's controller forwards nothing; the dialog captures the keys.
        let mut c = ComboCapture::default();
        for (keycode, pressed) in [(CTRL, false), (ALT, true), (F2, true), (F2, false), (ALT, false)] {
            let (sent, prop) = route_key(LINUX, &mut session, keycode, pressed, true, BarUse::default());
            assert!(sent.is_empty(), "{keycode} {pressed} reached the remote");
            assert_eq!(prop, glib::Propagation::Proceed);
            c.key(LINUX, keycode, pressed);
        }
        assert_eq!(c.codes(), Some(&["AltLeft", "F2"][..]));
    }

    #[test]
    fn saved_shortcut_round_trips_and_appears_in_the_menu() {
        let d = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(d.path().join("profiles.toml"));
        let mut p = profile();
        add_shortcut(&mut p, "Console 2", &["ControlLeft", "AltLeft", "F2"]);
        add_shortcut(&mut p, "  ", &["MetaLeft", "KeyL"]);
        store.upsert(&p).unwrap();
        let loaded = store.get("work").unwrap().unwrap();
        assert_eq!(loaded, p);
        let saved = section(&keys_menu(&loaded), 1);
        assert_eq!(saved.n_items(), 2);
        assert_eq!(label(&saved, 0).as_deref(), Some("Console 2"));
        assert_eq!(action(&saved, 0).as_deref(), Some("win.send-keys"));
        assert_eq!(target(&saved, 0).as_deref(), Some("ControlLeft+AltLeft+F2"));
        // A blank name falls back to the label.
        assert_eq!(label(&saved, 1).as_deref(), Some("Super + L"));
        assert_eq!(target(&saved, 1).as_deref(), Some("MetaLeft+KeyL"));
    }
}
