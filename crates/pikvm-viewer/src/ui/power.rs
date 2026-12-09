//! The Power menu (spec section 5.4): the ATX LEDs and power on, power off, force off and reset, each confirmed
//! first (Ruling W: with an unwired power LED, "power on" presses the button of a running machine).

use std::cell::Cell;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gio, glib};
use kvmd_client::device::{AtxButton, DeviceCall, PowerAction};
use kvmd_client::proto::device::AtxState;
use tracing::{debug, warn};

use crate::ui::device::{AtxActions, atx_actions, led_classes};
use crate::ui::viewer::{Viewer, report};

/// The LED dots' colours (the web UI's), loaded by the window's CSS provider.
pub const CSS: &str = ".led { min-width: 8px; min-height: 8px; border-radius: 4px; }\n\
    .led-green { background-color: #009b48; }\n\
    .led-red { background-color: #a80000; }\n\
    .led-yellow { background-color: #e5a50a; }\n\
    .led-grey { background-color: alpha(currentColor, 0.3); }";

/// The menu model's name for the place of the LED row.
const LEDS_CHILD: &str = "atx-leds";

/// A Power menu action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerChoice {
    On,
    Off,
    ForceOff,
    Reset,
}

/// The call `c` makes.
pub fn power_call(c: PowerChoice) -> DeviceCall {
    match c {
        PowerChoice::On => DeviceCall::AtxPower(PowerAction::On),
        PowerChoice::Off => DeviceCall::AtxPower(PowerAction::Off),
        PowerChoice::ForceOff => DeviceCall::AtxClick(AtxButton::PowerLong),
        PowerChoice::Reset => DeviceCall::AtxClick(AtxButton::Reset),
    }
}

impl PowerChoice {
    const ALL: [PowerChoice; 4] = [PowerChoice::On, PowerChoice::Off, PowerChoice::ForceOff, PowerChoice::Reset];

    /// The window action's name (`win.<name>`).
    fn action_name(self) -> &'static str {
        match self {
            PowerChoice::On => "atx-on",
            PowerChoice::Off => "atx-off",
            PowerChoice::ForceOff => "atx-force-off",
            PowerChoice::Reset => "atx-reset",
        }
    }

    fn label(self) -> &'static str {
        match self {
            PowerChoice::On => "Power on…",
            PowerChoice::Off => "Power off…",
            PowerChoice::ForceOff => "Force off (long press)…",
            PowerChoice::Reset => "Reset…",
        }
    }

    /// Whether `a` allows this action.
    fn allowed_by(self, a: AtxActions) -> bool {
        match self {
            PowerChoice::On => a.on,
            PowerChoice::Off => a.off,
            PowerChoice::ForceOff => a.force_off,
            PowerChoice::Reset => a.reset,
        }
    }
}

/// The confirmation asked before an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfirmCopy {
    pub heading: &'static str,
    pub body: &'static str,
    pub accept: &'static str,
}

/// What to ask before `c`: every action asks.
pub fn confirm_copy(c: PowerChoice) -> ConfirmCopy {
    match c {
        PowerChoice::On => ConfirmCopy {
            heading: "Power on the remote machine?",
            body: "This presses the power button briefly. If the PiKVM can't see the power LED, the machine may \
                   already be on, and the press may shut it down.",
            accept: "Power on",
        },
        PowerChoice::Off => ConfirmCopy {
            heading: "Power off the remote machine?",
            body: "This presses the power button briefly. The remote operating system decides whether to shut down.",
            accept: "Power off",
        },
        PowerChoice::ForceOff => ConfirmCopy {
            heading: "Force the remote machine off?",
            body: "This holds the power button for several seconds. Unsaved work on the remote machine will be lost.",
            accept: "Force off",
        },
        PowerChoice::Reset => ConfirmCopy {
            heading: "Reset the remote machine?",
            body: "This presses the reset button. Unsaved work on the remote machine will be lost.",
            accept: "Reset",
        },
    }
}

/// The tooltips of the power and HDD LEDs.
pub fn led_tooltips(a: &AtxState) -> (&'static str, &'static str) {
    let power = match (a.busy, a.power_led) {
        (true, _) => "ATX is busy",
        (false, true) => "Power LED on",
        (false, false) => "Power LED off",
    };
    (power, if a.hdd_led { "HDD LED on" } else { "HDD LED off" })
}

/// The bar's Power menu: the LED row (a custom child), then the actions.
pub fn power_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    let leds = gio::Menu::new();
    let item = gio::MenuItem::new(None, None);
    item.set_attribute_value("custom", Some(&LEDS_CHILD.to_variant()));
    leds.append_item(&item);
    menu.append_section(None, &leds);
    let actions = gio::Menu::new();
    for c in PowerChoice::ALL {
        actions.append(Some(c.label()), Some(&format!("win.{}", c.action_name())));
    }
    menu.append_section(None, &actions);
    menu
}

/// One LED: a dot and its name.
struct Led {
    item: gtk::Box,
    dot: gtk::Box,
}

impl Led {
    fn new(name: &str) -> Self {
        let dot = gtk::Box::builder().css_classes(["led", "led-grey"]).valign(gtk::Align::Center).build();
        let item = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        item.append(&dot);
        item.append(&gtk::Label::new(Some(name)));
        Led { item, dot }
    }

    fn show(&self, class: &str, tooltip: &str) {
        self.dot.set_css_classes(&["led", class]);
        self.item.set_tooltip_text(Some(tooltip));
    }
}

/// The Power menu's live part: the LEDs, the actions and the call in flight.
struct PowerMenu {
    power: Led,
    hdd: Led,
    actions: Vec<(PowerChoice, gio::SimpleAction)>,
    /// A call from this app hasn't answered yet: every action is disabled until it does (no double fire).
    in_flight: Cell<bool>,
}

impl PowerMenu {
    /// The actions allowed now. None while ATX is absent or disabled.
    fn allowed(&self, v: &Viewer) -> AtxActions {
        let d = v.device();
        match &d.atx {
            Some(a) if a.enabled => atx_actions(a, d.online, self.in_flight.get()),
            _ => AtxActions::default(),
        }
    }

    /// Shows the LEDs and enables the actions from the current device state.
    fn refresh(&self, v: &Viewer) {
        let atx = v.device().atx.clone().unwrap_or_default();
        let (power_class, hdd_class) = led_classes(&atx);
        let (power_tip, hdd_tip) = led_tooltips(&atx);
        self.power.show(power_class, power_tip);
        self.hdd.show(hdd_class, hdd_tip);
        let allowed = self.allowed(v);
        for (c, action) in &self.actions {
            action.set_enabled(c.allowed_by(allowed));
        }
    }

    /// Runs `c` once confirmed. Checked again after the question: the state may have changed while it was open.
    fn activate(self: &Rc<Self>, v: Rc<Viewer>, c: PowerChoice) {
        if !c.allowed_by(self.allowed(&v)) {
            return;
        }
        let copy = confirm_copy(c);
        let this = self.clone();
        glib::spawn_future_local(async move {
            if !confirm(&v, copy).await {
                return;
            }
            if c.allowed_by(this.allowed(&v)) {
                this.send(&v, c);
            } else {
                debug!("{c:?} no longer allowed after the confirmation");
            }
        });
    }

    fn send(self: &Rc<Self>, v: &Rc<Viewer>, c: PowerChoice) {
        let call = power_call(c);
        let failed = report(call.describe());
        self.in_flight.set(true);
        self.refresh(v);
        let this = self.clone();
        // `then` may run once a later session is current (a new login): it only ends this call and reports it.
        v.device_call(call, move |v, result| {
            this.in_flight.set(false);
            this.refresh(v);
            failed(v, result);
        });
    }
}

/// Asks `copy`; true when accepted. Cancel is the default. Counts as a bar dialog while open.
async fn confirm(viewer: &Viewer, copy: ConfirmCopy) -> bool {
    let dialog = adw::AlertDialog::new(Some(copy.heading), Some(copy.body));
    dialog.add_responses(&[("cancel", "Cancel"), ("accept", copy.accept)]);
    dialog.set_response_appearance("accept", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    viewer.window().track_bar_dialog(&dialog);
    dialog.choose_future(Some(viewer.window().window())).await == "accept"
}

/// Installs the Power menu: its window actions, the menu and its LED row, kept up to date with the device state.
pub(crate) fn install(viewer: &Rc<Viewer>) {
    let window = viewer.window().window().clone();
    let bar = viewer.window().bar();
    bar.set_power_menu(power_menu().upcast_ref());

    let power = Led::new("Power");
    let hdd = Led::new("HDD");
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(18)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(12)
        .margin_end(12)
        .build();
    row.append(&power.item);
    row.append(&hdd.item);
    match bar.power_popover() {
        Some(popover) if popover.add_child(&row, LEDS_CHILD) => {}
        _ => warn!("the Power menu has no place for its LED row"),
    }

    let menu = Rc::new_cyclic(|weak: &Weak<PowerMenu>| {
        let actions = PowerChoice::ALL
            .into_iter()
            .map(|c| {
                let action = gio::SimpleAction::new(c.action_name(), None);
                let (menu, viewer) = (weak.clone(), Rc::downgrade(viewer));
                action.connect_activate(move |_, _| {
                    if let (Some(menu), Some(v)) = (menu.upgrade(), viewer.upgrade()) {
                        menu.activate(v, c);
                    }
                });
                window.add_action(&action);
                (c, action)
            })
            .collect();
        PowerMenu { power, hdd, actions, in_flight: Cell::new(false) }
    });
    menu.refresh(viewer);
    viewer.on_device_changed(move |v| menu.refresh(v));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_call_mapping() {
        assert_eq!(power_call(PowerChoice::On), DeviceCall::AtxPower(PowerAction::On));
        assert_eq!(power_call(PowerChoice::Off), DeviceCall::AtxPower(PowerAction::Off));
        assert_eq!(power_call(PowerChoice::ForceOff), DeviceCall::AtxClick(AtxButton::PowerLong));
        assert_eq!(power_call(PowerChoice::Reset), DeviceCall::AtxClick(AtxButton::Reset));
    }

    #[test]
    fn confirm_copy_for_every_action() {
        let on = confirm_copy(PowerChoice::On);
        assert_eq!(on.heading, "Power on the remote machine?");
        assert_eq!(
            on.body,
            "This presses the power button briefly. If the PiKVM can't see the power LED, the machine may already \
             be on, and the press may shut it down."
        );
        assert_eq!(on.accept, "Power on");
        let off = confirm_copy(PowerChoice::Off);
        assert_eq!(off.heading, "Power off the remote machine?");
        assert_eq!(
            off.body,
            "This presses the power button briefly. The remote operating system decides whether to shut down."
        );
        assert_eq!(off.accept, "Power off");
        let force = confirm_copy(PowerChoice::ForceOff);
        assert_eq!(force.heading, "Force the remote machine off?");
        assert_eq!(
            force.body,
            "This holds the power button for several seconds. Unsaved work on the remote machine will be lost."
        );
        assert_eq!(force.accept, "Force off");
        let reset = confirm_copy(PowerChoice::Reset);
        assert_eq!(reset.heading, "Reset the remote machine?");
        assert_eq!(reset.body, "This presses the reset button. Unsaved work on the remote machine will be lost.");
        assert_eq!(reset.accept, "Reset");
    }

    #[test]
    fn led_tooltips_name_the_state() {
        let a = |busy, power_led, hdd_led| AtxState { enabled: true, busy, power_led, hdd_led };
        assert_eq!(led_tooltips(&a(false, true, true)), ("Power LED on", "HDD LED on"));
        assert_eq!(led_tooltips(&a(false, false, false)), ("Power LED off", "HDD LED off"));
        assert_eq!(led_tooltips(&a(true, true, false)).0, "ATX is busy");
    }

    #[test]
    fn power_menu_items() {
        let menu = power_menu();
        assert_eq!(menu.n_items(), 2);
        let section = |i| menu.item_link(i, gio::MENU_LINK_SECTION).expect("section");
        let str_attr =
            |m: &gio::MenuModel, i, name| m.item_attribute_value(i, name, None).and_then(|v| v.get::<String>());

        let leds = section(0);
        assert_eq!(leds.n_items(), 1);
        assert_eq!(str_attr(&leds, 0, "custom").as_deref(), Some("atx-leds"));

        let actions = section(1);
        let expected = [
            ("Power on…", "win.atx-on"),
            ("Power off…", "win.atx-off"),
            ("Force off (long press)…", "win.atx-force-off"),
            ("Reset…", "win.atx-reset"),
        ];
        assert_eq!(actions.n_items(), 4);
        for (i, (label, action)) in expected.into_iter().enumerate() {
            let i = i as i32;
            assert_eq!(str_attr(&actions, i, gio::MENU_ATTRIBUTE_LABEL).as_deref(), Some(label));
            assert_eq!(str_attr(&actions, i, gio::MENU_ATTRIBUTE_ACTION).as_deref(), Some(action));
        }
    }
}
