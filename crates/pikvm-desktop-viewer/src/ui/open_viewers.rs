//! The viewer windows that are open, by profile name. The PiKVMs window asks it whether a profile is in use, and
//! listens for changes to keep its rows up to date.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gio, glib};

struct Entry {
    name: String,
    window: gtk::Window,
    /// Whatever must live as long as the window (the `Viewer`).
    _keep_alive: Rc<dyn Any>,
}

type Listener = Box<dyn Fn() -> bool>;

#[derive(Default)]
struct Inner {
    entries: RefCell<Vec<Entry>>,
    listeners: RefCell<Vec<Listener>>,
    /// Whether this registry follows GTK's list of toplevel windows yet.
    watching: Cell<bool>,
}

/// The open viewer windows. Clones share one registry.
#[derive(Clone, Default)]
pub struct OpenViewers(Rc<Inner>);

impl OpenViewers {
    /// Registers `window` as profile `name`'s viewer and holds `keep_alive` until the window is destroyed
    /// (closing it destroys it). Notifies listeners.
    ///
    /// GTK 4 emits a window's `destroy` signal only once the last reference goes, and the entry (and the `Viewer`
    /// it keeps) holds one, so the registry instead follows GTK's list of toplevel windows, which
    /// `gtk::Window::destroy` updates at once.
    pub fn add(&self, name: &str, window: &impl IsA<gtk::Window>, keep_alive: Rc<dyn Any>) {
        self.watch_toplevels();
        let window = window.as_ref().clone();
        self.0.entries.borrow_mut().push(Entry { name: name.to_owned(), window, _keep_alive: keep_alive });
        self.notify();
    }

    fn watch_toplevels(&self) {
        if self.0.watching.replace(true) {
            return;
        }
        let weak: Weak<Inner> = Rc::downgrade(&self.0);
        gtk::Window::toplevels().connect_items_changed(move |toplevels, _, removed, _| {
            if removed > 0
                && let Some(inner) = weak.upgrade()
            {
                OpenViewers(inner).forget_destroyed(toplevels);
            }
        });
    }

    /// Drops the entries whose window is no longer a toplevel, then notifies listeners if any went.
    fn forget_destroyed(&self, toplevels: &gio::ListModel) {
        let alive: Vec<glib::Object> = (0..toplevels.n_items()).filter_map(|i| toplevels.item(i)).collect();
        let gone: Vec<Entry> = {
            let mut entries = self.0.entries.borrow_mut();
            let (kept, gone) =
                entries.drain(..).partition(|e| alive.iter().any(|w| w == e.window.upcast_ref::<glib::Object>()));
            *entries = kept;
            gone
        };
        if !gone.is_empty() {
            // Dropped outside the borrow: a `Viewer` going away may ask the registry.
            drop(gone);
            self.notify();
        }
    }

    pub fn is_open(&self, name: &str) -> bool {
        self.0.entries.borrow().iter().any(|e| e.name == name)
    }

    /// `name`'s viewer window, if one is open.
    pub fn window(&self, name: &str) -> Option<gtk::Window> {
        self.0.entries.borrow().iter().find(|e| e.name == name).map(|e| e.window.clone())
    }

    /// Presents `name`'s viewer window; false when none is open.
    pub fn present(&self, name: &str) -> bool {
        self.window(name).inspect(|w| w.present()).is_some()
    }

    /// Calls `f` after every add or remove; `f` returns false to be dropped (a closed PiKVMs window).
    pub fn connect_changed(&self, f: impl Fn() -> bool + 'static) {
        self.0.listeners.borrow_mut().push(Box::new(f));
    }

    fn notify(&self) {
        // Taken out while they run, so a listener may read the registry or add a listener.
        let listeners = self.0.listeners.take();
        let kept: Vec<Listener> = listeners.into_iter().filter(|f| f()).collect();
        let mut slot = self.0.listeners.borrow_mut();
        let added = std::mem::replace(&mut *slot, kept);
        slot.extend(added);
    }
}

/// Whether `window` has been destroyed (closing a window destroys it). It may still be referenced: GTK 4 emits `destroy`
/// only once the last reference goes, so this checks GTK's list of toplevel windows instead.
pub(crate) fn is_destroyed(window: &impl IsA<gtk::Window>) -> bool {
    let toplevels = gtk::Window::toplevels();
    let window = window.as_ref().upcast_ref::<glib::Object>();
    !(0..toplevels.n_items()).filter_map(|i| toplevels.item(i)).any(|w| w == *window)
}

/// Calls `f` once `window` is destroyed (closing a window destroys it), whoever still holds it. Holds only a weak
/// reference to the window.
pub(crate) fn on_destroyed(window: &impl IsA<gtk::Window>, f: impl FnOnce() + 'static) {
    let target = window.as_ref().downgrade();
    let f = RefCell::new(Some(f));
    let handler: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::default();
    let slot = handler.clone();
    let id = gtk::Window::toplevels().connect_items_changed(move |toplevels, _, removed, _| {
        if removed == 0 || target.upgrade().is_some_and(|w| !is_destroyed(&w)) {
            return;
        }
        if let Some(id) = slot.take() {
            toplevels.disconnect(id);
        }
        if let Some(f) = f.take() {
            f();
        }
    });
    *handler.borrow_mut() = Some(id);
}

/// Closes `windows` as Quit does. Each window's own close handling still runs, and may keep it open (a viewer asks
/// first during an upload).
pub fn close_windows(windows: &[gtk::Window]) {
    for w in windows {
        close_with_dialogs(w);
    }
}

/// Closes `window` after force-closing its open dialogs: libadwaita turns a window close into closing its dialog.
pub fn close_with_dialogs(window: &gtk::Window) {
    let visible = || {
        if let Some(w) = window.downcast_ref::<adw::ApplicationWindow>() {
            w.visible_dialog()
        } else if let Some(w) = window.downcast_ref::<adw::Window>() {
            w.visible_dialog()
        } else {
            None
        }
    };
    let mut last: Option<adw::Dialog> = None;
    while let Some(d) = visible() {
        // A dialog still shown after its force close would loop forever.
        if last.as_ref() == Some(&d) {
            break;
        }
        d.force_close();
        last = Some(d);
    }
    window.close();
}

/// Checks run by `tests/gtk_widgets.rs` on the main thread.
#[doc(hidden)]
pub mod widget_checks {
    use std::cell::Cell;

    use super::*;

    pub fn open_viewers_track_windows() {
        let viewers = OpenViewers::default();
        let changes = Rc::new(Cell::new(0));
        let counter = changes.clone();
        viewers.connect_changed(move || {
            counter.set(counter.get() + 1);
            true
        });
        let once = Rc::new(Cell::new(0));
        let counter = once.clone();
        viewers.connect_changed(move || {
            counter.set(counter.get() + 1);
            false
        });

        // A window that is never shown.
        let w = gtk::Window::new();
        let keep: Rc<dyn Any> = Rc::new(());
        let weak = Rc::downgrade(&keep);
        viewers.add("office-pikvm", &w, keep);
        assert!(weak.upgrade().is_some());
        assert!(!is_destroyed(&w));
        assert!(viewers.is_open("office-pikvm"));
        assert!(!viewers.is_open("lab-pikvm"));
        // `present` would show it; the lookup it uses is checked instead.
        assert_eq!(viewers.window("office-pikvm"), Some(w.clone()));
        assert_eq!(viewers.window("lab-pikvm"), None);
        assert!(!viewers.present("lab-pikvm"));
        assert_eq!(changes.get(), 1);
        assert_eq!(once.get(), 1);

        w.destroy();
        assert!(is_destroyed(&w));
        assert!(!viewers.is_open("office-pikvm"));
        assert_eq!(changes.get(), 2);
        assert_eq!(once.get(), 1);
        assert!(weak.upgrade().is_none());
    }
}
