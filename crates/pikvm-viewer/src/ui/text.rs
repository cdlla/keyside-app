//! The Text menu: Paste clipboard and Type text…. Both type the text on the remote machine through kvmd's own
//! typer (`/api/hid/print`), in the PiKVM's keyboard layout.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio};
use tracing::debug;

use crate::ui::keys::{close_on_click, dialog_view};
use crate::ui::viewer::Viewer;

/// Text longer than this many characters is confirmed before it is typed.
pub const CONFIRM_ABOVE: usize = 1024;

/// Whether `text` is long enough to confirm first: more than `CONFIRM_ABOVE` characters (not bytes).
pub fn needs_confirm(text: &str) -> bool {
    text.chars().count() > CONFIRM_ABOVE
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

/// The bar's Text menu.
pub fn text_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    menu.append(Some("Paste clipboard"), Some("win.paste-clipboard"));
    menu.append(Some("Type text…"), Some("win.type-text"));
    menu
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

    viewer.window().bar().set_text_menu(text_menu().upcast_ref());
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
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string();
            if let Some(d) = dialog.upgrade() {
                d.close();
            }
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
    fn text_menu_items() {
        let menu = text_menu();
        assert_eq!(menu.n_items(), 2);
        let action = |i| menu.item_attribute_value(i, "action", None).and_then(|v| v.get::<String>());
        let label = |i| menu.item_attribute_value(i, "label", None).and_then(|v| v.get::<String>());
        assert_eq!(label(0).as_deref(), Some("Paste clipboard"));
        assert_eq!(action(0).as_deref(), Some("win.paste-clipboard"));
        assert_eq!(label(1).as_deref(), Some("Type text…"));
        assert_eq!(action(1).as_deref(), Some("win.type-text"));
    }

    #[test]
    fn confirm_text_formats_thousands() {
        assert_eq!(confirm_text(5312), "Type 5,312 characters on the remote machine?");
        assert_eq!(confirm_text(1025), "Type 1,025 characters on the remote machine?");
        assert_eq!(confirm_text(999), "Type 999 characters on the remote machine?");
        assert_eq!(confirm_text(1_234_567), "Type 1,234,567 characters on the remote machine?");
    }
}
