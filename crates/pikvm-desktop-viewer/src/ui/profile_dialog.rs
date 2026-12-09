//! The Add PiKVM and Edit PiKVM dialog. It checks the form as it is typed; saving is left to `on_submit`.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use kvmd_client::stream::StreamMode;

use crate::profile_edit::{FormErrors, ProfileForm, ValidForm, check_form, parse_address};
use crate::profiles::Profile;
use crate::ui::dialogs::{close_on_click, dialog_view};
use crate::ui::window::STREAM_MODES;

const DEFAULT_PORT: u16 = 443;
const DEFAULT_USER: &str = "admin";
const SWAP_TITLE: &str = "Swap Command and Control";
const SWAP_SUBTITLE: &str = "For a Mac keyboard on a Windows or Linux machine";

/// Whether the dialog adds a new PiKVM or edits a saved one.
pub enum DialogMode {
    Add,
    Edit(Profile),
}

type SubmitFn = Box<dyn Fn(&ValidForm) -> Result<(), String>>;

pub struct ProfileDialog {
    dialog: adw::Dialog,
    /// Public for the screenshots example, which fills the form.
    #[doc(hidden)]
    pub name: adw::EntryRow,
    #[doc(hidden)]
    pub address: adw::EntryRow,
    pub(crate) port: adw::SpinRow,
    pub(crate) user: adw::EntryRow,
    pub(crate) video: adw::ComboRow,
    pub(crate) swap: adw::SwitchRow,
    pub(crate) errors: gtk::Label,
    pub(crate) primary: gtk::Button,
    mode: DialogMode,
    /// The other profiles' names.
    taken: Vec<String>,
    /// Which entry rows have changed at least once (name, address, user). Add mode shows a field's error only
    /// once it is touched.
    touched: [Cell<bool>; 3],
    /// The Port row's value from before the address carried a port; put back when the address loses it.
    port_before_mirror: Cell<Option<f64>>,
    on_submit: SubmitFn,
    /// This dialog itself, so `present` can keep it alive.
    me: Weak<ProfileDialog>,
    /// Holds the dialog alive from `present` until it closes, so the caller need not keep the `Rc`.
    keep: RefCell<Option<Rc<ProfileDialog>>>,
}

impl ProfileDialog {
    /// `taken`: the other profiles' names. `on_submit` saves; Ok closes the dialog, Err(text) shows `text`
    /// in the error label and keeps it open.
    pub fn new(
        mode: DialogMode,
        taken: Vec<String>,
        on_submit: impl Fn(&ValidForm) -> Result<(), String> + 'static,
    ) -> Rc<ProfileDialog> {
        let (title, primary_label) = match mode {
            DialogMode::Add => ("Add PiKVM", "Add and Connect"),
            DialogMode::Edit(_) => ("Edit PiKVM", "Save"),
        };
        let name = adw::EntryRow::builder().title("Name").activates_default(true).build();
        let address = adw::EntryRow::builder().title("Address").activates_default(true).build();
        let port = adw::SpinRow::with_range(1.0, 65535.0, 1.0);
        port.set_title("Port");
        port.set_digits(0);
        port.set_value(f64::from(DEFAULT_PORT));
        let user = adw::EntryRow::builder().title("User name").activates_default(true).build();
        let labels: Vec<&str> = STREAM_MODES.iter().map(|m| m.label()).collect();
        let video = adw::ComboRow::builder().title("Video").model(&gtk::StringList::new(&labels)).build();
        let swap = adw::SwitchRow::builder().title(SWAP_TITLE).subtitle(SWAP_SUBTITLE).build();

        match &mode {
            DialogMode::Add => user.set_text(DEFAULT_USER),
            DialogMode::Edit(p) => {
                name.set_text(&p.name);
                address.set_text(&p.host);
                port.set_value(f64::from(p.port));
                user.set_text(&p.user);
                video.set_selected(stream_index(p.stream));
                swap.set_active(p.swap_cmd_ctrl);
            }
        }

        let group = adw::PreferencesGroup::new();
        for row in [
            name.upcast_ref::<gtk::Widget>(),
            address.upcast_ref(),
            port.upcast_ref(),
            user.upcast_ref(),
            video.upcast_ref(),
            swap.upcast_ref(),
        ] {
            group.add(row);
        }
        let errors = gtk::Label::builder().wrap(true).xalign(0.0).css_classes(["error"]).visible(false).build();
        let cancel = gtk::Button::with_label("Cancel");
        let primary = gtk::Button::with_label(primary_label);
        primary.add_css_class("suggested-action");
        let body = dialog_view(&[group.upcast_ref(), errors.upcast_ref()], &[&cancel, &primary]);
        let dialog = adw::Dialog::builder().title(title).content_width(420).child(&body).build();
        close_on_click(&cancel, &dialog);
        dialog.set_default_widget(Some(&primary));

        let this = Rc::new_cyclic(|me| ProfileDialog {
            dialog,
            name,
            address,
            port,
            user,
            video,
            swap,
            errors,
            primary,
            mode,
            taken,
            touched: Default::default(),
            port_before_mirror: Cell::new(None),
            on_submit: Box::new(on_submit),
            me: me.clone(),
            keep: RefCell::new(None),
        });
        for (i, row) in [&this.name, &this.address, &this.user].into_iter().enumerate() {
            let weak = Rc::downgrade(&this);
            row.connect_changed(move |_| {
                if let Some(d) = weak.upgrade() {
                    d.touched[i].set(true);
                    d.revalidate();
                }
            });
        }
        let weak = Rc::downgrade(&this);
        this.port.connect_value_notify(move |_| {
            if let Some(d) = weak.upgrade() {
                d.revalidate();
            }
        });
        let weak = Rc::downgrade(&this);
        this.dialog.connect_closed(move |_| {
            if let Some(d) = weak.upgrade() {
                drop(d.keep.take());
            }
        });
        let weak = Rc::downgrade(&this);
        this.primary.connect_clicked(move |_| {
            if let Some(d) = weak.upgrade() {
                d.submit();
            }
        });
        this.revalidate();
        this
    }

    pub fn dialog(&self) -> &adw::Dialog {
        &self.dialog
    }

    /// Shows the dialog on `parent`. It stays alive until it closes, even if the caller drops its `Rc`.
    pub fn present(&self, parent: &impl IsA<gtk::Widget>) {
        *self.keep.borrow_mut() = self.me.upgrade();
        self.dialog.present(Some(parent));
    }

    /// What the primary button does: re-checks the form; on Ok calls `on_submit`.
    pub(crate) fn submit(&self) {
        let valid = match check_form(&self.form(), &self.taken) {
            Ok(v) => v,
            Err(_) => {
                self.revalidate();
                return;
            }
        };
        match (self.on_submit)(&valid) {
            Ok(()) => {
                self.dialog.close();
            }
            Err(text) => self.show_errors(&[text.as_str()]),
        }
    }

    fn form(&self) -> ProfileForm {
        let stream =
            usize::try_from(self.video.selected()).ok().and_then(|i| STREAM_MODES.get(i)).copied().unwrap_or_default();
        ProfileForm {
            name: self.name.text().into(),
            address: self.address.text().into(),
            port: self.port.value() as u16,
            user: self.user.text().into(),
            stream,
            swap_cmd_ctrl: self.swap.is_active(),
        }
    }

    /// Mirrors the address's port into the Port row, then shows the errors of the fields that may show them and
    /// enables the primary button only for a valid form.
    fn revalidate(&self) {
        // Setting the port re-enters `revalidate` through `notify::value`; it runs to completion first.
        let address_port = parse_address(&self.address.text()).ok().and_then(|(_, port)| port);
        match address_port {
            Some(p) => {
                if self.port_before_mirror.get().is_none() {
                    self.port_before_mirror.set(Some(self.port.value()));
                }
                self.port.set_value(f64::from(p));
            }
            None => {
                if let Some(v) = self.port_before_mirror.take() {
                    self.port.set_value(v);
                }
            }
        }
        self.port.set_sensitive(address_port.is_none());

        let checked = check_form(&self.form(), &self.taken);
        let errors = checked.as_ref().err().cloned().unwrap_or_default();
        let show_all = matches!(self.mode, DialogMode::Edit(_));
        let FormErrors { name, address, user } = errors;
        let mut shown = vec![];
        for (i, (row, error)) in
            [(&self.name, name), (&self.address, address), (&self.user, user)].into_iter().enumerate()
        {
            let error = error.filter(|_| show_all || self.touched[i].get());
            if error.is_some() {
                row.add_css_class("error");
            } else {
                row.remove_css_class("error");
            }
            shown.extend(error);
        }
        self.show_errors(&shown);
        self.primary.set_sensitive(checked.is_ok());
    }

    fn show_errors(&self, lines: &[&str]) {
        self.errors.set_text(&lines.join("\n"));
        self.errors.set_visible(!lines.is_empty());
    }
}

fn stream_index(mode: StreamMode) -> u32 {
    STREAM_MODES.iter().position(|m| *m == mode).and_then(|i| u32::try_from(i).ok()).unwrap_or(0)
}

/// Checks run by `tests/gtk_widgets.rs` on the main thread. They set row values programmatically: no input.
#[doc(hidden)]
pub mod widget_checks {
    use std::cell::RefCell;

    use super::*;
    use crate::profile_edit::{ADDRESS_PATH, NAME_EMPTY, NAME_TAKEN, new_profile};

    fn video_labels(d: &ProfileDialog) -> Vec<String> {
        let model = d.video.model().expect("a model").downcast::<gtk::StringList>().expect("a string list");
        (0..model.n_items()).filter_map(|i| model.string(i)).map(String::from).collect()
    }

    pub fn profile_dialog_add_validates_as_you_type() {
        let got: Rc<RefCell<Vec<ValidForm>>> = Rc::default();
        let sink = got.clone();
        let d = ProfileDialog::new(DialogMode::Add, vec!["office-pikvm".into()], move |f| {
            sink.borrow_mut().push(f.clone());
            Ok(())
        });
        assert_eq!(d.dialog().title(), "Add PiKVM");
        assert_eq!(d.dialog().content_width(), 420);
        assert_eq!(d.primary.label().as_deref(), Some("Add and Connect"));
        assert!(d.primary.has_css_class("suggested-action"));
        assert_eq!(d.name.title(), "Name");
        assert_eq!(d.address.title(), "Address");
        assert_eq!(d.port.title(), "Port");
        assert_eq!(d.user.title(), "User name");
        assert_eq!(d.video.title(), "Video");
        assert_eq!(d.swap.title(), "Swap Command and Control");
        assert_eq!(d.user.text(), "admin");
        assert_eq!(d.port.value(), 443.0);
        let range = d.port.adjustment();
        assert_eq!((range.lower(), range.upper(), range.step_increment(), d.port.digits()), (1.0, 65535.0, 1.0, 0));
        assert_eq!(video_labels(&d), ["Auto", "Direct H.264", "WebRTC H.264", "Legacy MJPEG"]);
        assert_eq!(d.video.selected(), 0);
        assert_eq!(d.swap.subtitle().as_deref(), Some("For a Mac keyboard on a Windows or Linux machine"));
        // Untouched: no errors shown, but nothing to submit yet.
        assert!(!d.primary.is_sensitive());
        assert!(!d.errors.is_visible());
        assert!(!d.name.has_css_class("error"));

        d.name.set_text("office-pikvm");
        assert!(d.name.has_css_class("error"));
        assert_eq!(d.errors.text(), NAME_TAKEN);
        d.name.set_text("lab-pikvm");
        d.address.set_text("pikvm.local/kvm");
        assert!(d.address.has_css_class("error"));
        assert_eq!(d.errors.text(), ADDRESS_PATH);
        assert!(!d.primary.is_sensitive());

        d.address.set_text("https://pikvm.local:8443/");
        assert_eq!(d.port.value(), 8443.0);
        assert!(!d.port.is_sensitive());
        assert!(d.primary.is_sensitive());
        assert!(!d.errors.is_visible());
        assert!(!d.address.has_css_class("error") && !d.name.has_css_class("error"));
        d.address.set_text("pikvm.local");
        assert!(d.port.is_sensitive());
        // Losing the typed port puts back the Port row's own value.
        assert_eq!(d.port.value(), 443.0);
        // The Port row never goes below 1.
        d.port.set_value(0.0);
        assert_eq!(d.port.value(), 1.0);

        d.address.set_text("pikvm.local:8443");
        // Presented on a window that is never shown, so the close on success has a host to leave.
        let parent = adw::Window::new();
        d.present(&parent);
        assert!(!parent.is_visible());
        let closed = Rc::new(Cell::new(false));
        let flag = closed.clone();
        d.dialog().connect_closed(move |_| flag.set(true));
        d.submit();
        assert!(closed.get());
        assert_eq!(
            *got.borrow(),
            [ValidForm {
                name: "lab-pikvm".into(),
                host: "pikvm.local".into(),
                port: 8443,
                user: "admin".into(),
                stream: StreamMode::Auto,
                swap_cmd_ctrl: false
            }]
        );
        parent.destroy();
    }

    pub fn profile_dialog_edit_prefills_and_shows_submit_error() {
        let profile = new_profile(&ValidForm {
            name: "office-pikvm".into(),
            host: "pikvm.local".into(),
            port: 8443,
            user: "admin".into(),
            stream: StreamMode::WebRtc,
            swap_cmd_ctrl: true,
        });
        let d = ProfileDialog::new(DialogMode::Edit(profile), vec![], |_| Err("disk full".into()));
        assert_eq!(d.dialog().title(), "Edit PiKVM");
        assert_eq!(d.primary.label().as_deref(), Some("Save"));
        assert!(d.primary.is_sensitive());
        assert!(!d.errors.is_visible());
        assert_eq!(d.name.text(), "office-pikvm");
        assert_eq!(d.address.text(), "pikvm.local");
        assert_eq!(d.port.value(), 8443.0);
        assert!(d.port.is_sensitive());
        assert_eq!(d.user.text(), "admin");
        assert_eq!(d.video.selected(), 2);
        assert!(d.swap.is_active());

        // A stray typed port, then deleted: the saved port comes back.
        d.address.set_text("pikvm.local:8");
        assert_eq!(d.port.value(), 8.0);
        d.address.set_text("pikvm.local:80");
        assert_eq!(d.port.value(), 80.0);
        d.address.set_text("pikvm.local");
        assert_eq!(d.port.value(), 8443.0);
        assert!(d.port.is_sensitive());

        d.submit();
        assert!(d.errors.is_visible());
        assert_eq!(d.errors.text(), "disk full");

        // Edit shows errors at once, without waiting for a field to be touched.
        d.name.set_text("");
        assert!(d.name.has_css_class("error"));
        assert_eq!(d.errors.text(), NAME_EMPTY);
        assert!(!d.primary.is_sensitive());
    }

    /// The caller may drop the returned `Rc` once the dialog is presented; it stays alive until it closes.
    pub fn profile_dialog_keeps_itself_alive_while_shown() {
        let got: Rc<RefCell<Vec<ValidForm>>> = Rc::default();
        let sink = got.clone();
        let d = ProfileDialog::new(DialogMode::Add, vec![], move |f| {
            sink.borrow_mut().push(f.clone());
            Ok(())
        });
        let (dialog, name, address, primary) =
            (d.dialog().clone(), d.name.clone(), d.address.clone(), d.primary.clone());
        let closed = Rc::new(Cell::new(false));
        let flag = closed.clone();
        dialog.connect_closed(move |_| flag.set(true));
        // Presented on a window that is never shown.
        let parent = adw::Window::new();
        d.present(&parent);
        assert!(!parent.is_visible());
        let weak = Rc::downgrade(&d);
        drop(d);
        assert!(weak.upgrade().is_some());

        name.set_text("lab-pikvm");
        address.set_text("pikvm.local");
        assert!(primary.is_sensitive());
        primary.emit_clicked();
        assert_eq!(got.borrow().len(), 1);
        assert_eq!(got.borrow()[0].host, "pikvm.local");
        assert!(closed.get());
        // Closing lets it go.
        assert!(weak.upgrade().is_none());
        parent.destroy();
    }
}
