//! The Drive menu and the Mass storage dialog (spec section 5.5): the drive's status, connecting and disconnecting
//! it, choosing its image and mode, the images on the PiKVM, and uploading one.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gio, glib};
use kvmd_client::device::{DeviceCall, MsdParams};
use kvmd_client::proto::device::{MsdImage, MsdState};
use tracing::{debug, warn};

use crate::ui::device::{
    DISCONNECT_TO_CHANGE, MsdControls, OTHER_UPLOAD, can_remove, drive_status, msd_controls, needs_disconnect_confirm,
    upload_check, upload_progress_text,
};
use crate::ui::settings::Choice;
use crate::ui::viewer::{Viewer, report};

/// The menu model's name for the place of the status line.
const STATUS_CHILD: &str = "msd-status";

/// The Mode row's options, in order: CD-ROM is index 0.
const MODES: [&str; 2] = ["CD-ROM", "Flash"];

/// The Drive menu: the status line (a custom child), Connect and Disconnect…, then Mass storage… and Reset drive….
pub fn drive_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    let status = gio::Menu::new();
    let item = gio::MenuItem::new(None, None);
    item.set_attribute_value("custom", Some(&STATUS_CHILD.to_variant()));
    status.append_item(&item);
    menu.append_section(None, &status);
    let connection = gio::Menu::new();
    connection.append(Some("Connect to remote machine"), Some("win.msd-connect"));
    connection.append(Some("Disconnect from remote machine…"), Some("win.msd-disconnect"));
    menu.append_section(None, &connection);
    let storage = gio::Menu::new();
    storage.append(Some("Mass storage…"), Some("win.mass-storage"));
    storage.append(Some("Reset drive…"), Some("win.msd-reset"));
    menu.append_section(None, &storage);
    menu
}

/// The Image row's options as (value, label): "None" (ejects), then the complete images by name.
pub fn image_choices(m: &MsdState) -> Vec<(String, String)> {
    let mut out = vec![(String::new(), "None".to_owned())];
    if let Some(s) = &m.storage {
        // A BTreeMap iterates in name order.
        out.extend(s.images.iter().filter(|(_, i)| i.complete).map(|(name, _)| (name.clone(), name.clone())));
    }
    out
}

/// The question asked before removing the image `name`: heading, body and the accept button.
pub fn remove_copy(name: &str) -> (String, &'static str, &'static str) {
    (format!("Remove {name} from the PiKVM?"), "The image file is deleted from the PiKVM's storage.", "Remove")
}

/// An image row's subtitle: its size, and whether it is incomplete.
pub fn image_subtitle(img: &MsdImage) -> String {
    let size = glib::format_size(img.size);
    if img.complete { size.to_string() } else { format!("{size} · incomplete") }
}

/// The Images group's description, "<free> free of <size>", from the root partition.
pub fn storage_description(m: &MsdState) -> Option<String> {
    let root = m.storage.as_ref()?.parts.get("")?;
    Some(format!("{} free of {}", glib::format_size(root.free), glib::format_size(root.size)))
}

/// The disconnect question, asked only for a connected read-write flash drive.
const DISCONNECT_COPY: (&str, &str, &str) =
    ("Disconnect the drive?", "The remote machine may lose data it hasn't written yet.", "Disconnect");

/// The reset question: heading, body and the accept button.
const RESET_COPY: (&str, &str, &str) = (
    "Reset the drive?",
    "The image is ejected and the drive is disconnected from the remote machine, which may lose data it hasn't written yet.",
    "Reset",
);

/// The MSD state as last reported (default when absent) and whether `/api/ws` is up.
fn msd(v: &Viewer) -> (MsdState, bool) {
    let d = v.device();
    (d.msd.clone().unwrap_or_default(), d.online)
}

/// What can be done with the drive now.
fn controls(v: &Viewer) -> MsdControls {
    let (m, online) = msd(v);
    msd_controls(&m, online, v.uploading())
}

/// Sends `call`; a failure shows as a bar notice and re-shows the open dialog (no event follows a refused call).
fn send(v: &Rc<Viewer>, call: DeviceCall) {
    let failed = report(call.describe());
    v.device_call(call, move |v, result| {
        if result.is_err() {
            let dialog = v.drive_dialog.borrow().upgrade();
            if let Some(d) = dialog {
                d.refresh(v);
            }
        }
        failed(v, result);
    });
}

/// Connects the drive, if it can be now.
fn connect_drive(v: &Rc<Viewer>) {
    if controls(v).can_connect {
        send(v, DeviceCall::MsdSetConnected(true));
    }
}

/// Disconnects the drive, asking first for a read-write flash drive. Checked again after the question: the state
/// may have changed while it was open.
fn disconnect_drive(v: &Rc<Viewer>) {
    if !controls(v).can_disconnect {
        return;
    }
    if !needs_disconnect_confirm(&msd(v).0) {
        send(v, DeviceCall::MsdSetConnected(false));
        return;
    }
    let v = v.clone();
    glib::spawn_future_local(async move {
        let (heading, body, accept) = DISCONNECT_COPY;
        if !confirm(&v, heading, body, accept).await {
            return;
        }
        if controls(&v).can_disconnect {
            send(&v, DeviceCall::MsdSetConnected(false));
        } else {
            debug!("disconnect no longer possible after the confirmation");
        }
    });
}

/// Resets the drive once confirmed. Checked again after the question: the state may have changed while it was open.
fn reset_drive(v: &Rc<Viewer>) {
    if !controls(v).can_reset {
        return;
    }
    let v = v.clone();
    glib::spawn_future_local(async move {
        let (heading, body, accept) = RESET_COPY;
        if !confirm(&v, heading, body, accept).await {
            return;
        }
        if controls(&v).can_reset {
            send(&v, DeviceCall::MsdReset);
        } else {
            debug!("reset no longer possible after the confirmation");
        }
    });
}

/// Whether the image `name` can be removed now, `/api/ws` being up.
fn removable_now(v: &Viewer, name: &str) -> bool {
    let (m, online) = msd(v);
    online && can_remove(&m, name)
}

/// Removes the image `name` once confirmed.
fn remove(v: &Rc<Viewer>, name: String) {
    if !removable_now(v, &name) {
        return;
    }
    let v = v.clone();
    glib::spawn_future_local(async move {
        let (heading, body, accept) = remove_copy(&name);
        if !confirm(&v, &heading, body, accept).await {
            return;
        }
        if removable_now(&v, &name) {
            send(&v, DeviceCall::MsdRemove(name));
        } else {
            debug!("{name} no longer removable after the confirmation");
        }
    });
}

/// The upload file dialog's filters: disk images (any case of `.iso` and `.img`), then all files.
fn upload_filters() -> (gio::ListStore, gtk::FileFilter) {
    let images = gtk::FileFilter::new();
    images.set_name(Some("Disk images"));
    images.add_pattern("*.[iI][sS][oO]");
    images.add_pattern("*.[iI][mM][gG]");
    let all = gtk::FileFilter::new();
    all.set_name(Some("All files"));
    all.add_pattern("*");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&images);
    filters.append(&all);
    (filters, images)
}

/// Asks for a local image file, checks it against the device state (a problem shows as a notice and nothing is
/// sent), then uploads it. Only the file's size is read here; kvmd-client streams its contents.
fn choose_upload(viewer: &Rc<Viewer>) {
    if !controls(viewer).can_upload {
        return;
    }
    let (filters, images) = upload_filters();
    let dialog = gtk::FileDialog::builder()
        .title("Upload image")
        .accept_label("Upload")
        .filters(&filters)
        .default_filter(&images)
        .build();
    let window = viewer.window().window().clone();
    let viewer = viewer.clone();
    glib::spawn_future_local(async move {
        let file = match dialog.open_future(Some(&window)).await {
            Ok(file) => file,
            Err(e) if e.matches(gtk::DialogError::Dismissed) || e.matches(gtk::DialogError::Cancelled) => {
                debug!("upload dialog dismissed");
                return;
            }
            Err(e) => {
                warn!("upload dialog: {e}");
                viewer.show_notice(&format!("Couldn't choose the image: {e}"));
                return;
            }
        };
        let Some(path) = file.path() else {
            viewer.show_notice("Couldn't upload the image: not a local file");
            return;
        };
        let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let size = match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) => {
                viewer.show_notice(&format!("Couldn't upload {file_name}: not a file"));
                return;
            }
            Err(e) => {
                viewer.show_notice(&format!("Couldn't upload {file_name}: {e}"));
                return;
            }
        };
        // Checked against the state now: it may have changed while the file dialog was open.
        let checked = {
            let (m, online) = msd(&viewer);
            upload_check(&m, online, viewer.uploading(), &file_name, size)
        };
        match checked {
            Ok(name) => viewer.start_upload(path, name, size),
            Err(problem) => {
                debug!("not uploading {file_name}: {problem:?}");
                viewer.show_notice(&problem.message());
            }
        }
    });
}

/// Asks a destructive question; true when accepted. Cancel is the default. Counts as a bar dialog while open.
async fn confirm(viewer: &Viewer, heading: &str, body: &str, accept: &str) -> bool {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    dialog.add_responses(&[("cancel", "Cancel"), ("accept", accept)]);
    dialog.set_response_appearance("accept", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    viewer.window().track_bar_dialog(&dialog);
    dialog.choose_future(Some(viewer.window().window())).await == "accept"
}

/// The Drive menu's live part.
struct DriveMenu {
    status: gtk::Label,
    connect: gio::SimpleAction,
    disconnect: gio::SimpleAction,
    reset: gio::SimpleAction,
}

impl DriveMenu {
    fn refresh(&self, v: &Viewer) {
        let (m, online) = msd(v);
        self.status.set_text(&drive_status(&m));
        let c = msd_controls(&m, online, v.uploading());
        self.connect.set_enabled(c.can_connect);
        self.disconnect.set_enabled(c.can_disconnect);
        self.reset.set_enabled(c.can_reset);
    }
}

/// A window action that runs `f` with the viewer.
fn add_action(viewer: &Rc<Viewer>, name: &str, f: impl Fn(&Rc<Viewer>) + 'static) -> gio::SimpleAction {
    let action = gio::SimpleAction::new(name, None);
    let weak = Rc::downgrade(viewer);
    action.connect_activate(move |_, _| {
        if let Some(v) = weak.upgrade() {
            f(&v);
        }
    });
    viewer.window().window().add_action(&action);
    action
}

/// Installs the Drive menu: its window actions, the menu and its status line, kept up to date with the device state.
pub(crate) fn install(viewer: &Rc<Viewer>) {
    let bar = viewer.window().bar();
    bar.set_drive_menu(drive_menu().upcast_ref());
    let status = gtk::Label::builder()
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .max_width_chars(40)
        .css_classes(["dim-label"])
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(12)
        .margin_end(12)
        .build();
    match bar.drive_popover() {
        Some(popover) if popover.add_child(&status, STATUS_CHILD) => {}
        _ => warn!("the Drive menu has no place for its status line"),
    }
    let menu = DriveMenu {
        status,
        connect: add_action(viewer, "msd-connect", connect_drive),
        disconnect: add_action(viewer, "msd-disconnect", disconnect_drive),
        reset: add_action(viewer, "msd-reset", reset_drive),
    };
    add_action(viewer, "mass-storage", open);
    menu.refresh(viewer);
    viewer.on_device_changed(move |v| menu.refresh(v));
}

/// The open Mass storage dialog's rows. Owned by the dialog's `closed` handler, so it lives exactly as long as the
/// dialog is open; the viewer and the row handlers only hold weak references. It keeps no per-session state (every
/// refresh shows the device state afresh, and the upload is the viewer's), so answers from an older session need no
/// epoch.
pub(crate) struct DriveDialog {
    viewer: Weak<Viewer>,
    drive_group: adw::PreferencesGroup,
    image: Choice,
    mode: adw::ComboRow,
    rw: adw::SwitchRow,
    connect: gtk::Button,
    images_group: adw::PreferencesGroup,
    /// The images the rows show, so they are only rebuilt when the images change.
    shown_images: RefCell<Option<BTreeMap<String, MsdImage>>>,
    /// The image rows (or the "No images yet" row), and each removable image's Remove button.
    image_rows: RefCell<Vec<adw::ActionRow>>,
    remove_buttons: RefCell<Vec<(String, gtk::Button)>>,
    /// The Upload group: says when another client is uploading.
    upload_group: adw::PreferencesGroup,
    upload: gtk::Button,
    /// This app's upload: its progress and Cancel, shown while it runs.
    progress_box: gtk::Box,
    progress: gtk::ProgressBar,
    /// Set while rows are updated from the device state, so the changes aren't taken as the user's.
    updating: Cell<bool>,
}

impl DriveDialog {
    /// Shows the device state.
    pub(crate) fn refresh(&self, v: &Viewer) {
        let (m, online) = msd(v);
        let c = msd_controls(&m, online, v.uploading());
        let drive = m.drive.clone().unwrap_or_default();
        self.updating.set(true);

        let selected = drive.image.as_ref().map_or("", |i| i.name.as_str());
        self.image.show(&image_choices(&m), selected);
        self.image.row.set_sensitive(c.can_select);

        // An image too large for a CD-ROM shows as Flash, whatever the drive says.
        let too_large = drive.image.as_ref().is_some_and(|i| !i.cdromable);
        let cdrom = drive.cdrom && !too_large;
        self.mode.set_selected(if cdrom { 0 } else { 1 });
        self.mode.set_subtitle(if too_large { "Too large for CD-ROM mode" } else { "" });
        self.mode.set_sensitive(c.can_select && c.cdrom_allowed);

        self.rw.set_visible(!cdrom);
        self.rw.set_active(drive.rw);
        self.rw.set_sensitive(c.can_select && c.rw_allowed);

        if drive.connected {
            self.connect.set_label("Disconnect");
            self.connect.set_css_classes(&["pill", "destructive-action"]);
            self.connect.set_sensitive(c.can_disconnect);
        } else {
            self.connect.set_label("Connect");
            self.connect.set_css_classes(&["pill", "suggested-action"]);
            self.connect.set_sensitive(c.can_connect);
        }
        self.drive_group.set_description(c.busy_reason.filter(|r| *r == DISCONNECT_TO_CHANGE));
        self.upload_group.set_description(c.busy_reason.filter(|r| *r == OTHER_UPLOAD));
        self.upload.set_sensitive(c.can_upload);
        self.show_upload(v);

        self.images_group.set_description(storage_description(&m).as_deref());
        let images = m.storage.as_ref().map(|s| s.images.clone()).unwrap_or_default();
        if self.shown_images.borrow().as_ref() != Some(&images) {
            self.show_images(&images);
            *self.shown_images.borrow_mut() = Some(images);
        }
        for (name, button) in self.remove_buttons.borrow().iter() {
            button.set_sensitive(online && can_remove(&m, name));
        }
        self.updating.set(false);
    }

    /// Shows this app's upload: its progress and Cancel while it runs, nothing otherwise.
    pub(crate) fn show_upload(&self, v: &Viewer) {
        match v.upload_state() {
            Some((name, sent, total)) => {
                self.progress.set_text(Some(&upload_progress_text(&name, sent, total)));
                self.progress.set_fraction(if total == 0 { 0.0 } else { (sent as f64 / total as f64).min(1.0) });
                self.progress_box.set_visible(true);
            }
            None => self.progress_box.set_visible(false),
        }
    }

    /// Replaces the image rows.
    fn show_images(&self, images: &BTreeMap<String, MsdImage>) {
        for row in self.image_rows.borrow_mut().drain(..) {
            self.images_group.remove(&row);
        }
        self.remove_buttons.borrow_mut().clear();
        if images.is_empty() {
            let row = adw::ActionRow::builder().title("No images yet").build();
            self.images_group.add(&row);
            self.image_rows.borrow_mut().push(row);
            return;
        }
        for (name, img) in images {
            let row = adw::ActionRow::builder().title(name).use_markup(false).subtitle(image_subtitle(img)).build();
            if img.removable {
                let button = gtk::Button::builder()
                    .icon_name(crate::ui::icons::TRASH)
                    .tooltip_text("Remove…")
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                let (viewer, image) = (self.viewer.clone(), name.clone());
                button.connect_clicked(move |_| {
                    if let Some(v) = viewer.upgrade() {
                        remove(&v, image.clone());
                    }
                });
                row.add_suffix(&button);
                self.remove_buttons.borrow_mut().push((name.clone(), button));
            }
            self.images_group.add(&row);
            self.image_rows.borrow_mut().push(row);
        }
    }

    /// Sends a change of the drive's parameters made in a row.
    fn set_params(&self, params: MsdParams) {
        if self.updating.get() {
            return;
        }
        if let Some(v) = self.viewer.upgrade() {
            send(&v, DeviceCall::MsdSetParams(params));
        }
    }
}

/// Opens Drive → Mass storage…, unless it is open already.
pub(crate) fn open(viewer: &Rc<Viewer>) {
    if viewer.drive_dialog.borrow().upgrade().is_some() {
        return;
    }
    let page = adw::PreferencesPage::new();

    let drive_group = adw::PreferencesGroup::builder().title("Drive").build();
    let image = Choice::new("Image");
    let mode = adw::ComboRow::builder().title("Mode").model(&gtk::StringList::new(&MODES)).build();
    let rw = adw::SwitchRow::builder().title("Read-write").build();
    let connect = gtk::Button::builder().label("Connect").halign(gtk::Align::Center).margin_top(12).build();
    drive_group.add(&image.row);
    drive_group.add(&mode);
    drive_group.add(&rw);
    drive_group.add(&connect);

    let images_group = adw::PreferencesGroup::builder().title("Images on the PiKVM").build();

    let upload_group = adw::PreferencesGroup::builder().title("Upload").build();
    let upload = gtk::Button::builder().label("Upload image…").halign(gtk::Align::Center).sensitive(false).build();
    upload_group.add(&upload);
    let progress = gtk::ProgressBar::builder().show_text(true).hexpand(true).valign(gtk::Align::Center).build();
    progress.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    let cancel = gtk::Button::builder().label("Cancel").build();
    let progress_box =
        gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(12).margin_top(12).visible(false).build();
    progress_box.append(&progress);
    progress_box.append(&cancel);
    upload_group.add(&progress_box);

    page.add(&drive_group);
    page.add(&images_group);
    page.add(&upload_group);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    let dialog =
        adw::Dialog::builder().title("Mass storage").content_width(560).content_height(600).child(&toolbar).build();

    let this = Rc::new(DriveDialog {
        viewer: Rc::downgrade(viewer),
        drive_group,
        image,
        mode,
        rw,
        connect,
        images_group,
        shown_images: RefCell::new(None),
        image_rows: RefCell::default(),
        remove_buttons: RefCell::default(),
        upload_group,
        upload,
        progress_box,
        progress,
        updating: Cell::new(false),
    });

    let weak = Rc::downgrade(&this);
    this.image.row.connect_selected_notify(move |_| {
        let Some(this) = weak.upgrade() else { return };
        if let Some(image) = this.image.selected_value() {
            this.set_params(MsdParams { image: Some(image), ..MsdParams::default() });
        }
    });
    let weak = Rc::downgrade(&this);
    this.mode.connect_selected_notify(move |row| {
        let Some(this) = weak.upgrade() else { return };
        if row.selected() != gtk::INVALID_LIST_POSITION {
            this.set_params(MsdParams { cdrom: Some(row.selected() == 0), ..MsdParams::default() });
        }
    });
    let weak = Rc::downgrade(&this);
    this.rw.connect_active_notify(move |row| {
        if let Some(this) = weak.upgrade() {
            this.set_params(MsdParams { rw: Some(row.is_active()), ..MsdParams::default() });
        }
    });
    let weak = Rc::downgrade(viewer);
    this.connect.connect_clicked(move |_| {
        let Some(v) = weak.upgrade() else { return };
        if controls(&v).can_disconnect { disconnect_drive(&v) } else { connect_drive(&v) }
    });

    let weak = Rc::downgrade(viewer);
    this.upload.connect_clicked(move |_| {
        if let Some(v) = weak.upgrade() {
            choose_upload(&v);
        }
    });
    let weak = Rc::downgrade(viewer);
    cancel.connect_clicked(move |_| {
        if let Some(v) = weak.upgrade() {
            v.cancel_upload();
        }
    });

    *viewer.drive_dialog.borrow_mut() = Rc::downgrade(&this);
    this.refresh(viewer);
    // The only strong reference: dropped once the dialog has closed.
    let owner = RefCell::new(Some(this));
    dialog.connect_closed(move |_| {
        owner.borrow_mut().take();
    });
    viewer.window().track_bar_dialog(&dialog);
    dialog.present(Some(viewer.window().window()));
}

#[cfg(test)]
mod tests {
    use kvmd_client::proto::device::{MsdPart, MsdStorage};

    use super::*;

    fn image(name: &str, size: u64, complete: bool) -> (String, MsdImage) {
        (name.to_owned(), MsdImage { name: name.to_owned(), size, complete, ..MsdImage::default() })
    }

    fn with_images(images: Vec<(String, MsdImage)>) -> MsdState {
        MsdState {
            enabled: true,
            online: true,
            storage: Some(MsdStorage { images: images.into_iter().collect(), ..MsdStorage::default() }),
            ..MsdState::default()
        }
    }

    #[test]
    fn drive_menu_items() {
        let menu = drive_menu();
        assert_eq!(menu.n_items(), 3);
        let section = |i| menu.item_link(i, gio::MENU_LINK_SECTION).expect("section");
        let str_attr =
            |m: &gio::MenuModel, i, name| m.item_attribute_value(i, name, None).and_then(|v| v.get::<String>());

        let status = section(0);
        assert_eq!(status.n_items(), 1);
        assert_eq!(str_attr(&status, 0, "custom").as_deref(), Some("msd-status"));

        let check = |m: &gio::MenuModel, expected: &[(&str, &str)]| {
            assert_eq!(m.n_items(), expected.len() as i32);
            for (i, (label, action)) in expected.iter().enumerate() {
                let i = i as i32;
                assert_eq!(str_attr(m, i, gio::MENU_ATTRIBUTE_LABEL).as_deref(), Some(*label));
                assert_eq!(str_attr(m, i, gio::MENU_ATTRIBUTE_ACTION).as_deref(), Some(*action));
            }
        };
        check(
            &section(1),
            &[
                ("Connect to remote machine", "win.msd-connect"),
                ("Disconnect from remote machine…", "win.msd-disconnect"),
            ],
        );
        check(&section(2), &[("Mass storage…", "win.mass-storage"), ("Reset drive…", "win.msd-reset")]);
    }

    #[test]
    fn reset_copy_is_destructive_question() {
        assert_eq!(
            RESET_COPY,
            (
                "Reset the drive?",
                "The image is ejected and the drive is disconnected from the remote machine, which may lose data it hasn't written yet.",
                "Reset"
            )
        );
    }

    #[test]
    fn image_choices_complete_only_sorted() {
        let m = with_images(vec![image("b.iso", 1, true), image("a.img", 1, true), image("c.iso", 1, false)]);
        let pair = |v: &str, l: &str| (v.to_owned(), l.to_owned());
        assert_eq!(image_choices(&m), vec![pair("", "None"), pair("a.img", "a.img"), pair("b.iso", "b.iso")]);
        assert_eq!(image_choices(&MsdState::default()), vec![pair("", "None")]);
    }

    #[test]
    fn remove_copy_text() {
        let (heading, body, accept) = remove_copy("debian.iso");
        assert_eq!(heading, "Remove debian.iso from the PiKVM?");
        assert_eq!(body, "The image file is deleted from the PiKVM's storage.");
        assert_eq!(accept, "Remove");
    }

    #[test]
    fn image_rows_and_storage_copy() {
        // glib separates the number and the unit with a no-break space.
        assert_eq!(image_subtitle(&image("a.iso", 657_457_152, true).1), "657.5\u{a0}MB");
        assert_eq!(image_subtitle(&image("a.iso", 1_000, false).1), "1.0\u{a0}kB · incomplete");

        let mut m = with_images(vec![]);
        assert_eq!(storage_description(&m), None, "no root partition");
        let root = MsdPart { size: 30_000_000_000, free: 20_000_000_000, writable: true };
        m.storage.as_mut().unwrap().parts = BTreeMap::from([(String::new(), root)]);
        assert_eq!(storage_description(&m).as_deref(), Some("20.0\u{a0}GB free of 30.0\u{a0}GB"));
    }
}
