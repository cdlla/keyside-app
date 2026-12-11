//! The PiKVM-grey command bar: profile, stream status, the System/Keys/Text menus, the device menus
//! (Power/Drive/GPIO), the speaker and microphone toggles, full screen and disconnect.
//!
//! The window decides where the bar sits (under the header, or floating over the video in full screen) and
//! when it is revealed; this module only builds the widgets and reports what the user does with them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::gio;
use gtk::prelude::*;

use crate::profiles::BarPosition;
use crate::ui::audio_ui::{AudioButtons, ButtonLook};
use crate::ui::device::{DeviceView, ItemState};
use crate::ui::icons;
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
.pikvm-bar { background-color: @pikvm_navbar_bg; color: @pikvm_navbar_fg; min-height: 36px; min-width: 36px; }
/* Floating (full screen): rounded on the side facing the picture, with room for the shadow. */
.pikvm-bar.floating { box-shadow: 0 2px 4px 0 rgba(0, 0, 0, 0.4); }
.pikvm-bar.floating.top { border-radius: 0 0 8px 8px; margin: 0 8px 8px 8px; }
.pikvm-bar.floating.bottom { border-radius: 8px 8px 0 0; margin: 8px 8px 0 8px; }
.pikvm-bar.floating.left { border-radius: 0 8px 8px 0; margin: 8px 8px 8px 0; }
.pikvm-bar.floating.right { border-radius: 8px 0 0 8px; margin: 8px 0 8px 8px; }
/* Only the bar's own widgets: the menu buttons' popovers are descendants and keep the default theme. */
.pikvm-bar .bar-name, .pikvm-bar .bar-text, .pikvm-bar menubutton.bar-item > button label { color: @pikvm_navbar_fg; }
.pikvm-bar spinner.bar-spinner { color: @pikvm_navbar_fg; margin: 8px 0; }
.pikvm-bar .bar-text { padding: 0 8px; }
.pikvm-bar .bar-name { font-weight: bold; padding: 0 8px 0 12px; }
.pikvm-bar separator.bar-sep { background-color: @pikvm_navbar_border; min-width: 1px; min-height: 1px; margin: 0; }
.pikvm-bar button.bar-item, .pikvm-bar menubutton.bar-item > button {
  color: @pikvm_navbar_fg; background: none; box-shadow: none; border-radius: 0; min-height: 36px; padding: 0 12px;
}
.pikvm-bar.left button.bar-item, .pikvm-bar.left menubutton.bar-item > button,
.pikvm-bar.right button.bar-item, .pikvm-bar.right menubutton.bar-item > button { min-width: 36px; padding: 0; }
.pikvm-bar button.bar-item:hover, .pikvm-bar menubutton.bar-item > button:hover { background-color: @pikvm_navbar_hovered_bg; }
.pikvm-bar button.bar-item:checked, .pikvm-bar menubutton.bar-item > button:checked {
  background-color: @pikvm_navbar_pressed_bg; box-shadow: inset 0 3px @pikvm_accent;
}
.pikvm-bar button.bar-item:disabled, .pikvm-bar menubutton.bar-item > button:disabled { color: alpha(@pikvm_navbar_fg, 0.4); }
/* The last item sits in the floating bar's rounded corner. */
.pikvm-bar.floating.top button.bar-end, .pikvm-bar.floating.left button.bar-end { border-radius: 0 0 8px 0; }
.pikvm-bar.floating.bottom button.bar-end { border-radius: 0 8px 0 0; }
.pikvm-bar.floating.right button.bar-end { border-radius: 0 0 0 8px; }
.pikvm-bar button.bar-item.mic-live { background-color: @pikvm_dot_failed; color: #ffffff; }
.pikvm-bar .dot { min-width: 8px; min-height: 8px; border-radius: 4px; margin-left: 4px; }
.pikvm-bar.left .dot, .pikvm-bar.right .dot { margin: 10px 0; }
.pikvm-bar .dot.live { background-color: @pikvm_dot_live; }
.pikvm-bar .dot.starting { background-color: @pikvm_dot_starting; }
.pikvm-bar .dot.failed { background-color: @pikvm_dot_failed; }
/* The tablet tabs at the centre of the bar's edge (full screen, bar hidden): a tap on one shows the bar, on the
   other the on-screen keyboard. */
.pikvm-bar-tabs button {
  background: alpha(@pikvm_navbar_fg, 0.6); color: @pikvm_navbar_bg; box-shadow: none; border: none; padding: 0;
  margin: 0; min-width: 48px; min-height: 16px; border-radius: 0 0 8px 8px; -gtk-icon-size: 12px;
}
.pikvm-bar-tabs.bottom button { border-radius: 8px 8px 0 0; }
.pikvm-bar-tabs.left button, .pikvm-bar-tabs.right button { min-width: 16px; min-height: 48px; }
.pikvm-bar-tabs.left button { border-radius: 0 8px 8px 0; }
.pikvm-bar-tabs.right button { border-radius: 8px 0 0 8px; }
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
    /// The start, centre and end groups, which follow the bar's orientation.
    groups: [gtk::Box; 3],
    separators: [gtk::Separator; 2],
    pin: gtk::ToggleButton,
    name: gtk::Label,
    dot: gtk::Box,
    status_label: gtk::Label,
    system: gtk::MenuButton,
    keys: gtk::MenuButton,
    /// The Text menu's button; `pub(crate)` for `ui::text::widget_checks`.
    pub(crate) text: gtk::MenuButton,
    power: gtk::MenuButton,
    drive: gtk::MenuButton,
    gpio: gtk::MenuButton,
    /// How Power, Drive and GPIO show (`set_device_items`), kept so `set_position` can redo their tooltips.
    device_items: RefCell<[ItemState; 3]>,
    activity_label: gtk::Label,
    activity_spinner: gtk::Spinner,
    stop_button: gtk::Button,
    /// Mute toggle for the WebRTC sound; `set_audio_buttons` alone decides how it shows.
    speaker: gtk::ToggleButton,
    /// Sends the microphone; `set_audio_buttons` alone decides how it shows.
    mic: gtk::ToggleButton,
    /// Shows the on-screen keyboard, offered once touch is in play (`set_touch_visible`).
    keyboard: gtk::ToggleButton,
    /// Touchpad mode, offered like the keyboard.
    touchpad: gtk::ToggleButton,
    fullscreen: gtk::Button,
    profile_name: String,
    position: Cell<BarPosition>,
    stream_text: RefCell<String>,
    dot_state: Cell<DotState>,
    activity: RefCell<Option<String>>,
    stoppable: Cell<bool>,
    /// Set while `set_pinned` changes the toggle, so the change isn't reported as the user's.
    pin_updating: Rc<Cell<bool>>,
    pin_toggled: BoolCallbacks,
    /// Set while `set_audio_buttons` changes the toggles, so the change isn't reported as the user's.
    audio_updating: Rc<Cell<bool>>,
    mute_toggled: BoolCallbacks,
    mic_toggled: BoolCallbacks,
    menu_open: BoolCallbacks,
    pointer_on_bar: BoolCallbacks,
}

fn item_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::builder().tooltip_text(tooltip).css_classes(["bar-item"]).build();
    set_icon(&button, icon);
    button
}

/// Shows one of the app's own icons (`ui::icons`), which every platform has.
fn set_icon(button: &impl IsA<gtk::Button>, icon: &str) {
    button.as_ref().set_icon_name(icon);
}

/// How a menu button looks on a horizontal bar (its word) and on a vertical one (an icon).
struct MenuLook {
    label: &'static str,
    icon: &'static str,
}

const SYSTEM_LOOK: MenuLook = MenuLook { label: "System", icon: icons::SYSTEM };
const KEYS_LOOK: MenuLook = MenuLook { label: "Keys", icon: icons::KEYS };
const TEXT_LOOK: MenuLook = MenuLook { label: "Text", icon: icons::TEXT };
const POWER_LOOK: MenuLook = MenuLook { label: "Power", icon: icons::POWER };
const DRIVE_LOOK: MenuLook = MenuLook { label: "Drive", icon: icons::DRIVE };
const GPIO_LOOK: MenuLook = MenuLook { label: "GPIO", icon: icons::GPIO };
/// The looks of `CommandBar::menu_buttons`, in the same order.
const MENU_LOOKS: [&MenuLook; 6] = [&SYSTEM_LOOK, &KEYS_LOOK, &TEXT_LOOK, &POWER_LOOK, &DRIVE_LOOK, &GPIO_LOOK];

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

fn apply_menu_look(button: &gtk::MenuButton, look: &MenuLook, vertical: bool) {
    if vertical {
        button.set_icon_name(look.icon);
        button.set_always_show_arrow(false);
        button.set_tooltip_text(Some(look.label));
    } else {
        button.set_label(look.label);
        button.set_always_show_arrow(true);
        button.set_tooltip_text(None);
    }
}

fn separator() -> gtk::Separator {
    gtk::Separator::builder().orientation(gtk::Orientation::Vertical).css_classes(["bar-sep"]).build()
}

fn dot_class(dot: DotState) -> &'static str {
    match dot {
        DotState::Live => "live",
        DotState::Starting => "starting",
        DotState::Failed => "failed",
    }
}

fn dot_description(dot: DotState) -> &'static str {
    match dot {
        DotState::Live => "Stream live",
        DotState::Starting => "Stream starting",
        DotState::Failed => "Stream failed",
    }
}

impl CommandBar {
    pub fn new(profile_name: &str, system_menu: &gio::Menu) -> Rc<CommandBar> {
        let pin = gtk::ToggleButton::builder()
            .tooltip_text("Keep the bar shown in full screen")
            .css_classes(["bar-item"])
            .visible(false)
            .build();
        set_icon(&pin, icons::PIN);
        let name = gtk::Label::builder().label(profile_name).css_classes(["bar-name"]).build();
        let dot = gtk::Box::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .css_classes(["dot", "starting"])
            .build();
        let status_label = gtk::Label::builder().css_classes(["bar-text"]).visible(false).build();
        let separators = [separator(), separator()];
        let start = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        start.append(&pin);
        start.append(&name);
        start.append(&dot);
        start.append(&status_label);
        start.append(&separators[0]);

        let empty: gio::MenuModel = gio::Menu::new().upcast();
        let system = menu_button("System", system_menu.upcast_ref());
        let keys = menu_button("Keys", &empty);
        let text = menu_button("Text", &empty);
        // Hidden until the device reports the feature; `set_device_items` alone decides visibility and sensitivity.
        let power = menu_button("Power", &empty);
        let drive = menu_button("Drive", &empty);
        let gpio = menu_button("GPIO", &empty);
        for b in [&power, &drive, &gpio] {
            b.set_visible(false);
        }
        let activity_label = gtk::Label::builder().css_classes(["bar-text"]).visible(false).build();
        let activity_spinner = gtk::Spinner::builder().css_classes(["bar-spinner"]).visible(false).build();
        let stop_button = gtk::Button::builder().label("Stop").css_classes(["bar-item"]).visible(false).build();
        let center = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        center.append(&system);
        center.append(&keys);
        center.append(&text);
        center.append(&power);
        center.append(&drive);
        center.append(&gpio);
        center.append(&activity_label);
        center.append(&activity_spinner);
        center.append(&stop_button);

        let fullscreen = item_button(icons::FULLSCREEN, "Full screen");
        fullscreen.set_action_name(Some("win.fullscreen"));
        let disconnect = item_button(icons::DISCONNECT, "Disconnect");
        disconnect.add_css_class("bar-end");
        disconnect.connect_clicked(|b| {
            if let Some(window) = b.root().and_downcast::<gtk::Window>() {
                window.close();
            }
        });
        // Hidden until a live WebRTC leg; `set_audio_buttons` alone decides how they show.
        let speaker = gtk::ToggleButton::builder().css_classes(["bar-item"]).visible(false).build();
        set_icon(&speaker, icons::SPEAKER);
        let mic = gtk::ToggleButton::builder().css_classes(["bar-item"]).visible(false).build();
        set_icon(&mic, icons::MIC);
        let touchpad = gtk::ToggleButton::builder()
            .tooltip_text("Use the screen as a touchpad")
            .css_classes(["bar-item"])
            .visible(false)
            .build();
        set_icon(&touchpad, icons::TOUCHPAD);
        let keyboard = gtk::ToggleButton::builder()
            .tooltip_text("On-screen keyboard")
            .css_classes(["bar-item"])
            .action_name("win.keyboard")
            .visible(false)
            .build();
        set_icon(&keyboard, icons::KEYBOARD);
        let end = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        end.append(&keyboard);
        end.append(&touchpad);
        end.append(&speaker);
        end.append(&mic);
        end.append(&separators[1]);
        end.append(&fullscreen);
        end.append(&disconnect);

        let bar = gtk::CenterBox::builder().css_classes(["pikvm-bar"]).build();
        bar.set_start_widget(Some(&start));
        bar.set_center_widget(Some(&center));
        bar.set_end_widget(Some(&end));

        let revealer = gtk::Revealer::builder().reveal_child(true).child(&bar).build();

        let this = Rc::new(CommandBar {
            revealer,
            bar,
            groups: [start, center, end],
            separators,
            pin,
            name,
            dot,
            status_label,
            system,
            keys,
            text,
            power,
            drive,
            gpio,
            device_items: RefCell::new([ItemState::Hidden, ItemState::Hidden, ItemState::Hidden]),
            activity_label,
            activity_spinner,
            stop_button,
            speaker,
            mic,
            keyboard,
            touchpad,
            fullscreen,
            profile_name: profile_name.to_owned(),
            position: Cell::new(BarPosition::Top),
            stream_text: RefCell::default(),
            dot_state: Cell::new(DotState::Starting),
            activity: RefCell::default(),
            stoppable: Cell::new(false),
            pin_updating: Rc::new(Cell::new(false)),
            pin_toggled: Rc::default(),
            audio_updating: Rc::new(Cell::new(false)),
            mute_toggled: Rc::default(),
            mic_toggled: Rc::default(),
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

        for (button, callbacks) in [(&this.speaker, &this.mute_toggled), (&this.mic, &this.mic_toggled)] {
            let (updating, callbacks) = (this.audio_updating.clone(), callbacks.clone());
            button.connect_toggled(move |b| {
                if !updating.get() {
                    emit(&callbacks, b.is_active());
                }
            });
        }

        // Reports true when the first of the bar's popovers opens and false when the last one closes. It looks at
        // all the menu buttons each time rather than counting, so a popover closed by a reparent can't leave it
        // stuck.
        let any_open = Rc::new(Cell::new(false));
        let buttons = this.menu_buttons().map(|b| b.downgrade());
        for button in this.menu_buttons() {
            let (any_open, callbacks, buttons) = (any_open.clone(), this.menu_open.clone(), buttons.clone());
            button.connect_active_notify(move |_| {
                let now = buttons.iter().any(|b| b.upgrade().is_some_and(|b| b.is_active()));
                if any_open.replace(now) != now {
                    emit(&callbacks, now);
                }
            });
        }

        let motion = gtk::EventControllerMotion::new();
        {
            let callbacks = this.pointer_on_bar.clone();
            motion.connect_enter(move |_, _, _| emit(&callbacks, true));
        }
        {
            // Motion too, not only enter: if GTK's crossing state went stale (it can still count the pointer as
            // inside after a reparent or a popover closing), a real entry sends no enter, but motion still comes.
            let callbacks = this.pointer_on_bar.clone();
            motion.connect_motion(move |_, _, _| emit(&callbacks, true));
        }
        {
            let callbacks = this.pointer_on_bar.clone();
            motion.connect_leave(move |_| emit(&callbacks, false));
        }
        this.bar.add_controller(motion);

        this.set_position(BarPosition::Top);
        this
    }

    /// The bar wrapped in a revealer that slides in from the bar's edge.
    pub fn widget(&self) -> &gtk::Revealer {
        &self.revealer
    }

    /// Lays the bar out for `pos`: a row of words for top and bottom, a column of icons for left and right, with
    /// menus opening towards the picture and the revealer sliding in from that edge.
    pub fn set_position(&self, pos: BarPosition) {
        self.position.set(pos);
        let vertical = pos.is_vertical();
        let orientation = if vertical { gtk::Orientation::Vertical } else { gtk::Orientation::Horizontal };
        self.bar.set_orientation(orientation);
        for group in &self.groups {
            group.set_orientation(orientation);
        }
        let across = if vertical { gtk::Orientation::Horizontal } else { gtk::Orientation::Vertical };
        for sep in &self.separators {
            sep.set_orientation(across);
        }
        for side in BarPosition::ALL {
            self.bar.remove_css_class(side.as_str());
        }
        self.bar.add_css_class(pos.as_str());

        let (direction, transition) = match pos {
            BarPosition::Top => (gtk::ArrowType::Down, gtk::RevealerTransitionType::SlideDown),
            BarPosition::Bottom => (gtk::ArrowType::Up, gtk::RevealerTransitionType::SlideUp),
            BarPosition::Left => (gtk::ArrowType::Right, gtk::RevealerTransitionType::SlideRight),
            BarPosition::Right => (gtk::ArrowType::Left, gtk::RevealerTransitionType::SlideLeft),
        };
        self.revealer.set_transition_type(transition);
        for (button, look) in self.menu_buttons().into_iter().zip(MENU_LOOKS) {
            // `direction` first: it resets the arrow, which `apply_menu_look` may then replace with an icon.
            button.set_direction(direction);
            apply_menu_look(button, look, vertical);
        }
        if vertical {
            set_icon(&self.stop_button, icons::STOP);
            self.stop_button.set_tooltip_text(Some("Stop"));
        } else {
            self.stop_button.set_label("Stop");
            self.stop_button.set_tooltip_text(None);
        }
        self.name.set_visible(!vertical);
        self.refresh_device_items();
        self.refresh_status();
        self.refresh_activity();
    }

    /// The stream text next to the profile name (empty hides it) and the dot's colour.
    pub fn set_stream_status(&self, text: &str, dot: DotState) {
        self.stream_text.replace(text.to_owned());
        self.dot_state.set(dot);
        self.refresh_status();
    }

    fn refresh_status(&self) {
        let vertical = self.position.get().is_vertical();
        let text = self.stream_text.borrow();
        let dot = self.dot_state.get();
        self.status_label.set_label(&text);
        self.status_label.set_visible(!vertical && !text.is_empty());
        self.dot.set_css_classes(&["dot", dot_class(dot)]);
        let tooltip = if vertical {
            // The vertical bar has no labels: the dot names the profile and the stream.
            let detail = if text.is_empty() { dot_description(dot) } else { text.as_str() };
            format!("{} — {detail}", self.profile_name)
        } else {
            dot_description(dot).to_owned()
        };
        self.dot.set_tooltip_text(Some(&tooltip));
    }

    pub fn set_keys_menu(&self, menu: &gio::MenuModel) {
        self.keys.set_menu_model(Some(menu));
        self.keys.set_sensitive(menu.n_items() > 0);
    }

    pub fn set_text_menu(&self, menu: &gio::MenuModel) {
        self.text.set_menu_model(Some(menu));
        self.text.set_sensitive(menu.n_items() > 0);
    }

    /// Every menu button, in bar order; `MENU_LOOKS` has their looks. All of them feed `on_menu_open_changed`.
    fn menu_buttons(&self) -> [&gtk::MenuButton; 6] {
        [&self.system, &self.keys, &self.text, &self.power, &self.drive, &self.gpio]
    }

    /// Shows, greys out (with the reason as tooltip) or hides Power, Drive and GPIO. The only place that sets
    /// their visibility and sensitivity.
    pub fn set_device_items(&self, v: &DeviceView) {
        self.device_items.replace([v.power.clone(), v.drive.clone(), v.gpio.clone()]);
        self.refresh_device_items();
    }

    fn refresh_device_items(&self) {
        let vertical = self.position.get().is_vertical();
        let items = self.device_items.borrow();
        let buttons = [(&self.power, &POWER_LOOK), (&self.drive, &DRIVE_LOOK), (&self.gpio, &GPIO_LOOK)];
        for ((button, look), state) in buttons.into_iter().zip(items.iter()) {
            if *state == ItemState::Hidden {
                // Close an open menu first: `any_open` then doesn't depend on GTK closing it on unmap.
                button.popdown();
            }
            button.set_visible(*state != ItemState::Hidden);
            button.set_sensitive(*state == ItemState::Enabled);
            let tooltip = match state {
                ItemState::Disabled(reason) if vertical => Some(format!("{} — {reason}", look.label)),
                ItemState::Disabled(reason) => Some((*reason).to_owned()),
                _ if vertical => Some(look.label.to_owned()),
                _ => None,
            };
            button.set_tooltip_text(tooltip.as_deref());
        }
    }

    /// The Power menu's items. Leaves its sensitivity to `set_device_items`.
    pub fn set_power_menu(&self, m: &gio::MenuModel) {
        self.power.set_menu_model(Some(m));
    }

    /// The Drive menu's items. Leaves its sensitivity to `set_device_items`.
    pub fn set_drive_menu(&self, m: &gio::MenuModel) {
        self.drive.set_menu_model(Some(m));
    }

    /// GPIO's own popover (not a menu model). Leaves its sensitivity to `set_device_items`.
    pub fn set_gpio_popover(&self, p: &gtk::Popover) {
        self.gpio.set_popover(Some(p));
    }

    /// The Power menu's popover, for `add_child` of custom widgets (its menu model names their places).
    pub fn power_popover(&self) -> Option<gtk::PopoverMenu> {
        self.power.popover().and_downcast()
    }

    /// The Drive menu's popover, for `add_child` of custom widgets (its menu model names their places).
    pub fn drive_popover(&self) -> Option<gtk::PopoverMenu> {
        self.drive.popover().and_downcast()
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

    /// The on-screen keyboard and touchpad toggles are only offered where there is touch.
    pub fn set_touch_visible(&self, on: bool) {
        self.keyboard.set_visible(on);
        self.touchpad.set_visible(on);
    }

    /// Sets the touchpad toggle.
    pub fn set_touchpad(&self, on: bool) {
        self.touchpad.set_active(on);
    }

    /// Calls `f` when the touchpad toggle changes.
    pub fn on_touchpad_toggled(&self, f: impl Fn(bool) + 'static) {
        self.touchpad.connect_toggled(move |b| f(b.is_active()));
    }

    /// Shows, greys out or hides the speaker and microphone toggles, and sets them without reporting it through
    /// `on_mute_toggled` / `on_mic_toggled`. The only place that sets how they show.
    pub fn set_audio_buttons(&self, b: &AudioButtons) {
        self.audio_updating.set(true);
        for (button, look, icon) in [(&self.speaker, &b.speaker, icons::SPEAKER), (&self.mic, &b.mic, icons::MIC)] {
            let (visible, sensitive, active, icon, tooltip) = match look {
                ButtonLook::Hidden => (false, false, false, icon, None),
                ButtonLook::Disabled { tooltip } => (true, false, false, icon, Some(*tooltip)),
                ButtonLook::Toggle { active, icon, tooltip } => (true, true, *active, *icon, Some(*tooltip)),
            };
            button.set_visible(visible);
            button.set_sensitive(sensitive);
            button.set_active(active);
            set_icon(button, icon);
            button.set_tooltip_text(tooltip);
        }
        self.audio_updating.set(false);
        if matches!(b.mic, ButtonLook::Toggle { active: true, .. }) {
            self.mic.add_css_class("mic-live");
        } else {
            self.mic.remove_css_class("mic-live");
        }
    }

    /// Calls `f` when the user toggles the speaker (true: mute).
    pub fn on_mute_toggled(&self, f: impl Fn(bool) + 'static) {
        self.mute_toggled.borrow_mut().push(Box::new(f));
    }

    /// Calls `f` when the user toggles the microphone (true: send it).
    pub fn on_mic_toggled(&self, f: impl Fn(bool) + 'static) {
        self.mic_toggled.borrow_mut().push(Box::new(f));
    }

    /// Shows `text` (e.g. "Typing…") with an optional Stop button, or hides both for `None`. A vertical bar shows
    /// a spinner with `text` as its tooltip instead of the words.
    pub fn set_activity(&self, text: Option<&str>, stoppable: bool) {
        self.activity.replace(text.map(str::to_owned));
        self.stoppable.set(stoppable);
        self.refresh_activity();
    }

    fn refresh_activity(&self) {
        let vertical = self.position.get().is_vertical();
        let activity = self.activity.borrow();
        let text = activity.as_deref();
        self.activity_label.set_label(text.unwrap_or_default());
        self.activity_label.set_visible(text.is_some() && !vertical);
        self.activity_spinner.set_tooltip_text(text);
        self.activity_spinner.set_visible(text.is_some() && vertical);
        self.activity_spinner.set_spinning(text.is_some() && vertical);
        self.stop_button.set_visible(text.is_some() && self.stoppable.get());
    }

    /// Calls `f` when the activity's Stop button is pressed.
    pub fn on_stop(&self, f: impl Fn() + 'static) {
        self.stop_button.connect_clicked(move |_| f());
    }

    /// Fires true when any bar popover opens and false when the last one closes.
    pub fn on_menu_open_changed(&self, f: impl Fn(bool) + 'static) {
        self.menu_open.borrow_mut().push(Box::new(f));
    }

    /// Fires true when the pointer enters or moves over the bar (repeatedly, while it moves) and false when it
    /// leaves.
    pub fn on_pointer_on_bar(&self, f: impl Fn(bool) + 'static) {
        self.pointer_on_bar.borrow_mut().push(Box::new(f));
    }

    /// Whether the pointer is over the bar now, from its actual position rather than GTK's crossing tracking:
    /// after a reparent, or a popover closing under the pointer, the bar's motion controller can still report the
    /// pointer as inside, with no leave to follow. Only meaningful once the bar has been laid out where it is.
    pub fn contains_pointer(&self) -> bool {
        let bar = &self.bar;
        if !bar.is_mapped() {
            return false;
        }
        let Some(native) = bar.native() else { return false };
        let Some(surface) = native.surface() else { return false };
        let Some(pointer) = bar.display().default_seat().and_then(|seat| seat.pointer()) else { return false };
        let Some((x, y, _)) = surface.device_position(&pointer) else { return false };
        let (dx, dy) = native.surface_transform();
        let at = gtk::graphene::Point::new((x - dx) as f32, (y - dy) as f32);
        native.compute_point(bar, &at).is_some_and(|p| bar.contains(f64::from(p.x()), f64::from(p.y())))
    }

    /// Floating look (full screen): rounded corners facing the picture and a shadow; the full-screen button offers
    /// to leave.
    pub fn set_floating(&self, on: bool) {
        if on {
            self.bar.add_css_class("floating");
        } else {
            self.bar.remove_css_class("floating");
        }
        let (icon, tooltip) =
            if on { (icons::RESTORE, "Leave full screen") } else { (icons::FULLSCREEN, "Full screen") };
        set_icon(&self.fullscreen, icon);
        self.fullscreen.set_tooltip_text(Some(tooltip));
    }
}

/// GTK widget checks, run on the main thread by the `gtk_widgets` test binary (libtest never uses the main
/// thread, and GTK needs it). Each panics on failure and assumes GTK is already initialised.
#[doc(hidden)]
pub mod widget_checks {
    use gtk::gio;

    use super::*;

    pub fn bar_builds_and_shows_activity() {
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

    pub fn bar_touch_toggles() {
        let bar = CommandBar::new("work", &gio::Menu::new());
        assert!(!bar.touchpad.is_visible() && !bar.keyboard.is_visible(), "hidden until there is touch");
        bar.set_touch_visible(true);
        assert!(bar.touchpad.is_visible() && bar.keyboard.is_visible());
        bar.set_touchpad(true);
        let got: Rc<RefCell<Vec<bool>>> = Rc::default();
        {
            let got = got.clone();
            bar.on_touchpad_toggled(move |on| got.borrow_mut().push(on));
        }
        bar.touchpad.set_active(false);
        bar.touchpad.set_active(true);
        assert_eq!(*got.borrow(), [false, true]);
    }

    pub fn bar_audio_buttons_follow_state() {
        use kvmd_client::janus::{AvFeatures, AvRequest};

        use crate::ui::audio_ui::{AudioUi, audio_buttons};

        let bar = CommandBar::new("work", &gio::Menu::new());
        let fired = Rc::new(Cell::new(0));
        let count = |fired: &Rc<Cell<u32>>| {
            let fired = fired.clone();
            move |_| fired.set(fired.get() + 1)
        };
        bar.on_mute_toggled(count(&fired));
        bar.on_mic_toggled(count(&fired));
        assert!(!bar.speaker.is_visible() && !bar.mic.is_visible(), "both start hidden");

        bar.set_audio_buttons(&audio_buttons(&AudioUi::default()));
        assert!(!bar.speaker.is_visible() && !bar.mic.is_visible());

        let live = AudioUi {
            play_audio: true,
            webrtc_live: true,
            features: Some(AvFeatures { audio: true, mic: true }),
            sent: AvRequest { audio: true, mic: false },
            ..AudioUi::default()
        };
        bar.set_audio_buttons(&audio_buttons(&live));
        assert!(bar.speaker.is_visible() && bar.speaker.is_sensitive() && !bar.speaker.is_active());
        assert_eq!(bar.speaker.tooltip_text().as_deref(), Some("Mute sound"));
        assert!(bar.mic.is_visible() && bar.mic.is_sensitive() && !bar.mic.is_active());
        assert!(!bar.mic.has_css_class("mic-live"));

        let sending = AudioUi { sent: AvRequest { audio: true, mic: true }, ..live };
        bar.set_audio_buttons(&audio_buttons(&sending));
        assert!(bar.mic.is_active() && bar.mic.has_css_class("mic-live"));

        bar.set_audio_buttons(&audio_buttons(&AudioUi { mic_busy: true, ..sending }));
        assert!(bar.mic.is_visible() && !bar.mic.is_sensitive() && !bar.mic.is_active());
        assert!(!bar.mic.has_css_class("mic-live"));

        bar.set_audio_buttons(&audio_buttons(&AudioUi::default()));
        assert!(!bar.speaker.is_visible() && !bar.mic.is_visible());
        assert_eq!(fired.get(), 0, "setting the state never reports a toggle");

        // A user's toggle is reported.
        bar.set_audio_buttons(&audio_buttons(&live));
        bar.speaker.set_active(true);
        assert_eq!(fired.get(), 1);
    }

    pub fn bar_tracks_all_menu_buttons() {
        let bar = CommandBar::new("work", &gio::Menu::new());
        assert_eq!(bar.menu_buttons().len(), 6);
        for b in [&bar.power, &bar.drive, &bar.gpio] {
            assert!(!b.is_visible(), "device menus start hidden");
        }
        let enabled = DeviceView {
            power: ItemState::Enabled,
            drive: ItemState::Enabled,
            gpio: ItemState::Enabled,
            settings: true,
        };
        bar.set_device_items(&enabled);
        for b in [&bar.power, &bar.drive, &bar.gpio] {
            assert!(b.is_visible() && b.is_sensitive());
        }
        bar.set_device_items(&DeviceView {
            power: ItemState::Disabled("Not connected"),
            drive: ItemState::Hidden,
            ..enabled
        });
        assert!(bar.power.is_visible() && !bar.power.is_sensitive());
        assert_eq!(bar.power.tooltip_text().as_deref(), Some("Not connected"));
        assert!(!bar.drive.is_visible());
        bar.set_position(BarPosition::Left);
        assert_eq!(bar.power.tooltip_text().as_deref(), Some("Power — Not connected"));
        // A menu model doesn't change the sensitivity: `set_device_items` owns it.
        bar.set_power_menu(gio::Menu::new().upcast_ref());
        assert!(!bar.power.is_sensitive());
    }
}
