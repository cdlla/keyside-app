//! The GPIO menu (spec section 5.6): kvmd's GPIO view table in a popover, with LEDs, switches and buttons. A
//! switch shows the state the PiKVM reports, never just the click (spec decision 16).

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::glib;
use kvmd_client::device::DeviceCall;
use kvmd_client::proto::device::{GpioColor, GpioItem, GpioModel, GpioState};
use tracing::debug;

use crate::ui::viewer::{Viewer, report};

/// The LED dots' colours (the web UI's), loaded by the window's CSS provider.
pub const CSS: &str = ".gpio-led { min-width: 8px; min-height: 8px; border-radius: 4px; }\n\
    .gpio-led-green { background-color: #009b48; }\n\
    .gpio-led-yellow { background-color: #e5a50a; }\n\
    .gpio-led-red { background-color: #a80000; }\n\
    .gpio-led-blue { background-color: #3584e4; }\n\
    .gpio-led-cyan { background-color: #2190a4; }\n\
    .gpio-led-magenta { background-color: #c061cb; }\n\
    .gpio-led-pink { background-color: #e66198; }\n\
    .gpio-led-white { background-color: #ffffff; }\n\
    .gpio-led-off { background-color: alpha(currentColor, 0.3); }\n\
    .gpio-led-offline { min-width: 6px; min-height: 6px; border: 1px dashed alpha(currentColor, 0.5); }";

/// The question asked before an output kvmd marks `confirm` (the web UI's copy).
pub const CONFIRM_QUESTION: &str = "Are you sure you want to perform this action?";

/// One cell of the GPIO table, ready to show.
#[derive(Clone, Debug, PartialEq)]
pub enum GpioCell {
    Label(String),
    Led { channel: String, class: String, tooltip: String },
    Output { channel: String, switch: Option<bool>, button: Option<String>, sensitive: bool, confirm: bool, hide: bool },
}

/// One row of the GPIO table.
#[derive(Clone, Debug, PartialEq)]
pub enum GpioRowView {
    Cells(Vec<GpioCell>),
    Separator,
}

fn color_name(c: GpioColor) -> &'static str {
    match c {
        GpioColor::Green => "green",
        GpioColor::Yellow => "yellow",
        GpioColor::Red => "red",
        GpioColor::Blue => "blue",
        GpioColor::Cyan => "cyan",
        GpioColor::Magenta => "magenta",
        GpioColor::Pink => "pink",
        GpioColor::White => "white",
    }
}

/// `item` as shown now; `None` for an output whose channel kvmd doesn't list (kvmd's web UI drops those too).
fn gpio_cell(g: &GpioState, item: &GpioItem) -> Option<GpioCell> {
    match item {
        GpioItem::Label(text) => Some(GpioCell::Label(text.clone())),
        GpioItem::Input { channel, color } => {
            let class = match g.inputs.get(channel) {
                Some(c) if c.online && c.state => format!("gpio-led-{}", color_name(*color)),
                Some(c) if c.online => "gpio-led-off".to_owned(),
                _ => "gpio-led-offline".to_owned(),
            };
            Some(GpioCell::Led { channel: channel.clone(), class, tooltip: channel.clone() })
        }
        GpioItem::Output { channel, text, confirm, hide } => {
            let scheme = g.model.outputs.get(channel)?;
            let state = g.outputs.get(channel);
            Some(GpioCell::Output {
                channel: channel.clone(),
                switch: scheme.switch.then(|| state.is_some_and(|c| c.state)),
                button: (scheme.pulse_delay > 0.0).then(|| text.clone()),
                sensitive: state.is_some_and(|c| c.online && !c.busy),
                confirm: *confirm,
                hide: *hide,
            })
        }
    }
}

/// The popover's heading and rows from the GPIO state.
pub fn gpio_view(g: &GpioState) -> (String, Vec<GpioRowView>) {
    let labels: Vec<&str> = g
        .model
        .title
        .iter()
        .filter_map(|i| match i {
            GpioItem::Label(text) if !text.is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let title = if labels.is_empty() { "GPIO".to_owned() } else { labels.join(" ") };
    let rows = g
        .model
        .table
        .iter()
        .map(|row| match row {
            None => GpioRowView::Separator,
            Some(items) => GpioRowView::Cells(items.iter().filter_map(|i| gpio_cell(g, i)).collect()),
        })
        .collect();
    (title, rows)
}

/// The call an output cell makes: `Some(state)` from its switch, `None` from its button. `None` when the cell has
/// no such control.
pub fn gpio_action(cell: &GpioCell, switch_to: Option<bool>) -> Option<DeviceCall> {
    match (cell, switch_to) {
        (GpioCell::Output { channel, switch: Some(_), .. }, Some(state)) => {
            Some(DeviceCall::GpioSwitch { channel: channel.clone(), state })
        }
        (GpioCell::Output { channel, button: Some(_), .. }, None) => {
            Some(DeviceCall::GpioPulse { channel: channel.clone() })
        }
        _ => None,
    }
}

/// The live widgets of one LED or output cell, in table order (labels have none).
enum CellWidgets {
    Led(gtk::Box),
    Output { switch: Option<gtk::Switch>, button: Option<gtk::Button> },
}

/// The GPIO popover's live part.
struct GpioMenu {
    viewer: Weak<Viewer>,
    popover: gtk::Popover,
    heading: gtk::Label,
    grid: gtk::Grid,
    /// The model the grid was built from; the grid is rebuilt when it changes.
    model: RefCell<Option<GpioModel>>,
    widgets: RefCell<Vec<CellWidgets>>,
    /// Set while values are written into the widgets, so their handlers send nothing.
    updating: Cell<bool>,
    /// Channels with a call from this app not answered yet: their controls stay insensitive (no double fire).
    in_flight: RefCell<BTreeSet<String>>,
}

impl GpioMenu {
    /// Shows the current GPIO state, rebuilding the table when its model changed.
    fn refresh(self: &Rc<Self>, v: &Viewer) {
        let (gpio, online) = {
            let d = v.device();
            (d.gpio.clone().unwrap_or_default(), d.online)
        };
        let (title, rows) = gpio_view(&gpio);
        if self.model.borrow().as_ref() != Some(&gpio.model) {
            self.rebuild(&title, &rows);
            self.model.replace(Some(gpio.model));
        }
        self.update(&rows, online);
    }

    fn rebuild(self: &Rc<Self>, title: &str, rows: &[GpioRowView]) {
        self.heading.set_label(title);
        while let Some(child) = self.grid.first_child() {
            self.grid.remove(&child);
        }
        let width = rows
            .iter()
            .map(|r| match r {
                GpioRowView::Cells(c) => c.len(),
                GpioRowView::Separator => 0,
            })
            .max()
            .unwrap_or(0)
            .max(1);
        let mut widgets = Vec::new();
        for (y, row) in rows.iter().enumerate() {
            let y = y as i32;
            let cells = match row {
                GpioRowView::Separator => {
                    let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
                    self.grid.attach(&sep, 0, y, width as i32, 1);
                    continue;
                }
                GpioRowView::Cells(cells) => cells,
            };
            for (x, cell) in cells.iter().enumerate() {
                let widget: gtk::Widget = match cell {
                    GpioCell::Label(text) => gtk::Label::builder().label(text).xalign(0.0).build().upcast(),
                    GpioCell::Led { tooltip, .. } => {
                        let dot = gtk::Box::builder()
                            .css_classes(["gpio-led", "gpio-led-offline"])
                            .halign(gtk::Align::Start)
                            .valign(gtk::Align::Center)
                            .tooltip_text(tooltip)
                            .build();
                        widgets.push(CellWidgets::Led(dot.clone()));
                        dot.upcast()
                    }
                    GpioCell::Output { switch, button, .. } => {
                        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                        let switch = switch.map(|_| {
                            let sw = gtk::Switch::builder().valign(gtk::Align::Center).build();
                            let (menu, cell) = (Rc::downgrade(self), cell.clone());
                            sw.connect_state_set(move |_, want| match menu.upgrade() {
                                Some(m) if m.updating.get() => glib::Propagation::Proceed,
                                Some(m) => {
                                    m.activate(&cell, Some(want));
                                    glib::Propagation::Stop
                                }
                                None => glib::Propagation::Stop,
                            });
                            row.append(&sw);
                            sw
                        });
                        let button = button.as_ref().map(|text| {
                            let b = gtk::Button::with_label(text);
                            let (menu, cell) = (Rc::downgrade(self), cell.clone());
                            b.connect_clicked(move |_| {
                                if let Some(m) = menu.upgrade() {
                                    m.activate(&cell, None);
                                }
                            });
                            row.append(&b);
                            b
                        });
                        widgets.push(CellWidgets::Output { switch, button });
                        row.upcast()
                    }
                };
                self.grid.attach(&widget, x as i32, y, 1, 1);
            }
        }
        self.widgets.replace(widgets);
    }

    /// Writes the values of `rows` (built from the same model as the grid) into the widgets. A switch with a call in
    /// flight keeps its pending look until the call answers.
    fn update(&self, rows: &[GpioRowView], online: bool) {
        let in_flight = self.in_flight.borrow();
        let widgets = self.widgets.borrow();
        let cells = rows
            .iter()
            .filter_map(|r| match r {
                GpioRowView::Cells(c) => Some(c),
                GpioRowView::Separator => None,
            })
            .flatten()
            .filter(|c| !matches!(c, GpioCell::Label(_)));
        self.updating.set(true);
        for (cell, w) in cells.zip(widgets.iter()) {
            match (cell, w) {
                (GpioCell::Led { class, .. }, CellWidgets::Led(dot)) => dot.set_css_classes(&["gpio-led", class]),
                (GpioCell::Output { channel, switch, sensitive, .. }, CellWidgets::Output { switch: sw, button }) => {
                    let pending = in_flight.contains(channel);
                    let enabled = *sensitive && online && !pending;
                    if let (Some(sw), Some(state)) = (sw, switch) {
                        if !pending {
                            sw.set_active(*state);
                            sw.set_state(*state);
                        }
                        sw.set_sensitive(enabled);
                    }
                    if let Some(b) = button {
                        b.set_sensitive(enabled);
                    }
                }
                _ => debug!("gpio: widgets out of step with the view"),
            }
        }
        self.updating.set(false);
    }

    /// Whether `channel` takes a call now.
    fn allowed(&self, v: &Viewer, channel: &str) -> bool {
        if self.in_flight.borrow().contains(channel) {
            return false;
        }
        let d = v.device();
        d.online
            && d.gpio.as_ref().is_some_and(|g| {
                g.model.outputs.contains_key(channel) && g.outputs.get(channel).is_some_and(|c| c.online && !c.busy)
            })
    }

    /// Runs the action of `cell`, asking first when kvmd marks it `confirm`. Checked again after the question: the
    /// state may have changed while it was open.
    fn activate(self: &Rc<Self>, cell: &GpioCell, switch_to: Option<bool>) {
        let Some(v) = self.viewer.upgrade() else { return };
        let (GpioCell::Output { channel, confirm, hide, .. }, Some(call)) = (cell, gpio_action(cell, switch_to)) else {
            return;
        };
        if !self.allowed(&v, channel) {
            self.refresh(&v);
            return;
        }
        if !confirm {
            self.send(&v, call, channel, *hide);
            return;
        }
        let (this, channel, hide) = (self.clone(), channel.clone(), *hide);
        glib::spawn_future_local(async move {
            if !ask(&v).await {
                this.refresh(&v);
            } else if this.allowed(&v, &channel) {
                this.send(&v, call, &channel, hide);
            } else {
                debug!("gpio {channel}: no longer allowed after the confirmation");
                this.refresh(&v);
            }
        });
    }

    fn send(self: &Rc<Self>, v: &Rc<Viewer>, call: DeviceCall, channel: &str, hide: bool) {
        let failed = report(call.describe());
        self.in_flight.borrow_mut().insert(channel.to_owned());
        self.refresh(v);
        if hide {
            self.popover.popdown();
        }
        let (this, channel) = (self.clone(), channel.to_owned());
        // `then` may run once a later session is current (a new login): it only ends this call and reports it.
        v.device_call(call, move |v, result| {
            this.in_flight.borrow_mut().remove(&channel);
            this.refresh(v);
            failed(v, result);
        });
    }
}

/// Asks the web UI's question; true on Continue. Cancel is the default. Counts as a bar dialog while open.
async fn ask(viewer: &Viewer) -> bool {
    let dialog = adw::AlertDialog::new(Some(CONFIRM_QUESTION), None);
    dialog.add_responses(&[("cancel", "Cancel"), ("continue", "Continue")]);
    dialog.set_response_appearance("continue", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    viewer.window().track_bar_dialog(&dialog);
    dialog.choose_future(Some(viewer.window().window())).await == "continue"
}

/// Installs the GPIO popover on the bar, kept up to date with the device state.
pub(crate) fn install(viewer: &Rc<Viewer>) {
    let heading = gtk::Label::builder().css_classes(["heading"]).xalign(0.0).label("GPIO").build();
    let grid = gtk::Grid::builder().row_spacing(6).column_spacing(12).build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .build();
    content.append(&heading);
    content.append(&grid);
    let popover = gtk::Popover::builder().child(&content).build();
    viewer.window().bar().set_gpio_popover(&popover);

    let menu = Rc::new(GpioMenu {
        viewer: Rc::downgrade(viewer),
        popover,
        heading,
        grid,
        model: RefCell::new(None),
        widgets: RefCell::new(Vec::new()),
        updating: Cell::new(false),
        in_flight: RefCell::new(BTreeSet::new()),
    });
    menu.refresh(viewer);
    viewer.on_device_changed(move |v| menu.refresh(v));
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvmd_client::proto::kvmd::{KvmdEvent, parse_kvmd_text};

    const TITLE: &str = r#"[{"type": "label", "text": "GPIO"}]"#;
    const RELAY_ROW: &str = r#"[{"type": "label", "text": "Relay"},
        {"type": "output", "channel": "relay1", "confirm": false, "hide": false, "text": "Click"}]"#;

    /// The spec's section 4.7 fixture plus the fake's Button row (preflight ruling R5), with the header `title`, the
    /// first row `relay_row` and relay1's pulse delay `relay_delay`.
    fn fixture_with(title: &str, relay_row: &str, relay_delay: &str) -> String {
        format!(
            r#"{{"model": {{
                "scheme": {{
                    "inputs": {{"led1": {{"hw": {{"driver": "__gpio__", "pin": "5"}}}}}},
                    "outputs": {{
                        "relay1": {{"switch": true, "pulse": {{"delay": {relay_delay}, "min_delay": 0.1, "max_delay": 0.1}}, "hw": {{}}}},
                        "button1": {{"switch": false, "pulse": {{"delay": 0.1, "min_delay": 0.1, "max_delay": 0.1}}, "hw": {{}}}}
                    }}
                }},
                "view": {{
                    "header": {{"title": {title}}},
                    "table": [
                        {relay_row},
                        null,
                        [{{"type": "input", "channel": "led1", "color": "green"}}],
                        [{{"type": "label", "text": "Button"}},
                         {{"type": "output", "channel": "button1", "confirm": true, "hide": true, "text": "Press"}}]
                    ]
                }}
            }},
            "state": {{
                "inputs": {{"led1": {{"online": true, "state": false}}}},
                "outputs": {{
                    "relay1": {{"online": true, "state": false, "busy": false}},
                    "button1": {{"online": true, "state": false, "busy": false}}
                }}
            }}}}"#
        )
    }

    /// Applies the `gpio` event `event` (JSON text) to `g`.
    fn apply(g: &mut GpioState, event: &str) {
        let text = format!(r#"{{"event_type": "gpio", "event": {event}}}"#);
        let KvmdEvent::Gpio(v) = parse_kvmd_text(&text).expect("parses") else { panic!("not a gpio event") };
        g.apply(&v);
    }

    fn state(event: &str) -> GpioState {
        let mut g = GpioState::default();
        apply(&mut g, event);
        g
    }

    fn fixture() -> GpioState {
        state(&fixture_with(TITLE, RELAY_ROW, "0"))
    }

    fn cells(row: &GpioRowView) -> &[GpioCell] {
        match row {
            GpioRowView::Cells(c) => c,
            GpioRowView::Separator => panic!("expected cells, got a separator"),
        }
    }

    #[test]
    fn gpio_view_from_fixture() {
        let (title, rows) = gpio_view(&fixture());
        assert_eq!(title, "GPIO");
        assert_eq!(rows.len(), 4);
        assert_eq!(
            cells(&rows[0]),
            [
                GpioCell::Label("Relay".into()),
                GpioCell::Output {
                    channel: "relay1".into(),
                    switch: Some(false),
                    button: None,
                    sensitive: true,
                    confirm: false,
                    hide: false
                }
            ]
        );
        assert_eq!(rows[1], GpioRowView::Separator);
        assert_eq!(
            cells(&rows[2]),
            [GpioCell::Led { channel: "led1".into(), class: "gpio-led-off".into(), tooltip: "led1".into() }]
        );
        assert_eq!(
            cells(&rows[3]),
            [
                GpioCell::Label("Button".into()),
                GpioCell::Output {
                    channel: "button1".into(),
                    switch: None,
                    button: Some("Press".into()),
                    sensitive: true,
                    confirm: true,
                    hide: true
                }
            ]
        );
    }

    #[test]
    fn gpio_view_title_joins_labels_or_defaults() {
        let title = r#"[{"type": "label", "text": "My"}, {"type": "input", "channel": "led1"},
            {"type": "label", "text": "pins"}]"#;
        assert_eq!(gpio_view(&state(&fixture_with(title, RELAY_ROW, "0"))).0, "My pins");
        assert_eq!(gpio_view(&state(&fixture_with("[]", RELAY_ROW, "0"))).0, "GPIO");
    }

    #[test]
    fn gpio_view_led_on_and_offline() {
        let mut g = fixture();
        apply(&mut g, r#"{"state": {"inputs": {"led1": {"online": true, "state": true}}}}"#);
        assert_eq!(
            cells(&gpio_view(&g).1[2]),
            [GpioCell::Led { channel: "led1".into(), class: "gpio-led-green".into(), tooltip: "led1".into() }]
        );
        apply(&mut g, r#"{"state": {"inputs": {"led1": {"online": false, "state": true}}}}"#);
        assert_eq!(
            cells(&gpio_view(&g).1[2]),
            [GpioCell::Led { channel: "led1".into(), class: "gpio-led-offline".into(), tooltip: "led1".into() }]
        );
        g.inputs.clear();
        assert!(matches!(&cells(&gpio_view(&g).1[2])[0], GpioCell::Led { class, .. } if class == "gpio-led-offline"));
    }

    #[test]
    fn gpio_view_output_sensitivity() {
        let mut g = fixture();
        apply(&mut g, r#"{"state": {"outputs": {"relay1": {"online": true, "state": true, "busy": true}}}}"#);
        assert!(matches!(
            &cells(&gpio_view(&g).1[0])[1],
            GpioCell::Output { switch: Some(true), sensitive: false, .. }
        ));
        apply(&mut g, r#"{"state": {"outputs": {"relay1": {"online": false, "state": false, "busy": false}}}}"#);
        assert!(matches!(&cells(&gpio_view(&g).1[0])[1], GpioCell::Output { sensitive: false, .. }));
        g.outputs.clear();
        assert!(matches!(&cells(&gpio_view(&g).1[0])[1], GpioCell::Output { sensitive: false, .. }));
    }

    #[test]
    fn gpio_view_switch_and_button_together() {
        let (_, rows) = gpio_view(&state(&fixture_with(TITLE, RELAY_ROW, "0.5")));
        assert!(matches!(
            &cells(&rows[0])[1],
            GpioCell::Output { switch: Some(false), button: Some(text), .. } if text == "Click"
        ));
    }

    #[test]
    fn gpio_view_drops_unknown_outputs() {
        let row = r#"[{"type": "label", "text": "Relay"},
            {"type": "output", "channel": "gone", "text": "Click"},
            {"type": "output", "channel": "relay1", "text": "Click"}]"#;
        let (_, rows) = gpio_view(&state(&fixture_with(TITLE, row, "0")));
        let row = cells(&rows[0]);
        assert_eq!(row.len(), 2);
        assert!(matches!(&row[1], GpioCell::Output { channel, .. } if channel == "relay1"));
    }

    #[test]
    fn css_styles_every_led_class() {
        let colors = [
            GpioColor::Green,
            GpioColor::Yellow,
            GpioColor::Red,
            GpioColor::Blue,
            GpioColor::Cyan,
            GpioColor::Magenta,
            GpioColor::Pink,
            GpioColor::White,
        ];
        for class in colors
            .map(|c| format!("gpio-led-{}", color_name(c)))
            .iter()
            .map(String::as_str)
            .chain(["gpio-led-off", "gpio-led-offline"])
        {
            assert!(CSS.contains(&format!(".{class} ")), "{class} has no style");
        }
        assert_eq!(CONFIRM_QUESTION, "Are you sure you want to perform this action?");
    }

    #[test]
    fn gpio_action_mapping() {
        let (_, rows) = gpio_view(&fixture());
        let switch = &cells(&rows[0])[1];
        let button = &cells(&rows[3])[1];
        assert_eq!(
            gpio_action(switch, Some(true)),
            Some(DeviceCall::GpioSwitch { channel: "relay1".into(), state: true })
        );
        assert_eq!(gpio_action(button, None), Some(DeviceCall::GpioPulse { channel: "button1".into() }));
        assert_eq!(gpio_action(switch, None), None, "relay1 has no button");
        assert_eq!(gpio_action(button, Some(true)), None, "button1 has no switch");
        assert_eq!(gpio_action(&GpioCell::Label("Relay".into()), None), None);
    }
}
