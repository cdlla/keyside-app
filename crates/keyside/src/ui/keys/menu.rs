//! The Keys menu model.

use adw::prelude::*;
use gtk::gio;
use kvmd_client::hid::combo::{BUILTIN_SHORTCUTS, MACRO_MAX_EVENTS, ctrl_alt_f, resolve_code};

use super::playback::playable_schedule;
use crate::profiles::Profile;

/// Tooltip on a saved shortcut that names a key code this build doesn't know.
const UNAVAILABLE_TOOLTIP: &str = "Contains a key this version doesn't know";
/// Tooltip on a saved macro with more steps than a recording may hold.
const TOO_LONG_TOOLTIP: &str = "Too many events to play";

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

/// The Keys menu for `profile`, in four sections: built-ins, saved shortcuts, saved macros, and tools. Saved
/// entries that can't be sent (an unknown key, or a macro over the event limit) are shown disabled.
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
    for (i, saved) in profile.macros.iter().enumerate() {
        let item = match (playable_schedule(saved), u32::try_from(i)) {
            (Some(_), Ok(index)) => {
                let item = gio::MenuItem::new(Some(&saved.name), None);
                item.set_action_and_target_value(Some("win.play-macro"), Some(&index.to_variant()));
                item
            }
            _ => {
                let item = gio::MenuItem::new(Some(&saved.name), Some("win.keys-unavailable"));
                let tip = if saved.steps.len() > MACRO_MAX_EVENTS { TOO_LONG_TOOLTIP } else { UNAVAILABLE_TOOLTIP };
                item.set_attribute_value("tooltip", Some(&tip.to_variant()));
                item
            }
        };
        macros.append_item(&item);
    }

    let tools = gio::Menu::new();
    tools.append(Some("On-screen keyboard"), Some("win.keyboard"));
    tools.append(Some("Send combination…"), Some("win.send-combo"));
    tools.append(Some("Record macro…"), Some("win.record-macro"));
    tools.append(Some("Manage…"), Some("win.manage-keys"));

    let menu = gio::Menu::new();
    for section in [&builtins, &saved, &macros, &tools] {
        menu.append_section(None, section);
    }
    menu
}

#[cfg(test)]
mod tests {

    use gtk::glib;
    use kvmd_client::hid::combo::{MacroStep, SavedShortcut, combo_events};

    use super::super::capture::RecordState;
    use super::super::saved::{add_macro, add_shortcut};
    use super::super::test_support::*;
    use super::*;
    use crate::profiles::ProfileStore;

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
    fn last_section_has_tools() {
        let tools = section(&keys_menu(&profile()), 3);
        let items: Vec<_> =
            (0..tools.n_items()).map(|i| (label(&tools, i).unwrap(), action(&tools, i).unwrap())).collect();
        assert_eq!(
            items,
            vec![
                ("On-screen keyboard".to_owned(), "win.keyboard".to_owned()),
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

    #[test]
    fn recorded_abc_saves_round_trips_and_is_listed() {
        let (c, _) = record(LINUX, &typed_abc());
        assert_eq!(c.len(), 6);
        assert_eq!(c.state(), RecordState::Recording);
        let mut p = profile();
        add_macro(&mut p, "abc", c);
        let (blank, _) = record(LINUX, &[(KEY_A, true), (KEY_A, false)]);
        add_macro(&mut p, "  ", blank);

        let d = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(d.path().join("profiles.toml"));
        store.upsert(&p).unwrap();
        let loaded = store.get("work").unwrap().unwrap();
        assert_eq!(loaded, p);
        let m = &loaded.macros[0];
        let events: Vec<_> = m.schedule().unwrap().into_iter().map(|(_, ev)| ev).collect();
        assert_eq!(
            events,
            vec![
                key("KeyA", true),
                key("KeyA", false),
                key("KeyB", true),
                key("KeyB", false),
                key("KeyC", true),
                key("KeyC", false),
            ]
        );
        assert!(m.steps.iter().all(|s| s.delay_ms == 100));
        assert_eq!(loaded.macros[1].name, "Macro 2");

        let macros = section(&keys_menu(&loaded), 2);
        assert_eq!(macros.n_items(), 2);
        assert_eq!(label(&macros, 0).as_deref(), Some("abc"));
        assert_eq!(action(&macros, 0).as_deref(), Some("win.play-macro"));
        assert_eq!(attr(&macros, 0, gio::MENU_ATTRIBUTE_TARGET).and_then(|v| v.get::<u32>()), Some(0));
        assert_eq!(attr(&macros, 1, gio::MENU_ATTRIBUTE_TARGET).and_then(|v| v.get::<u32>()), Some(1));
    }

    #[test]
    fn unplayable_macros_are_disabled() {
        let mut p = profile();
        let mut long = saved("Long", &[]);
        long.steps = (0..=MACRO_MAX_EVENTS)
            .map(|i| MacroStep { code: "KeyA".into(), pressed: i % 2 == 0, delay_ms: 30 })
            .collect();
        p.macros = vec![saved("Odd", &[("Bogus", true)]), long, saved("Empty", &[])];
        assert!(playable_schedule(&p.macros[1]).is_none());
        assert!(p.macros[1].schedule().is_some(), "only the limit makes it unplayable");
        let macros = section(&keys_menu(&p), 2);
        assert_eq!(macros.n_items(), 3);
        for i in 0..3 {
            assert_eq!(action(&macros, i).as_deref(), Some("win.keys-unavailable"));
            assert_eq!(target(&macros, i), None);
        }
        let tip = |i| attr(&macros, i, "tooltip").and_then(|v| v.get::<String>());
        assert_eq!(tip(0).as_deref(), Some(UNAVAILABLE_TOOLTIP));
        assert_eq!(tip(1).as_deref(), Some("Too many events to play"));
    }
}
