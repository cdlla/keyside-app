//! The Text menu: Paste clipboard and Type text…. Both type the text on the remote machine through kvmd's own
//! typer (`/api/hid/print`), in the keyboard layout picked under Text → Keyboard layout (saved per profile), else
//! the PiKVM's default one.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use kvmd_client::proto::kvmd::Keymaps;
use tracing::debug;

use crate::ui::dialogs::{close_on_click, dialog_view};
use crate::ui::viewer::Viewer;

/// Text longer than this many characters is confirmed before it is typed.
pub const CONFIRM_ABOVE: usize = 1024;

/// Whether `text` is long enough to confirm first: more than `CONFIRM_ABOVE` characters (not bytes).
pub fn needs_confirm(text: &str) -> bool {
    text.chars().count() > CONFIRM_ABOVE
}

/// The most text typed at once, in bytes of UTF-8. Bounds the memory held and the upload (kvmd's web server
/// refuses request bodies over 1 MiB by default).
pub const MAX_TEXT_BYTES: usize = 256 * 1024;

/// The bar's notice for text over `MAX_TEXT_BYTES`.
pub const TOO_LONG: &str = "Text is too long to type";

/// Whether text of `bytes` bytes of UTF-8 is over the cap.
pub fn too_long(bytes: usize) -> bool {
    bytes > MAX_TEXT_BYTES
}

/// Whether text of `chars` characters is surely over the cap, before its bytes are known: a character is at least
/// one byte.
pub fn too_many_chars(chars: usize) -> bool {
    chars > MAX_TEXT_BYTES
}

/// The confirmation asked before typing `n` characters.
pub fn confirm_text(n: usize) -> String {
    format!("Type {} characters on the remote machine?", thousands(n))
}

/// `n` with a comma between each group of three digits.
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The window action whose string state is the picked keyboard layout (`""` = the PiKVM's default).
const KEYMAP_ACTION: &str = "paste-keymap";

/// The keymap Paste and Type text send to kvmd (`None` = no `keymap` param, the device default), from the
/// profile's `saved` one and the device's list `k`. A saved name is sent while the list is unknown or empty (kvmd's
/// listing failed) or holds it; a name missing from a non-empty list falls back to the device default, and the
/// profile keeps it.
pub fn print_keymap(saved: Option<&str>, k: Option<&Keymaps>) -> Option<String> {
    let saved = saved?;
    match k {
        Some(k) if !k.available.is_empty() && !k.available.iter().any(|n| n == saved) => None,
        _ => Some(saved.to_owned()),
    }
}

/// The Keyboard layout submenu's items, `(label, target)`: the PiKVM's default (target `""`), then each available
/// name as kvmd spells it.
pub fn layout_items(k: Option<&Keymaps>) -> Vec<(String, String)> {
    let default = match k {
        Some(k) => format!("PiKVM default ({})", k.default),
        None => "PiKVM default".to_owned(),
    };
    let names = k.into_iter().flat_map(|k| &k.available).map(|n| (n.clone(), n.clone()));
    std::iter::once((default, String::new())).chain(names).collect()
}

/// The bar's Text menu: Paste clipboard and Type text…, then a section with the Keyboard layout submenu `layouts`.
pub fn text_menu(layouts: &gio::Menu) -> gio::Menu {
    let menu = gio::Menu::new();
    menu.append(Some("Paste clipboard"), Some("win.paste-clipboard"));
    menu.append(Some("Type text…"), Some("win.type-text"));
    let section = gio::Menu::new();
    section.append_submenu(Some("Keyboard layout"), layouts);
    menu.append_section(None, &section);
    menu
}

/// Replaces `menu`'s items with radio items on `win.paste-keymap`, one per `(label, target)`.
fn fill_layouts(menu: &gio::Menu, items: &[(String, String)]) {
    menu.remove_all();
    for (label, target) in items {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some(&format!("win.{KEYMAP_ACTION}")), Some(&target.to_variant()));
        menu.append_item(&item);
    }
}

/// The radio state for `viewer`'s profile and device: the keymap typing sends, or `""` for the default.
fn keymap_state(viewer: &Viewer) -> String {
    print_keymap(viewer.profile().paste_keymap.as_deref(), viewer.device().keymaps.as_ref()).unwrap_or_default()
}

/// Installs the Text menu's window actions and the menu itself.
pub(crate) fn install(viewer: &Rc<Viewer>) {
    let window = viewer.window().window().clone();

    let paste = gio::SimpleAction::new("paste-clipboard", None);
    let weak = Rc::downgrade(viewer);
    paste.connect_activate(move |_, _| {
        let Some(v) = weak.upgrade() else { return };
        let clipboard = gdk::Display::clipboard(&WidgetExt::display(v.window().window()));
        gtk::glib::spawn_future_local(async move {
            let text = match clipboard.read_text_future().await {
                // Checked before it is copied or counted.
                Ok(Some(text)) if too_long(text.len()) => {
                    debug!("not pasting the clipboard: {} bytes is over the cap", text.len());
                    v.show_notice(TOO_LONG);
                    return;
                }
                Ok(Some(text)) => text.to_string(),
                Ok(None) => return,
                Err(e) => {
                    debug!("reading the clipboard: {e}");
                    return;
                }
            };
            if text.is_empty() {
                return;
            }
            debug!("pasting the clipboard ({} characters)", text.chars().count());
            confirm_and_type(&v, text).await;
        });
    });
    window.add_action(&paste);

    let type_text = gio::SimpleAction::new("type-text", None);
    let weak = Rc::downgrade(viewer);
    type_text.connect_activate(move |_, _| {
        if let Some(v) = weak.upgrade() {
            open_type_text(&v);
        }
    });
    window.add_action(&type_text);

    let keymap = gio::SimpleAction::new_stateful(
        KEYMAP_ACTION,
        Some(glib::VariantTy::STRING),
        &keymap_state(viewer).to_variant(),
    );
    let weak = Rc::downgrade(viewer);
    keymap.connect_activate(move |a, param| {
        let (Some(v), Some(s)) = (weak.upgrade(), param.and_then(|p| p.get::<String>())) else { return };
        debug!("keyboard layout for typing: {s:?}");
        a.set_state(&s.to_variant());
        v.edit_profile(|p| p.paste_keymap = (!s.is_empty()).then(|| s.to_owned()));
    });
    window.add_action(&keymap);

    let layouts = gio::Menu::new();
    let shown = RefCell::new(viewer.device().keymaps.clone());
    fill_layouts(&layouts, &layout_items(shown.borrow().as_ref()));
    viewer.window().bar().set_text_menu(text_menu(&layouts).upcast_ref());
    viewer.on_device_changed(move |v| {
        let device = v.device();
        if *shown.borrow() == device.keymaps {
            return;
        }
        *shown.borrow_mut() = device.keymaps.clone();
        drop(device);
        fill_layouts(&layouts, &layout_items(shown.borrow().as_ref()));
        keymap.set_state(&keymap_state(v).to_variant());
    });
}

/// Types `text` on the remote machine, asking first when it is long.
async fn confirm_and_type(viewer: &Rc<Viewer>, text: String) {
    if needs_confirm(&text) && !confirm(viewer, text.chars().count()).await {
        return;
    }
    viewer.type_text(text);
}

/// Asks whether to type `n` characters. Counts as a bar dialog while open.
async fn confirm(viewer: &Viewer, n: usize) -> bool {
    let dialog = adw::AlertDialog::new(Some(&confirm_text(n)), None);
    dialog.add_responses(&[("cancel", "Cancel"), ("type", "Type")]);
    dialog.set_response_appearance("type", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("type"));
    dialog.set_close_response("cancel");
    viewer.window().track_bar_dialog(&dialog);
    dialog.choose_future(Some(viewer.window().window())).await == "type"
}

/// The Type text… dialog: a multi-line text box and Type. Keys typed into it never reach the remote machine.
fn open_type_text(viewer: &Rc<Viewer>) {
    let view = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .accepts_tab(true)
        .top_margin(8)
        .bottom_margin(8)
        .left_margin(8)
        .right_margin(8)
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&view)
        .min_content_height(160)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .css_classes(["card"])
        .build();
    let type_button = gtk::Button::with_label("Type");
    type_button.add_css_class("suggested-action");
    type_button.set_sensitive(false);
    let cancel = gtk::Button::with_label("Cancel");
    let body = dialog_view(&[scrolled.upcast_ref()], &[&cancel, &type_button]);
    let dialog = adw::Dialog::builder().title("Type text").content_width(480).content_height(320).child(&body).build();

    {
        let type_button = type_button.clone();
        view.buffer().connect_changed(move |b| type_button.set_sensitive(b.char_count() > 0));
    }
    close_on_click(&cancel, &dialog);
    {
        let (weak, dialog, buffer) = (Rc::downgrade(viewer), dialog.downgrade(), view.buffer());
        type_button.connect_clicked(move |_| {
            let Some(v) = weak.upgrade() else { return };
            // Over the cap by its character count alone: not copied out at all.
            let chars = usize::try_from(buffer.char_count()).unwrap_or(0);
            let text = (!too_many_chars(chars))
                .then(|| buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string());
            if let Some(d) = dialog.upgrade() {
                d.close();
            }
            let Some(text) = text.filter(|t| !too_long(t.len())) else {
                debug!("not typing entered text: over the cap");
                v.show_notice(TOO_LONG);
                return;
            };
            if text.is_empty() {
                return;
            }
            debug!("typing entered text ({} characters)", text.chars().count());
            gtk::glib::spawn_future_local(async move { confirm_and_type(&v, text).await });
        });
    }
    viewer.window().track_bar_dialog(&dialog);
    dialog.present(Some(viewer.window().window()));
    view.grab_focus();
}

/// GTK widget checks, run on the main thread by the `gtk_widgets` test binary. Each panics on failure and assumes
/// GTK is already initialised. They only build menus: no clipboard, no input.
#[doc(hidden)]
pub mod widget_checks {
    use super::*;
    use crate::ui::bar::CommandBar;

    pub fn text_menu_layouts_fill() {
        let bar = CommandBar::new("work", &gio::Menu::new());
        let k = Keymaps { default: "en-us".into(), available: vec!["de".into(), "en-us".into(), "fr".into()] };
        let layouts = gio::Menu::new();
        // Filled twice: a refill replaces the items.
        fill_layouts(&layouts, &layout_items(None));
        fill_layouts(&layouts, &layout_items(Some(&k)));
        bar.set_text_menu(text_menu(&layouts).upcast_ref());
        assert!(bar.text.is_sensitive());
        let model = bar.text.menu_model().expect("the Text button has a menu");
        let section = model.item_link(2, "section").expect("item 2 is a section");
        let submenu = section.item_link(0, "submenu").expect("Keyboard layout is a submenu");
        assert_eq!(submenu.n_items(), 4);
        for (i, target) in ["", "de", "en-us", "fr"].into_iter().enumerate() {
            let i = i32::try_from(i).unwrap();
            let action = submenu.item_attribute_value(i, "action", None).and_then(|v| v.get::<String>());
            assert_eq!(action.as_deref(), Some("win.paste-keymap"));
            let t = submenu.item_attribute_value(i, "target", None).and_then(|v| v.get::<String>());
            assert_eq!(t.as_deref(), Some(target));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirm_threshold_counts_chars() {
        assert!(!needs_confirm(&"é".repeat(1024)));
        assert!(needs_confirm(&"é".repeat(1025)));
        assert!(!needs_confirm(""));
    }

    #[test]
    fn text_cap_counts_utf8_bytes() {
        assert_eq!(MAX_TEXT_BYTES, 256 * 1024);
        assert!(!too_long(0));
        assert!(!too_long("a".repeat(MAX_TEXT_BYTES).len()));
        assert!(too_long("a".repeat(MAX_TEXT_BYTES + 1).len()));
        // 2-byte characters: half as many fit.
        assert!(!too_long("é".repeat(MAX_TEXT_BYTES / 2).len()));
        assert!(too_long("é".repeat(MAX_TEXT_BYTES / 2 + 1).len()));
    }

    #[test]
    fn text_cap_by_char_count_never_rejects_text_that_fits() {
        // A buffer's character count is checked before its text is copied out: more characters than the cap
        // always means more bytes, and fewer characters may still be too many bytes (checked after the copy).
        assert!(!too_many_chars(MAX_TEXT_BYTES));
        assert!(too_many_chars(MAX_TEXT_BYTES + 1));
        let s = "€".repeat(MAX_TEXT_BYTES / 3 + 1);
        assert!(!too_many_chars(s.chars().count()) && too_long(s.len()));
    }

    fn k() -> Keymaps {
        Keymaps { default: "en-us".into(), available: vec!["de".into(), "en-us".into(), "fr".into()] }
    }

    #[test]
    fn print_keymap_rules() {
        let k = k();
        assert_eq!(print_keymap(None, Some(&k)), None);
        assert_eq!(print_keymap(Some("de"), Some(&k)).as_deref(), Some("de"));
        assert_eq!(print_keymap(Some("ru"), Some(&k)), None);
        assert_eq!(print_keymap(Some("ru"), None).as_deref(), Some("ru"));
        let empty = Keymaps { default: "en-us".into(), available: vec![] };
        assert_eq!(print_keymap(Some("ru"), Some(&empty)).as_deref(), Some("ru"));
    }

    #[test]
    fn layout_items_lists_default_then_names() {
        let pair = |l: &str, t: &str| (l.to_owned(), t.to_owned());
        assert_eq!(
            layout_items(Some(&k())),
            vec![pair("PiKVM default (en-us)", ""), pair("de", "de"), pair("en-us", "en-us"), pair("fr", "fr")]
        );
        assert_eq!(layout_items(None), vec![pair("PiKVM default", "")]);
    }

    #[test]
    fn text_menu_items() {
        let menu = text_menu(&gio::Menu::new());
        assert_eq!(menu.n_items(), 3);
        let action = |i| menu.item_attribute_value(i, "action", None).and_then(|v| v.get::<String>());
        let label = |i| menu.item_attribute_value(i, "label", None).and_then(|v| v.get::<String>());
        assert_eq!(label(0).as_deref(), Some("Paste clipboard"));
        assert_eq!(action(0).as_deref(), Some("win.paste-clipboard"));
        assert_eq!(label(1).as_deref(), Some("Type text…"));
        assert_eq!(action(1).as_deref(), Some("win.type-text"));
        let section = menu.item_link(2, "section").expect("item 2 is a section");
        let section_label = section.item_attribute_value(0, "label", None).and_then(|v| v.get::<String>());
        assert_eq!(section_label.as_deref(), Some("Keyboard layout"));
        assert!(section.item_link(0, "submenu").is_some());
    }

    #[test]
    fn confirm_text_formats_thousands() {
        assert_eq!(confirm_text(5312), "Type 5,312 characters on the remote machine?");
        assert_eq!(confirm_text(1025), "Type 1,025 characters on the remote machine?");
        assert_eq!(confirm_text(999), "Type 999 characters on the remote machine?");
        assert_eq!(confirm_text(1_234_567), "Type 1,234,567 characters on the remote machine?");
    }
}
