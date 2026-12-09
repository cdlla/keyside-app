//! The Manage… dialog.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::ask_name;
use super::saved::{SavedKind, delete_saved, rename_saved};
use crate::ui::viewer::Viewer;

/// The Manage… dialog's two lists.
struct ManageLists {
    shortcuts: gtk::ListBox,
    macros: gtk::ListBox,
}

/// The Manage… dialog: the saved combinations and macros, each with Rename and Delete.
pub(super) fn open_manage(viewer: &Rc<Viewer>) {
    let page = adw::PreferencesPage::new();
    let list = |title: &str| {
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        let none = gtk::Label::new(Some("None saved"));
        none.add_css_class("dim-label");
        none.set_margin_top(12);
        none.set_margin_bottom(12);
        list.set_placeholder(Some(&none));
        let group = adw::PreferencesGroup::builder().title(title).build();
        group.add(&list);
        page.add(&group);
        list
    };
    let lists = Rc::new(ManageLists { shortcuts: list("Combinations"), macros: list("Macros") });
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&page));
    let dialog =
        adw::Dialog::builder().title("Manage keys").content_width(420).content_height(480).child(&view).build();
    fill_manage(viewer, &lists);
    // The lists' one strong owner, for as long as the dialog is open: the rows' handlers hold them weakly (the rows
    // belong to the lists), so they are refilled after every edit and freed when the dialog closes.
    let owner = RefCell::new(Some(lists));
    dialog.connect_closed(move |_| drop(owner.take()));
    viewer.window().track_bar_dialog(&dialog);
    dialog.present(Some(viewer.window().window()));
}

/// Fills the Manage… lists from the profile.
fn fill_manage(viewer: &Rc<Viewer>, lists: &Rc<ManageLists>) {
    let profile = viewer.profile();
    let shortcuts = profile.shortcuts.iter().map(|s| s.name.as_str());
    let macros = profile.macros.iter().map(|m| m.name.as_str());
    for (kind, list, names) in [
        (SavedKind::Shortcut, &lists.shortcuts, shortcuts.collect::<Vec<_>>()),
        (SavedKind::Macro, &lists.macros, macros.collect()),
    ] {
        list.remove_all();
        for (index, name) in names.into_iter().enumerate() {
            list.append(&manage_row(viewer, lists, kind, index, name));
        }
    }
}

fn manage_row(
    viewer: &Rc<Viewer>,
    lists: &Rc<ManageLists>,
    kind: SavedKind,
    index: usize,
    name: &str,
) -> adw::ActionRow {
    // Names are user text, not markup.
    let row = adw::ActionRow::builder().title(name).use_markup(false).build();
    let rename = gtk::Button::builder().label("Rename").valign(gtk::Align::Center).css_classes(["flat"]).build();
    let delete = gtk::Button::builder()
        .label("Delete")
        .valign(gtk::Align::Center)
        .css_classes(["flat", "destructive-action"])
        .build();
    row.add_suffix(&rename);
    row.add_suffix(&delete);
    {
        let (weak, lists, name) = (Rc::downgrade(viewer), Rc::downgrade(lists), name.to_owned());
        rename.connect_clicked(move |_| {
            let Some(v) = weak.upgrade() else { return };
            let (lists, current) = (lists.clone(), name.clone());
            // The lists are held weakly: the rows they own hold these handlers, so a strong reference would keep the
            // closed dialog's lists alive.
            glib::spawn_future_local(async move {
                let Some(new) = ask_name(&v, "Rename", &current, "Rename").await else { return };
                v.edit_profile(|p| rename_saved(p, kind, index, &current, &new));
                v.rebuild_keys_menu();
                if let Some(lists) = lists.upgrade() {
                    fill_manage(&v, &lists);
                }
            });
        });
    }
    {
        let (weak, lists, name) = (Rc::downgrade(viewer), Rc::downgrade(lists), name.to_owned());
        delete.connect_clicked(move |_| {
            let Some(v) = weak.upgrade() else { return };
            v.edit_profile(|p| delete_saved(p, kind, index, &name));
            v.rebuild_keys_menu();
            if let Some(lists) = lists.upgrade() {
                fill_manage(&v, &lists);
            }
        });
    }
    row
}
