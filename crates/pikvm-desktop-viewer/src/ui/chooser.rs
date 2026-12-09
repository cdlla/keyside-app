//! The PiKVMs window: lists the saved PiKVMs, opens one, and adds, edits and removes them.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::profile_edit::{add_profile, remove_profile, save_edit};
use crate::profiles::{Profile, ProfileStore};
use crate::secrets::SecretStore;
use crate::ui::icons::{self, APP_ICON};
use crate::ui::open_viewers::{OpenViewers, is_destroyed, on_destroyed};
use crate::ui::profile_dialog::{DialogMode, ProfileDialog};

pub const TITLE: &str = "PiKVMs";
const ADD_LABEL: &str = "Add PiKVM…";
/// Why Edit and Remove are unavailable while the profile's viewer is open.
const CLOSE_FIRST: &str = "Close its window first";
const REMOVE_BODY: &str = "Its saved password, shortcuts and macros are deleted too.";

/// What the PiKVMs window works with: the profile store, the keyring, the open viewers and how to open one.
pub struct ProfilesEnv {
    store_path: PathBuf,
    secrets: Arc<dyn SecretStore>,
    viewers: OpenViewers,
    open: Box<dyn Fn(Profile)>,
    /// The app's PiKVMs window while one is open.
    shown: RefCell<Option<Rc<ProfilesWindow>>>,
}

impl ProfilesEnv {
    pub fn new(
        store_path: PathBuf,
        secrets: Arc<dyn SecretStore>,
        viewers: OpenViewers,
        open: impl Fn(Profile) + 'static,
    ) -> Rc<ProfilesEnv> {
        Rc::new(ProfilesEnv { store_path, secrets, viewers, open: Box::new(open), shown: RefCell::new(None) })
    }

    fn store(&self) -> ProfileStore {
        ProfileStore::new(self.store_path.clone())
    }
}

/// Presents the app's PiKVMs window (refreshed), creating it when none is open.
pub fn present_profiles(app: &adw::Application, env: &Rc<ProfilesEnv>) {
    shown_or_new(env, |w| w.window.set_application(Some(app))).window.present();
}

/// The app's PiKVMs window, refreshed, or a new one set up by `init` and kept in `env.shown` until it is destroyed.
/// Not cleared on `close-request`: libadwaita may refuse a close to shut the window's open dialog instead.
fn shown_or_new(env: &Rc<ProfilesEnv>, init: impl FnOnce(&ProfilesWindow)) -> Rc<ProfilesWindow> {
    let shown = env.shown.borrow().clone().filter(|w| !is_destroyed(&w.window));
    if let Some(w) = shown {
        w.refresh();
        return w;
    }
    let w = ProfilesWindow::new(env.clone());
    init(&w);
    *env.shown.borrow_mut() = Some(w.clone());
    let weak = Rc::downgrade(env);
    on_destroyed(&w.window, move || {
        if let Some(env) = weak.upgrade() {
            drop(env.shown.take());
        }
    });
    w
}

/// One profile's row and what it was built from.
struct RowParts {
    profile: Profile,
    row: adw::ActionRow,
    actions: gio::SimpleActionGroup,
    menu: gio::Menu,
}

/// The PiKVMs window. Its rows follow the store and the open viewers.
pub struct ProfilesWindow {
    window: adw::ApplicationWindow,
    env: Rc<ProfilesEnv>,
    stack: gtk::Stack,
    list: gtk::ListBox,
    error: adw::StatusPage,
    toasts: adw::ToastOverlay,
    rows: RefCell<Vec<RowParts>>,
}

impl ProfilesWindow {
    pub fn new(env: Rc<ProfilesEnv>) -> Rc<ProfilesWindow> {
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        list.set_valign(gtk::Align::Start);
        let clamp =
            adw::Clamp::builder().child(&list).margin_top(12).margin_bottom(12).margin_start(12).margin_end(12).build();
        let scrolled = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build();

        let empty_add = gtk::Button::builder()
            .label(ADD_LABEL)
            .css_classes(["pill", "suggested-action"])
            .halign(gtk::Align::Center)
            .build();
        let empty = adw::StatusPage::builder()
            .icon_name(APP_ICON)
            .title("No PiKVMs yet")
            .description("Add your PiKVM to connect to it.")
            .child(&empty_add)
            .build();
        let error = adw::StatusPage::builder().title("Can't read the saved PiKVMs").build();

        let stack = gtk::Stack::new();
        stack.add_named(&scrolled, Some("list"));
        stack.add_named(&empty, Some("empty"));
        stack.add_named(&error, Some("error"));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&stack));

        let add = gtk::Button::builder().icon_name(icons::ADD).tooltip_text(ADD_LABEL).build();
        let header = adw::HeaderBar::new();
        header.pack_start(&add);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&toasts));
        let window = adw::ApplicationWindow::builder()
            .title(TITLE)
            .default_width(420)
            .default_height(360)
            .content(&toolbar)
            .build();

        let this = Rc::new(ProfilesWindow { window, env, stack, list, error, toasts, rows: RefCell::default() });
        for button in [&add, &empty_add] {
            let weak = Rc::downgrade(&this);
            button.connect_clicked(move |_| {
                if let Some(w) = weak.upgrade() {
                    w.add_dialog().present(&w.window);
                }
            });
        }
        let weak = Rc::downgrade(&this);
        this.list.connect_row_activated(move |_, row| {
            if let Some(w) = weak.upgrade() {
                w.activate(row.index());
            }
        });
        let weak = Rc::downgrade(&this);
        this.env.viewers.connect_changed(move || match weak.upgrade() {
            Some(w) if !is_destroyed(&w.window) => {
                w.refresh();
                true
            }
            _ => false,
        });
        this.refresh();
        this
    }

    pub fn window(&self) -> &adw::ApplicationWindow {
        &self.window
    }

    /// Reloads the store and rebuilds the rows, or shows the empty or error page.
    pub fn refresh(self: &Rc<Self>) {
        for parts in self.rows.take() {
            self.list.remove(&parts.row);
        }
        let profiles = match self.env.store().list() {
            Ok(p) => p,
            Err(e) => {
                // The description is markup; the error may quote the file's text.
                self.error.set_description(Some(&glib::markup_escape_text(&format!("{e:#}"))));
                self.stack.set_visible_child_name("error");
                return;
            }
        };
        let rows: Vec<RowParts> = profiles.into_iter().map(|p| self.build_row(p)).collect();
        for parts in &rows {
            self.list.append(&parts.row);
        }
        self.stack.set_visible_child_name(if rows.is_empty() { "empty" } else { "list" });
        *self.rows.borrow_mut() = rows;
    }

    fn build_row(self: &Rc<Self>, profile: Profile) -> RowParts {
        let row = adw::ActionRow::builder()
            .title(profile.name.as_str())
            .subtitle(format!("{}@{}:{}", profile.user, profile.host, profile.port))
            .use_markup(false)
            .activatable(true)
            .build();
        let open = self.env.viewers.is_open(&profile.name);

        let actions = gio::SimpleActionGroup::new();
        let edit = gio::SimpleAction::new("edit", None);
        let weak = Rc::downgrade(self);
        let p = profile.clone();
        edit.connect_activate(move |_, _| {
            if let Some(w) = weak.upgrade() {
                w.edit_dialog(&p).present(&w.window);
            }
        });
        let remove = gio::SimpleAction::new("remove", None);
        let weak = Rc::downgrade(self);
        let p = profile.clone();
        remove.connect_activate(move |_, _| {
            let Some(w) = weak.upgrade() else { return };
            let window = w.window.clone();
            drop(w);
            let weak = weak.clone();
            let p = p.clone();
            glib::spawn_future_local(async move {
                if remove_alert(&p.name).choose_future(Some(&window)).await == "remove"
                    && let Some(w) = weak.upgrade()
                {
                    w.remove_confirmed(&p);
                }
            });
        });
        for action in [&edit, &remove] {
            action.set_enabled(!open);
            actions.add_action(action);
        }
        row.insert_action_group("row", Some(&actions));

        let menu = gio::Menu::new();
        for (label, action) in [("Edit…", "row.edit"), ("Remove…", "row.remove")] {
            let item = gio::MenuItem::new(Some(label), Some(action));
            if open {
                item.set_attribute_value("tooltip", Some(&CLOSE_FIRST.to_variant()));
            }
            menu.append_item(&item);
        }
        let more = gtk::MenuButton::builder()
            .icon_name(icons::MORE)
            .valign(gtk::Align::Center)
            .tooltip_text("More")
            .css_classes(["flat"])
            .menu_model(&menu)
            .build();
        row.add_suffix(&more);
        RowParts { profile, row, actions, menu }
    }

    /// Opens (or brings forward) the profile at `index`, then closes this window.
    fn activate(&self, index: i32) {
        let profile = usize::try_from(index).ok().and_then(|i| self.rows.borrow().get(i).map(|r| r.profile.clone()));
        let Some(profile) = profile else { return };
        // Open first so the app still has a window when this one closes.
        if !self.env.viewers.present(&profile.name) {
            (self.env.open)(profile);
        }
        self.window.close();
    }

    fn names(&self) -> Vec<String> {
        self.rows.borrow().iter().map(|r| r.profile.name.clone()).collect()
    }

    /// The Add PiKVM dialog, not presented. A successful Add opens the new PiKVM, then closes this window once the
    /// dialog has closed. Public for the screenshots example.
    #[doc(hidden)]
    pub fn add_dialog(self: &Rc<Self>) -> Rc<ProfileDialog> {
        let env = self.env.clone();
        let added = Rc::new(Cell::new(false));
        let flag = added.clone();
        let dialog = ProfileDialog::new(DialogMode::Add, self.names(), move |form| {
            let profile = add_profile(&env.store(), form).map_err(|e| format!("Couldn't save: {e:#}"))?;
            (env.open)(profile);
            flag.set(true);
            Ok(())
        });
        let weak = Rc::downgrade(self);
        dialog.dialog().connect_closed(move |_| {
            if added.get()
                && let Some(w) = weak.upgrade()
            {
                w.window.close();
            }
        });
        dialog
    }

    /// The Edit PiKVM dialog for `profile`, not presented. Saving applies the form to the profile as stored then, so
    /// what a viewer wrote meanwhile (shortcuts, macros, the pin) is kept.
    pub(crate) fn edit_dialog(self: &Rc<Self>, profile: &Profile) -> Rc<ProfileDialog> {
        let env = self.env.clone();
        let weak = Rc::downgrade(self);
        let name = profile.name.clone();
        let taken = self.names().into_iter().filter(|n| *n != profile.name).collect();
        ProfileDialog::new(DialogMode::Edit(profile.clone()), taken, move |form| {
            if env.viewers.is_open(&name) {
                return Err(CLOSE_FIRST.into());
            }
            let couldnt = |e: anyhow::Error| format!("Couldn't save: {e:#}");
            let store = env.store();
            match store.get(&name).map_err(couldnt)? {
                Some(current) => {
                    save_edit(&store, &*env.secrets, &current, form).map_err(couldnt)?;
                }
                None => {
                    if let Some(w) = weak.upgrade() {
                        w.toast(&format!("Couldn't save \"{name}\": it was removed"));
                    }
                }
            }
            if let Some(w) = weak.upgrade() {
                w.refresh();
            }
            Ok(())
        })
    }

    /// Removes the stored profile named like `profile` after the user confirmed it, with the stored profile's
    /// password. A failure shows as a toast.
    pub(crate) fn remove_confirmed(self: &Rc<Self>, profile: &Profile) {
        let name = &profile.name;
        // The viewer saves its profile as it runs, which would bring a removed one back.
        if self.env.viewers.is_open(name) {
            self.toast(&format!("Couldn't remove \"{name}\": {CLOSE_FIRST}"));
            return;
        }
        let store = self.env.store();
        let removed = store.get(name).and_then(|current| match current {
            Some(current) => remove_profile(&store, &*self.env.secrets, &current).map(|()| true),
            None => Ok(false),
        });
        match removed {
            Ok(true) => {}
            Ok(false) => self.toast(&format!("\"{name}\" was already removed")),
            Err(e) => {
                self.toast(&format!("Couldn't remove \"{name}\": {e:#}"));
                return;
            }
        }
        self.refresh();
    }

    /// Shows `text` (not markup) as a toast.
    fn toast(&self, text: &str) {
        let toast = adw::Toast::new(text);
        toast.set_use_markup(false);
        self.toasts.add_toast(toast);
    }
}

/// The Remove confirmation, not presented.
pub(crate) fn remove_alert(name: &str) -> adw::AlertDialog {
    let alert = adw::AlertDialog::new(Some(&format!("Remove \"{name}\"?")), Some(REMOVE_BODY));
    alert.add_responses(&[("cancel", "Cancel"), ("remove", "Remove")]);
    alert.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");
    alert
}

/// Checks run by `tests/gtk_widgets.rs` on the main thread. They build the window without showing it, use a scratch
/// profile file and an in-memory keyring, and call the handlers directly: no input.
#[doc(hidden)]
pub mod widget_checks {
    use kvmd_client::hid::combo::SavedShortcut;

    use super::*;
    use crate::secrets::MemoryStore;

    const OFFICE: &str = "office-pikvm";

    fn profile(name: &str) -> Profile {
        Profile {
            name: name.into(),
            host: "pikvm.local".into(),
            port: 443,
            user: "admin".into(),
            fingerprint: None,
            uses_2fa: false,
            swap_cmd_ctrl: false,
            stream: Default::default(),
            bar_pinned: false,
            bar_position: Default::default(),
            shortcuts: vec![],
            macros: vec![],
            play_audio: false,
            paste_keymap: None,
        }
    }

    /// One check's scratch directory. (`tempfile` is only a dev-dependency.)
    fn scratch(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("pikvm-widget-checks-{}-{tag}", std::process::id()))
    }

    type Opened = Rc<RefCell<Vec<String>>>;

    /// An env over a scratch store holding `profiles`; `opened` records what `open` was asked for.
    fn env(tag: &str, profiles: &[Profile]) -> (Rc<ProfilesEnv>, Opened, Arc<MemoryStore>) {
        let dir = scratch(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch directory");
        let path = dir.join("profiles.toml");
        let store = ProfileStore::new(path.clone());
        for p in profiles {
            store.upsert(p).expect("scratch store");
        }
        let opened: Opened = Rc::default();
        let sink = opened.clone();
        let secrets = Arc::new(MemoryStore::default());
        let env = ProfilesEnv::new(path, secrets.clone(), OpenViewers::default(), move |p| {
            sink.borrow_mut().push(p.name);
        });
        (env, opened, secrets)
    }

    /// The PiKVMs window, realized but never shown: GTK only closes a realized window, as every shown one is.
    fn window(env: &Rc<ProfilesEnv>) -> Rc<ProfilesWindow> {
        let w = ProfilesWindow::new(env.clone());
        WidgetExt::realize(&w.window);
        w
    }

    fn done(tag: &str, w: &ProfilesWindow) {
        w.window.destroy();
        let _ = std::fs::remove_dir_all(scratch(tag));
    }

    fn find<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Vec<T> {
        let mut found = vec![];
        let mut stack = vec![root.clone()];
        while let Some(w) = stack.pop() {
            if let Ok(t) = w.clone().downcast::<T>() {
                found.push(t);
            }
            let mut child = w.first_child();
            while let Some(c) = child {
                child = c.next_sibling();
                stack.push(c);
            }
        }
        found
    }

    fn rows(w: &ProfilesWindow) -> Vec<adw::ActionRow> {
        (0..).map_while(|i| w.list.row_at_index(i)).map(|r| r.downcast().expect("action row")).collect()
    }

    fn menu_button(row: &adw::ActionRow) -> gtk::MenuButton {
        find::<gtk::MenuButton>(row.upcast_ref()).pop().expect("a menu button")
    }

    /// (label, action, tooltip) of each item in the row's menu.
    fn menu_items(row: &adw::ActionRow) -> Vec<(String, String, Option<String>)> {
        let menu = menu_button(row).menu_model().expect("a menu");
        let attr = |i, name| menu.item_attribute_value(i, name, None).and_then(|v| v.get::<String>());
        (0..menu.n_items())
            .map(|i| (attr(i, "label").unwrap_or_default(), attr(i, "action").unwrap_or_default(), attr(i, "tooltip")))
            .collect()
    }

    fn actions_enabled(w: &ProfilesWindow, i: usize) -> [bool; 2] {
        let rows = w.rows.borrow();
        let actions = &rows[i].actions;
        ["edit", "remove"].map(|a| actions.lookup_action(a).expect("an action").is_enabled())
    }

    pub fn pikvms_window_lists_profiles_and_opens_one() {
        let tag = "lists";
        let (env, opened, _) = env(tag, &[profile("lab-pikvm"), profile("R&D <lab>"), profile(OFFICE)]);
        let w = window(&env);
        assert_eq!(w.window.title().as_deref(), Some("PiKVMs"));
        assert_eq!(w.window.default_size(), (420, 360));
        assert!(w.list.has_css_class("boxed-list"));
        assert_eq!(w.stack.visible_child_name().as_deref(), Some("list"));
        let rows = rows(&w);
        let titles: Vec<String> = rows.iter().map(|r| r.title().into()).collect();
        assert_eq!(titles, ["lab-pikvm", "R&D <lab>", OFFICE]);
        for (i, row) in rows.iter().enumerate() {
            assert!(!row.uses_markup());
            assert!(row.is_activatable());
            assert_eq!(row.subtitle().as_deref(), Some("admin@pikvm.local:443"));
            let more = menu_button(row);
            assert_eq!(more.icon_name().as_deref(), Some(icons::MORE));
            assert_eq!(more.tooltip_text().as_deref(), Some("More"));
            assert_eq!(more.valign(), gtk::Align::Center);
            assert!(more.has_css_class("flat"));
            assert_eq!(
                menu_items(row),
                [("Edit…".into(), "row.edit".into(), None), ("Remove…".into(), "row.remove".into(), None)]
            );
            assert_eq!(actions_enabled(&w, i), [true, true]);
            assert_eq!(more.menu_model(), Some(w.rows.borrow()[i].menu.clone().upcast()));
        }
        rows[2].upcast_ref::<gtk::ListBoxRow>().activate();
        assert_eq!(*opened.borrow(), [OFFICE]);
        assert!(is_destroyed(&w.window));
        done(tag, &w);
    }

    pub fn pikvms_window_empty_state() {
        let tag = "empty";
        let (env, _, _) = env(tag, &[]);
        let w = window(&env);
        assert_eq!(w.stack.visible_child_name().as_deref(), Some("empty"));
        let page = w.stack.visible_child().expect("a page").downcast::<adw::StatusPage>().expect("a status page");
        assert_eq!(page.title(), "No PiKVMs yet");
        assert_eq!(page.description().as_deref(), Some("Add your PiKVM to connect to it."));
        assert_eq!(page.icon_name().as_deref(), Some(APP_ICON));
        let button = page.child().expect("a child").downcast::<gtk::Button>().expect("a button");
        assert_eq!(button.label().as_deref(), Some("Add PiKVM…"));
        assert!(button.has_css_class("pill") && button.has_css_class("suggested-action"));
        assert_eq!(button.halign(), gtk::Align::Center);
        let header = find::<adw::HeaderBar>(w.window.upcast_ref()).pop().expect("a header bar");
        let add = find::<gtk::Button>(header.upcast_ref())
            .into_iter()
            .find(|b| b.icon_name().as_deref() == Some(icons::ADD))
            .expect("the add button");
        assert_eq!(add.tooltip_text().as_deref(), Some("Add PiKVM…"));

        // An unreadable store shows the error page, with the error as typed in the file.
        std::fs::write(&env.store_path, "R&D <lab> = [").expect("scratch store");
        w.refresh();
        assert_eq!(w.stack.visible_child_name().as_deref(), Some("error"));
        assert_eq!(w.error.title(), "Can't read the saved PiKVMs");
        let shown: String = find::<gtk::Label>(w.error.upcast_ref()).iter().map(|l| l.text().to_string()).collect();
        assert!(shown.contains("R&D <lab>"), "{shown}");
        done(tag, &w);
    }

    pub fn pikvms_window_open_viewer_blocks_edit_and_remove() {
        let tag = "open";
        let (env, opened, _) = env(tag, &[profile(OFFICE)]);
        let w = window(&env);
        // An Edit dialog opened before the viewer.
        let d = w.edit_dialog(&profile(OFFICE));
        d.present(&w.window);

        // A viewer window that is never shown.
        let fake = gtk::Window::new();
        env.viewers.add(OFFICE, &fake, Rc::new(()));
        let row = &rows(&w)[0];
        assert_eq!(actions_enabled(&w, 0), [false, false]);
        let hint = Some(CLOSE_FIRST.to_owned());
        assert_eq!(
            menu_items(row),
            [("Edit…".into(), "row.edit".into(), hint.clone()), ("Remove…".into(), "row.remove".into(), hint)]
        );

        // Saving and removing are refused while the viewer is open; the profile stays as it was.
        d.address.set_text("pikvm-2.local");
        d.submit();
        assert_eq!(d.errors.text(), CLOSE_FIRST);
        d.dialog().close();
        w.remove_confirmed(&profile(OFFICE));
        assert_eq!(env.store().list().expect("store"), [profile(OFFICE)]);

        fake.destroy();
        assert!(!env.viewers.is_open(OFFICE));
        let row = &rows(&w)[0];
        assert_eq!(actions_enabled(&w, 0), [true, true]);
        assert!(menu_items(row).iter().all(|(_, _, tooltip)| tooltip.is_none()));

        // Activating presents the open viewer instead of opening another, then closes the PiKVMs window.
        let viewer = gtk::Window::new();
        env.viewers.add(OFFICE, &viewer, Rc::new(()));
        rows(&w)[0].upcast_ref::<gtk::ListBoxRow>().activate();
        assert!(opened.borrow().is_empty());
        assert!(is_destroyed(&w.window));
        viewer.destroy();
        done(tag, &w);
    }

    pub fn pikvms_window_add_edit_and_remove() {
        let tag = "edit";
        let mut office = profile(OFFICE);
        office.fingerprint = Some("ab".repeat(32));
        office.shortcuts = vec![SavedShortcut { name: "Lock".into(), keys: vec!["MetaLeft".into(), "KeyL".into()] }];
        let (env, opened, secrets) = env(tag, std::slice::from_ref(&office));
        secrets.set("admin@pikvm.local:443", "pw").expect("memory store");
        let w = window(&env);

        // Edit: a new host clears the pin and forgets the old password; the shortcut stays.
        let d = w.edit_dialog(&office);
        d.present(&w.window);
        d.address.set_text("pikvm-2.local");
        d.submit();
        let saved = env.store().get(OFFICE).expect("store").expect("the profile");
        assert_eq!(saved.host, "pikvm-2.local");
        assert_eq!(saved.fingerprint, None);
        assert_eq!(saved.shortcuts, office.shortcuts);
        assert_eq!(secrets.get("admin@pikvm.local:443").expect("memory store"), None);
        assert_eq!(rows(&w)[0].subtitle().as_deref(), Some("admin@pikvm-2.local:443"));

        // Add: a taken name can't be submitted; a new one is saved, opened, and the window closes.
        let d = w.add_dialog();
        d.present(&w.window);
        d.name.set_text(OFFICE);
        assert!(!d.primary.is_sensitive());
        d.name.set_text("lab-pikvm");
        d.address.set_text("pikvm.local");
        d.submit();
        assert_eq!(env.store().list().expect("store").len(), 2);
        assert_eq!(*opened.borrow(), ["lab-pikvm"]);
        assert!(is_destroyed(&w.window));

        // Remove, in a fresh window: both go, and the empty page shows.
        let w = window(&env);
        let lab = env.store().get("lab-pikvm").expect("store").expect("the profile");
        let office = env.store().get(OFFICE).expect("store").expect("the profile");
        w.remove_confirmed(&lab);
        w.remove_confirmed(&office);
        assert!(env.store().list().expect("store").is_empty());
        assert_eq!(w.stack.visible_child_name().as_deref(), Some("empty"));
        done(tag, &w);
    }

    /// Edit and Remove work from the profile as stored now, not the row's copy: a viewer may have written to it
    /// while the dialog was up.
    pub fn pikvms_window_uses_the_stored_profile() {
        let tag = "stored";
        let (env, _, secrets) = env(tag, &[profile(OFFICE), profile("lab-pikvm")]);
        let w = window(&env);
        let store = env.store();

        // Edit: a shortcut and a pin saved after the dialog opened survive the save.
        let d = w.edit_dialog(&profile(OFFICE));
        d.present(&w.window);
        let mut written = profile(OFFICE);
        written.fingerprint = Some("ab".repeat(32));
        written.shortcuts = vec![SavedShortcut { name: "Lock".into(), keys: vec!["MetaLeft".into(), "KeyL".into()] }];
        store.upsert(&written).expect("scratch store");
        d.swap.set_active(true);
        d.submit();
        let saved = store.get(OFFICE).expect("store").expect("the profile");
        assert!(saved.swap_cmd_ctrl);
        assert_eq!(saved.fingerprint, written.fingerprint);
        assert_eq!(saved.shortcuts, written.shortcuts);

        // Edit of a profile removed meanwhile: nothing is saved, the dialog closes, the rows follow the store.
        let d = w.edit_dialog(&profile("lab-pikvm"));
        d.present(&w.window);
        let closed = Rc::new(Cell::new(false));
        let flag = closed.clone();
        d.dialog().connect_closed(move |_| flag.set(true));
        store.remove("lab-pikvm").expect("scratch store");
        d.swap.set_active(true);
        d.submit();
        assert!(closed.get());
        assert_eq!(store.get("lab-pikvm").expect("store"), None);
        assert_eq!(rows(&w).iter().map(|r| r.title().to_string()).collect::<Vec<_>>(), [OFFICE]);

        // Remove: the stored profile's account loses its password, even though the row showed another host.
        let mut moved = saved.clone();
        moved.host = "pikvm-2.local".into();
        store.upsert(&moved).expect("scratch store");
        secrets.set("admin@pikvm-2.local:443", "pw").expect("memory store");
        w.remove_confirmed(&profile(OFFICE));
        assert!(store.list().expect("store").is_empty());
        assert_eq!(secrets.get("admin@pikvm-2.local:443").expect("memory store"), None);
        assert_eq!(w.stack.visible_child_name().as_deref(), Some("empty"));
        // Removing it again only refreshes.
        w.remove_confirmed(&profile(OFFICE));
        assert!(store.list().expect("store").is_empty());
        done(tag, &w);
    }

    /// libadwaita turns a window close into closing the window's open dialog. The PiKVMs window then stays the
    /// app's one PiKVMs window until it is really gone.
    pub fn pikvms_window_reused_while_a_dialog_holds_its_close() {
        let tag = "reused";
        let (env, _, _) = env(tag, &[profile(OFFICE)]);
        let realize = |w: &ProfilesWindow| WidgetExt::realize(&w.window);
        let w = shown_or_new(&env, realize);
        w.add_dialog().present(&w.window);
        w.window.close();
        assert!(!is_destroyed(&w.window));
        assert!(Rc::ptr_eq(&w, &shown_or_new(&env, realize)));

        w.window.close();
        assert!(is_destroyed(&w.window));
        assert!(env.shown.borrow().is_none());
        let next = shown_or_new(&env, realize);
        assert!(!Rc::ptr_eq(&w, &next));
        next.window.destroy();
        assert!(env.shown.borrow().is_none());
        done(tag, &w);
    }

    /// Quit closes a window even while it shows a dialog, which libadwaita would close instead of the window.
    pub fn quit_closes_windows_with_dialogs_open() {
        let tag = "quit";
        let (env, _, _) = env(tag, &[profile(OFFICE)]);
        let w = window(&env);
        w.add_dialog().present(&w.window);
        remove_alert(OFFICE).present(Some(&w.window));
        let plain = adw::Window::new();
        WidgetExt::realize(&plain);
        remove_alert(OFFICE).present(Some(&plain));
        crate::ui::open_viewers::close_windows(&[w.window.clone().upcast(), plain.clone().upcast()]);
        assert!(is_destroyed(&w.window));
        assert!(is_destroyed(&plain));
        assert!(w.window.visible_dialog().is_none());
        done(tag, &w);
    }

    pub fn remove_alert_copy() {
        let a = remove_alert("R&D <lab>");
        assert_eq!(a.heading().as_deref(), Some("Remove \"R&D <lab>\"?"));
        assert!(!a.is_heading_use_markup());
        assert_eq!(a.body(), "Its saved password, shortcuts and macros are deleted too.");
        assert!(!a.is_body_use_markup());
        assert_eq!(a.response_label("cancel"), "Cancel");
        assert_eq!(a.response_label("remove"), "Remove");
        assert_eq!(a.response_appearance("remove"), adw::ResponseAppearance::Destructive);
        assert_eq!(a.default_response().as_deref(), Some("cancel"));
        assert_eq!(a.close_response(), "cancel");
    }
}
