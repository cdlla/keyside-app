//! The PiKVM-grey command bar: profile, stream status, the System/Keys/Text menus, full screen and disconnect.
//!
//! The window decides where the bar sits (under the header, or floating over the video in full screen) and
//! when it is revealed; this module only builds the widgets and reports what the user does with them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::gio;
use gtk::prelude::*;

use crate::ui::status::DotState;

/// Colours from kvmd's web UI (`web/share/css/vars.css`, the `--cs-navbar-*` values used by `navbar.css`).
/// The bar ignores the system light/dark theme, like PiKVM's navbar. The dot colours are kvmd's
/// `--cs-window-button-special-fg` (live) and `--cs-key-locked-bg` (failed); kvmd has no yellow, so
/// "starting" uses GNOME's palette yellow.
pub const CSS: &str = "\
@define-color pikvm_navbar_bg #202225;
@define-color pikvm_navbar_fg #c3c3c3;
@define-color pikvm_navbar_hovered_bg #1a1c1f;
@define-color pikvm_navbar_pressed_bg #171717;
@define-color pikvm_navbar_border #101010;
@define-color pikvm_accent #5b90bb;
@define-color pikvm_dot_live #009b48;
@define-color pikvm_dot_starting #e5a50a;
@define-color pikvm_dot_failed #a80000;
.pikvm-bar { background-color: @pikvm_navbar_bg; color: @pikvm_navbar_fg; min-height: 36px; }
.pikvm-bar.floating { border-radius: 0 0 8px 8px; margin: 0 8px 8px 8px; box-shadow: 0 2px 4px 0 rgba(0, 0, 0, 0.4); }
/* Only the bar's own widgets: the menu buttons' popovers are descendants and keep the default theme. */
.pikvm-bar .bar-name, .pikvm-bar .bar-text, .pikvm-bar menubutton.bar-item > button label { color: @pikvm_navbar_fg; }
.pikvm-bar .bar-text { padding: 0 8px; }
.pikvm-bar .bar-name { font-weight: bold; padding: 0 8px 0 12px; }
.pikvm-bar separator.bar-sep { background-color: @pikvm_navbar_border; min-width: 1px; margin: 0; }
.pikvm-bar button.bar-item, .pikvm-bar menubutton.bar-item > button {
  color: @pikvm_navbar_fg; background: none; box-shadow: none; border-radius: 0; min-height: 36px; padding: 0 12px;
}
.pikvm-bar button.bar-item:hover, .pikvm-bar menubutton.bar-item > button:hover { background-color: @pikvm_navbar_hovered_bg; }
.pikvm-bar button.bar-item:checked, .pikvm-bar menubutton.bar-item > button:checked {
  background-color: @pikvm_navbar_pressed_bg; box-shadow: inset 0 3px @pikvm_accent;
}
.pikvm-bar button.bar-item:disabled, .pikvm-bar menubutton.bar-item > button:disabled { color: alpha(@pikvm_navbar_fg, 0.4); }
.pikvm-bar.floating button.bar-end { border-radius: 0 0 8px 0; }
.pikvm-bar .dot { min-width: 8px; min-height: 8px; border-radius: 4px; margin-left: 4px; }
.pikvm-bar .dot.live { background-color: @pikvm_dot_live; }
.pikvm-bar .dot.starting { background-color: @pikvm_dot_starting; }
.pikvm-bar .dot.failed { background-color: @pikvm_dot_failed; }
";

type BoolCallbacks = Rc<RefCell<Vec<Box<dyn Fn(bool)>>>>;

fn emit(callbacks: &BoolCallbacks, value: bool) {
    for f in callbacks.borrow().iter() {
        f(value);
    }
}

pub struct CommandBar {
    revealer: gtk::Revealer,
    bar: gtk::CenterBox,
    pin: gtk::ToggleButton,
    dot: gtk::Box,
    status_label: gtk::Label,
    keys: gtk::MenuButton,
    text: gtk::MenuButton,
    activity_label: gtk::Label,
    stop_button: gtk::Button,
    fullscreen: gtk::Button,
    motion: gtk::EventControllerMotion,
    /// Set while `set_pinned` changes the toggle, so the change isn't reported as the user's.
    pin_updating: Rc<Cell<bool>>,
    pin_toggled: BoolCallbacks,
    menu_open: BoolCallbacks,
    pointer_on_bar: BoolCallbacks,
}

fn item_button(icons: &[&str], fallback: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::builder().tooltip_text(tooltip).css_classes(["bar-item"]).build();
    set_icon(&button, icons, fallback);
    button
}

/// Shows the first of `icons` the icon theme has, or `fallback` text: without the Adwaita icon theme (e.g. a
/// Homebrew GTK on macOS) only GTK's built-in icons exist.
fn set_icon(button: &impl IsA<gtk::Button>, icons: &[&str], fallback: &str) {
    let button = button.as_ref();
    let theme = gtk::IconTheme::for_display(&button.display());
    match icons.iter().find(|name| theme.has_icon(name)) {
        Some(name) => button.set_icon_name(name),
        None => button.set_label(fallback),
    }
}

const FULLSCREEN_ICONS: &[&str] = &["view-fullscreen-symbolic", "window-maximize-symbolic"];
// Without a restore icon, the full-screen icon (its tooltip still says "Leave full screen").
const RESTORE_ICONS: &[&str] = &["view-restore-symbolic", "view-fullscreen-symbolic"];

fn menu_button(label: &str, menu: &gio::MenuModel) -> gtk::MenuButton {
    let button = gtk::MenuButton::builder()
        .label(label)
        .menu_model(menu)
        .always_show_arrow(true)
        .css_classes(["bar-item"])
        .build();
    button.set_sensitive(menu.n_items() > 0);
    button
}

fn separator() -> gtk::Separator {
    gtk::Separator::builder().orientation(gtk::Orientation::Vertical).css_classes(["bar-sep"]).build()
}

impl CommandBar {
    pub fn new(profile_name: &str, system_menu: &gio::Menu) -> Rc<CommandBar> {
        let pin = gtk::ToggleButton::builder()
            .tooltip_text("Keep the bar shown in full screen")
            .css_classes(["bar-item"])
            .visible(false)
            .build();
        set_icon(&pin, &["view-pin-symbolic"], "📌");
        let name = gtk::Label::builder().label(profile_name).css_classes(["bar-name"]).build();
        let dot = gtk::Box::builder().valign(gtk::Align::Center).css_classes(["dot", "starting"]).build();
        let status_label = gtk::Label::builder().css_classes(["bar-text"]).visible(false).build();
        let start = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        start.append(&pin);
        start.append(&name);
        start.append(&dot);
        start.append(&status_label);
        start.append(&separator());

        let empty: gio::MenuModel = gio::Menu::new().upcast();
        let system = menu_button("System", system_menu.upcast_ref());
        let keys = menu_button("Keys", &empty);
        let text = menu_button("Text", &empty);
        let activity_label = gtk::Label::builder().css_classes(["bar-text"]).visible(false).build();
        let stop_button = gtk::Button::builder().label("Stop").css_classes(["bar-item"]).visible(false).build();
        let center = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        center.append(&system);
        center.append(&keys);
        center.append(&text);
        center.append(&activity_label);
        center.append(&stop_button);

        let fullscreen = item_button(FULLSCREEN_ICONS, "⤢", "Full screen");
        fullscreen.set_action_name(Some("win.fullscreen"));
        let disconnect = item_button(&["window-close-symbolic"], "✕", "Disconnect");
        disconnect.add_css_class("bar-end");
        disconnect.connect_clicked(|b| {
            if let Some(window) = b.root().and_downcast::<gtk::Window>() {
                window.close();
            }
        });
        let end = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        end.append(&separator());
        end.append(&fullscreen);
        end.append(&disconnect);

        let bar = gtk::CenterBox::builder().css_classes(["pikvm-bar"]).build();
        bar.set_start_widget(Some(&start));
        bar.set_center_widget(Some(&center));
        bar.set_end_widget(Some(&end));

        let revealer = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .reveal_child(true)
            .child(&bar)
            .build();

        let this = Rc::new(CommandBar {
            revealer,
            bar,
            pin,
            dot,
            status_label,
            keys,
            text,
            activity_label,
            stop_button,
            fullscreen,
            motion: gtk::EventControllerMotion::new(),
            pin_updating: Rc::new(Cell::new(false)),
            pin_toggled: Rc::default(),
            menu_open: Rc::default(),
            pointer_on_bar: Rc::default(),
        });

        {
            let (updating, callbacks) = (this.pin_updating.clone(), this.pin_toggled.clone());
            this.pin.connect_toggled(move |b| {
                if !updating.get() {
                    emit(&callbacks, b.is_active());
                }
            });
        }

        // Reports true when the first of the bar's popovers opens and false when the last one closes.
        let open = Rc::new(Cell::new(0u32));
        for button in [&system, &this.keys, &this.text] {
            let (open, callbacks) = (open.clone(), this.menu_open.clone());
            button.connect_active_notify(move |b| {
                let before = open.get();
                let after = if b.is_active() { before + 1 } else { before.saturating_sub(1) };
                open.set(after);
                if (before == 0) != (after == 0) {
                    emit(&callbacks, after > 0);
                }
            });
        }

        let motion = this.motion.clone();
        {
            let callbacks = this.pointer_on_bar.clone();
            motion.connect_enter(move |_, _, _| emit(&callbacks, true));
        }
        {
            let callbacks = this.pointer_on_bar.clone();
            motion.connect_leave(move |_| emit(&callbacks, false));
        }
        this.bar.add_controller(motion);

        this
    }

    /// The bar wrapped in a slide-down revealer.
    pub fn widget(&self) -> &gtk::Revealer {
        &self.revealer
    }

    /// The stream text next to the profile name (empty hides it) and the dot's colour.
    pub fn set_stream_status(&self, text: &str, dot: DotState) {
        self.status_label.set_label(text);
        self.status_label.set_visible(!text.is_empty());
        let class = match dot {
            DotState::Live => "live",
            DotState::Starting => "starting",
            DotState::Failed => "failed",
        };
        self.dot.set_css_classes(&["dot", class]);
        let tooltip = match dot {
            DotState::Live => "Stream live",
            DotState::Starting => "Stream starting",
            DotState::Failed => "Stream failed",
        };
        self.dot.set_tooltip_text(Some(tooltip));
    }

    pub fn set_keys_menu(&self, menu: &gio::MenuModel) {
        self.keys.set_menu_model(Some(menu));
        self.keys.set_sensitive(menu.n_items() > 0);
    }

    pub fn set_text_menu(&self, menu: &gio::MenuModel) {
        self.text.set_menu_model(Some(menu));
        self.text.set_sensitive(menu.n_items() > 0);
    }

    /// The pin toggle is only offered in full screen.
    pub fn set_pin_visible(&self, on: bool) {
        self.pin.set_visible(on);
    }

    /// Sets the pin toggle without reporting it through `on_pin_toggled`.
    pub fn set_pinned(&self, on: bool) {
        self.pin_updating.set(true);
        self.pin.set_active(on);
        self.pin_updating.set(false);
    }

    /// Calls `f` when the user toggles the pin.
    pub fn on_pin_toggled(&self, f: impl Fn(bool) + 'static) {
        self.pin_toggled.borrow_mut().push(Box::new(f));
    }

    /// Shows `text` (e.g. "Typing…") with an optional Stop button, or hides both for `None`.
    pub fn set_activity(&self, text: Option<&str>, stoppable: bool) {
        self.activity_label.set_label(text.unwrap_or_default());
        self.activity_label.set_visible(text.is_some());
        self.stop_button.set_visible(text.is_some() && stoppable);
    }

    /// Calls `f` when the activity's Stop button is pressed.
    pub fn on_stop(&self, f: impl Fn() + 'static) {
        self.stop_button.connect_clicked(move |_| f());
    }

    /// Fires true when any bar popover opens and false when the last one closes.
    pub fn on_menu_open_changed(&self, f: impl Fn(bool) + 'static) {
        self.menu_open.borrow_mut().push(Box::new(f));
    }

    /// Fires true when the pointer enters the bar and false when it leaves.
    pub fn on_pointer_on_bar(&self, f: impl Fn(bool) + 'static) {
        self.pointer_on_bar.borrow_mut().push(Box::new(f));
    }

    /// Whether the pointer is over the bar now, as GTK's crossing tracking sees it.
    pub fn contains_pointer(&self) -> bool {
        self.motion.contains_pointer()
    }

    /// Floating look (full screen): rounded bottom corners and a shadow; the full-screen button offers to leave.
    pub fn set_floating(&self, on: bool) {
        if on {
            self.bar.add_css_class("floating");
        } else {
            self.bar.remove_css_class("floating");
        }
        let (icons, fallback, tooltip) =
            if on { (RESTORE_ICONS, "⤡", "Leave full screen") } else { (FULLSCREEN_ICONS, "⤢", "Full screen") };
        set_icon(&self.fullscreen, icons, fallback);
        self.fullscreen.set_tooltip_text(Some(tooltip));
    }
}

#[cfg(test)]
mod tests {
    use gtk::gio;

    use super::*;

    /// GTK on macOS only works on the process's main thread, which libtest never runs tests on.
    #[cfg(target_os = "macos")]
    fn on_main_thread() -> bool {
        unsafe extern "C" {
            fn pthread_main_np() -> std::ffi::c_int;
        }
        // SAFETY: takes no arguments and only reports whether the calling thread is the main thread.
        unsafe { pthread_main_np() == 1 }
    }

    #[cfg(not(target_os = "macos"))]
    fn on_main_thread() -> bool {
        true
    }

    #[test]
    fn bar_builds_and_shows_activity() {
        if !on_main_thread() {
            eprintln!("skipping bar_builds_and_shows_activity: GTK needs the main thread on this platform");
            return;
        }
        if gtk::init().is_err() {
            eprintln!("skipping bar_builds_and_shows_activity: GTK could not initialise (no display?)");
            return;
        }
        let bar = CommandBar::new("work", &gio::Menu::new());
        assert!(!bar.activity_label.is_visible());
        bar.set_activity(Some("Typing…"), false);
        assert!(bar.activity_label.is_visible());
        assert_eq!(bar.activity_label.label(), "Typing…");
        assert!(!bar.stop_button.is_visible());
        bar.set_activity(None, false);
        assert!(!bar.activity_label.is_visible());
        bar.set_pin_visible(true);
        assert!(bar.pin.is_visible());
        bar.set_pin_visible(false);
        assert!(!bar.pin.is_visible());
    }
}
