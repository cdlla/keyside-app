//! The on-screen keyboard: a keyboard for the remote machine, for where there is no real one at hand (a tablet).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::glib;
use kvmd_client::hid::tracker::{Latch, PressedTracker};

use crate::ui::icons;
use crate::ui::touch::Point;

mod attach;
mod fingers;
mod keys;

pub(crate) use attach::attach;
use keys::Key;

/// Uses the command bar's colours (`ui::bar::CSS`).
pub const CSS: &str = "\
.onscreen-keyboard { background-color: @pikvm_navbar_bg; }
.onscreen-keyboard .key {
  background-color: #3d4046; color: #f0f0f0; border-radius: 6px; margin: 2px; padding: 0; font-size: 15px;
}
.onscreen-keyboard .key.special { background-color: #2e3136; color: @pikvm_navbar_fg; font-size: 12px; }
.onscreen-keyboard .key.down { background-color: #6b707a; color: #ffffff; }
.onscreen-keyboard .key.once { box-shadow: inset 0 0 0 2px @pikvm_accent; color: #ffffff; }
.onscreen-keyboard .key.on { background-color: @pikvm_accent; color: #ffffff; }
";

/// How a key looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Look {
    #[default]
    Up,
    /// Pressed.
    Down,
    /// Held for the next key.
    Once,
    /// Held until it is tapped again; or Caps Lock, on.
    On,
}

impl Look {
    fn of(key: &Key, tracker: &PressedTracker, caps_lock: bool) -> Look {
        match key.code.and_then(|code| tracker.latch(code)) {
            Some(Latch::None) => Look::Down,
            Some(Latch::Once) => Look::Once,
            Some(Latch::Locked) => Look::On,
            None if caps_lock && key.code == Some("CapsLock") => Look::On,
            None => Look::Up,
        }
    }

    fn css_class(self) -> Option<&'static str> {
        match self {
            Look::Up => None,
            Look::Down => Some("down"),
            Look::Once => Some("once"),
            Look::On => Some("on"),
        }
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Board {
        /// In the order of `keys::all`.
        pub keys: RefCell<Vec<gtk::Widget>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Board {
        const NAME: &'static str = "KeysideOnscreenKeyboard";
        type Type = super::Board;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Board {
        fn dispose(&self) {
            for key in self.keys.take() {
                key.unparent();
            }
        }
    }

    impl WidgetImpl for Board {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let (narrowest, wide) = keys::WIDTHS;
            match orientation {
                gtk::Orientation::Horizontal => (narrowest, wide, -1, -1),
                _ => {
                    let height = keys::height(if for_size < 0 { narrowest } else { for_size });
                    (height, height, -1, -1)
                }
            }
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let spaces = keys::spaces(f64::from(width), f64::from(height));
            for (key, (_, s)) in self.keys.borrow().iter().zip(spaces) {
                // Every edge on a whole pixel, so that the gaps between the keys are the same.
                let (left, top) = (s.x.round() as i32, s.y.round() as i32);
                let (right, bottom) = ((s.x + s.w).round() as i32, (s.y + s.h).round() as i32);
                // GTK wants every child measured before it is given its place.
                let _ = key.measure(gtk::Orientation::Horizontal, -1);
                key.size_allocate(&gtk::Allocation::new(left, top, right - left, bottom - top), -1);
            }
        }
    }
}

glib::wrapper! {
    /// Shows the keys.
    pub struct Board(ObjectSubclass<imp::Board>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

/// What a key has on it.
fn cap(key: &Key) -> gtk::Widget {
    if key.code.is_none() {
        return gtk::Image::from_icon_name(icons::KEYBOARD_HIDE).upcast();
    }
    let label = gtk::Label::builder().ellipsize(gtk::pango::EllipsizeMode::End).build();
    match key.shifted {
        Some(shifted) if !shifted.is_empty() => {
            let (shifted, plain) = (glib::markup_escape_text(shifted), glib::markup_escape_text(key.label));
            label.set_justify(gtk::Justification::Center);
            label.set_markup(&format!("<span size=\"80%\" alpha=\"70%\">{shifted}</span>\n{plain}"));
        }
        _ => label.set_label(key.label),
    }
    label.upcast()
}

type Callback = Box<dyn Fn()>;

pub struct Keyboard {
    board: Board,
    /// How each key looks now, in the order of `keys::all`.
    looks: RefCell<Vec<Look>>,
    /// Shows what is held now.
    refresh: RefCell<Option<Callback>>,
    refresh_pending: Cell<bool>,
}

impl Keyboard {
    /// Hidden.
    pub fn new() -> Rc<Keyboard> {
        let board: Board = glib::Object::new();
        board.add_css_class("onscreen-keyboard");
        board.set_visible(false);
        let caps: Vec<gtk::Widget> = keys::all()
            .map(|key| {
                let cap = cap(key);
                cap.add_css_class("key");
                if key.special {
                    cap.add_css_class("special");
                }
                // Fingers are the board's business.
                cap.set_can_target(false);
                cap.set_parent(&board);
                cap
            })
            .collect();
        let looks = RefCell::new(vec![Look::Up; caps.len()]);
        board.imp().keys.replace(caps);
        Rc::new(Keyboard { board, looks, refresh: RefCell::default(), refresh_pending: Cell::new(false) })
    }

    pub fn widget(&self) -> &Board {
        &self.board
    }

    /// The key at a point of the widget.
    fn key_at(&self, p: Point) -> Option<&'static Key> {
        keys::at(p, f64::from(self.board.width()), f64::from(self.board.height()))
    }

    /// Lights the keys that are held, and Caps Lock while it's on.
    fn show(&self, tracker: &PressedTracker, caps_lock: bool) {
        let caps = self.board.imp().keys.borrow();
        let mut looks = self.looks.borrow_mut();
        for ((key, cap), look) in keys::all().zip(caps.iter()).zip(looks.iter_mut()) {
            let now = Look::of(key, tracker, caps_lock);
            let before = std::mem::replace(look, now);
            if before != now {
                if let Some(class) = before.css_class() {
                    cap.remove_css_class(class);
                }
                if let Some(class) = now.css_class() {
                    cap.add_css_class(class);
                }
            }
        }
    }

    /// Something may have changed which keys are held: shows it soon. Not at once, since whatever is changing them
    /// may not be done.
    pub fn keys_changed(self: &Rc<Self>) {
        if !self.board.is_visible() || self.refresh_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        // Before the next frame is drawn.
        glib::idle_add_local_full(glib::Priority::DEFAULT, move || {
            if let Some(this) = weak.upgrade() {
                this.refresh_pending.set(false);
                if let Some(refresh) = &*this.refresh.borrow() {
                    refresh();
                }
            }
            glib::ControlFlow::Break
        });
    }

    /// `f` shows which keys are held.
    fn on_refresh(&self, f: impl Fn() + 'static) {
        self.refresh.replace(Some(Box::new(f)));
    }
}

/// GTK widget checks, run by the `gtk_widgets` test binary.
#[doc(hidden)]
pub mod widget_checks {
    use super::*;

    fn cap_of(keyboard: &Keyboard, code: &str) -> gtk::Widget {
        let i = keys::all().position(|k| k.code == Some(code)).expect("a key");
        keyboard.board.imp().keys.borrow()[i].clone()
    }

    pub fn onscreen_keyboard_lays_out_its_keys() {
        let keyboard = Keyboard::new();
        assert!(!keyboard.board.is_visible(), "hidden until it's asked for");
        keyboard.board.set_visible(true);
        for width in [keys::WIDTHS.0, 800, 1280, 2560] {
            let (height, natural, _, _) = keyboard.board.measure(gtk::Orientation::Vertical, width);
            assert_eq!(height, natural);
            keyboard.board.allocate(width, height, -1, None);
            for (key, cap) in keys::all().zip(keyboard.board.imp().keys.borrow().iter()) {
                let bounds = cap.compute_bounds(&keyboard.board).expect("same tree");
                let middle = bounds.center();
                let at = Point::new(f64::from(middle.x()), f64::from(middle.y()));
                assert_eq!(keyboard.key_at(at), Some(key), "{width} wide");
                assert!(bounds.width() > 8.0 && bounds.height() > 8.0, "{key:?} has {bounds:?}");
            }
        }
    }

    pub fn onscreen_keyboard_lights_held_keys() {
        let keyboard = Keyboard::new();
        let mut tracker = PressedTracker::new();
        tracker.key("ControlLeft", true);
        tracker.set_latch("ControlLeft", Latch::Once);
        tracker.key("ShiftLeft", true);
        tracker.set_latch("ShiftLeft", Latch::Locked);
        tracker.key("KeyA", true);
        keyboard.show(&tracker, true);
        for (code, class) in [("ControlLeft", "once"), ("ShiftLeft", "on"), ("KeyA", "down"), ("CapsLock", "on")] {
            assert!(cap_of(&keyboard, code).has_css_class(class), "{code}");
        }
        tracker.release_all();
        keyboard.show(&tracker, false);
        for cap in keyboard.board.imp().keys.borrow().iter() {
            assert!(!["once", "on", "down"].iter().any(|class| cap.has_css_class(class)));
        }
    }
}
