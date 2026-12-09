//! System → Device settings… (spec section 5.3): the streamer and HID settings of the PiKVM.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::glib;
use kvmd_client::device::{DeviceCall, HidParams};
use kvmd_client::proto::device::{StreamerParams, StreamerSettings};
use kvmd_client::proto::kvmd::HidState;

use crate::ui::viewer::{Viewer, report};

/// How long after the last spin-row change the streamer call goes out.
pub const SETTINGS_DEBOUNCE: Duration = Duration::from_millis(600);

/// How long an answered edit waits for an event before the row shows the device state again anyway: a value that
/// didn't change makes kvmd send no event.
pub const SETTLED_GRACE: Duration = Duration::from_secs(2);

/// A mouse output's label (spec section 5.3); an unknown value shows as it is.
pub fn mouse_output_label(v: &str) -> String {
    match v {
        "usb" => "Absolute",
        "usb_win98" => "Absolute, Windows 98",
        "usb_rel" => "Relative",
        "ps2" => "PS/2",
        "disabled" => "Off",
        other => other,
    }
    .to_owned()
}

/// A keyboard output's label; an unknown value shows as it is.
pub fn keyboard_output_label(v: &str) -> String {
    match v {
        "usb" => "USB",
        "ps2" => "PS/2",
        "disabled" => "Off",
        other => other,
    }
    .to_owned()
}

/// A spin row: its value and range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpinView {
    pub value: i64,
    pub min: i64,
    pub max: i64,
}

/// The mouse "Mode" row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MouseView {
    /// The outputs to choose from, as (value, label) in kvmd's order, and the active one.
    Choice { options: Vec<(String, String)>, active: String },
    /// The output can't be switched: an informational row.
    Fixed { absolute: bool },
}

/// What the Device settings dialog shows; `None` hides a row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsView {
    pub quality: Option<SpinView>,
    pub fps: Option<SpinView>,
    /// The available resolutions and the active one.
    pub resolution: Option<(Vec<String>, String)>,
    pub h264_bitrate: Option<SpinView>,
    pub h264_gop: Option<SpinView>,
    pub mouse: Option<MouseView>,
    /// The keyboard outputs as (value, label), and the active one.
    pub keyboard: Option<(Vec<(String, String)>, String)>,
    /// Whether the jiggler is on, and its interval in seconds.
    pub jiggler: Option<(bool, u32)>,
    pub connected: Option<bool>,
}

/// The rows of spec section 5.3 for the streamer settings `s` and HID state `h`.
pub fn settings_view(s: Option<&StreamerSettings>, h: Option<&HidState>) -> SettingsView {
    let mut v = SettingsView::default();
    if let Some(s) = s {
        let p = &s.params;
        if s.features.quality {
            v.quality = p.quality.map(|q| SpinView { value: q.into(), min: 1, max: 100 });
        }
        let fps = s.limits.desired_fps;
        v.fps = p.desired_fps.map(|f| SpinView { value: f.into(), min: fps.min, max: fps.max });
        if s.features.resolution {
            v.resolution = p.resolution.clone().map(|r| (s.limits.available_resolutions.clone(), r));
        }
        if s.features.h264 {
            let spin = |value: Option<u32>, limits: Option<kvmd_client::proto::device::Range>| {
                let (value, limits) = (value?, limits?);
                Some(SpinView { value: value.into(), min: limits.min, max: limits.max })
            };
            v.h264_bitrate = spin(p.h264_bitrate, s.limits.h264_bitrate);
            v.h264_gop = spin(p.h264_gop, s.limits.h264_gop);
        }
    }
    if let Some(h) = h {
        let choices = |available: &[String], label: fn(&str) -> String| {
            available.iter().map(|o| (o.clone(), label(o))).collect::<Vec<_>>()
        };
        v.mouse = Some(if h.mouse_outputs.available.is_empty() {
            MouseView::Fixed { absolute: h.mouse_absolute }
        } else {
            MouseView::Choice {
                options: choices(&h.mouse_outputs.available, mouse_output_label),
                active: h.mouse_outputs.active.clone(),
            }
        });
        if !h.keyboard_outputs.available.is_empty() {
            v.keyboard = Some((
                choices(&h.keyboard_outputs.available, keyboard_output_label),
                h.keyboard_outputs.active.clone(),
            ));
        }
        if h.jiggler.enabled {
            v.jiggler = Some((h.jiggler.active, h.jiggler.interval));
        }
        v.connected = h.connected;
    }
    v
}

/// A streamer setting the dialog edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Quality,
    Fps,
    Resolution,
    H264Bitrate,
    H264Gop,
}

/// Where a field's edit is.
#[derive(Clone, Debug, PartialEq, Eq)]
enum EditState {
    /// Not sent yet: waits for the debounce.
    Pending(String),
    /// Sent, the call hasn't answered.
    InFlight,
    /// Sent, and an event arrived while it was the only call in flight: kvmd sends a change's event before its
    /// reply, so the event most likely carries it and the reply needs no further event.
    InFlightSeen,
    /// Answered at the instant given: the row waits for the next event, or `SETTLED_GRACE`, to show the device's
    /// value.
    Settled(Instant),
}

/// The streamer rows being edited (spec section 5.3): the spin rows are debounced, and a row being edited ignores
/// incoming state until its call has answered and its event has arrived (before or after the answer), so it doesn't
/// snap back. An answered edit whose event never comes (the value didn't change) is released after
/// `SETTLED_GRACE`.
#[derive(Debug, Default)]
pub struct SettingsEdits {
    fields: Vec<(Field, EditState)>,
    last_edit: Option<Instant>,
    /// Calls sent and not answered yet. Fields only settle once all have answered: an answer doesn't say which
    /// call it ends.
    calls: usize,
}

impl SettingsEdits {
    fn state(&self, f: Field) -> Option<&EditState> {
        self.fields.iter().find(|(g, _)| *g == f).map(|(_, s)| s)
    }

    fn set(&mut self, f: Field, state: EditState) {
        match self.fields.iter_mut().find(|(g, _)| *g == f) {
            Some((_, s)) => *s = state,
            None => self.fields.push((f, state)),
        }
    }

    /// The user changed spin row `f` to `value` at `now`.
    pub fn edit(&mut self, f: Field, value: String, now: Instant) {
        self.set(f, EditState::Pending(value));
        self.last_edit = Some(now);
    }

    /// Once the debounce has passed since the last edit, every pending field merged into one call; they are in
    /// flight from now on.
    pub fn due(&mut self, now: Instant) -> Option<StreamerParams> {
        if self.next_deadline().is_none_or(|deadline| now < deadline) {
            return None;
        }
        let mut p = StreamerParams::default();
        for (f, state) in &mut self.fields {
            if let EditState::Pending(value) = state {
                put(&mut p, *f, value);
                *state = EditState::InFlight;
            }
        }
        self.calls += 1;
        Some(p)
    }

    /// Field `f` (the resolution, which isn't debounced) is sent at once with `value`: the call to make.
    pub fn send_now(&mut self, f: Field, value: String) -> StreamerParams {
        let mut p = StreamerParams::default();
        put(&mut p, f, &value);
        self.set(f, EditState::InFlight);
        self.calls += 1;
        p
    }

    /// A call has answered at `now`. Once all have, fields whose event already arrived show the device state
    /// again; the others wait for the next event or `SETTLED_GRACE`.
    pub fn settled(&mut self, now: Instant) {
        self.calls = self.calls.saturating_sub(1);
        if self.calls == 0 {
            self.fields.retain(|(_, s)| *s != EditState::InFlightSeen);
            for (_, state) in &mut self.fields {
                if *state == EditState::InFlight {
                    *state = EditState::Settled(now);
                }
            }
        }
    }

    /// New streamer state arrived: settled fields show it again. With one call in flight the event is taken as
    /// that call's (kvmd sends it before the reply); with several it can't be told whose it is.
    pub fn event_arrived(&mut self) {
        self.fields.retain(|(_, s)| !matches!(s, EditState::Settled(_)));
        if self.calls == 1 {
            for (_, state) in &mut self.fields {
                if *state == EditState::InFlight {
                    *state = EditState::InFlightSeen;
                }
            }
        }
    }

    /// Settled fields older than `SETTLED_GRACE` at `now` show the device state again: their event isn't coming.
    pub fn release_settled(&mut self, now: Instant) {
        self.fields.retain(|(_, s)| !matches!(s, EditState::Settled(at) if now >= *at + SETTLED_GRACE));
    }

    /// When the next settled field is released by `release_settled`; `None` with none settled.
    pub fn next_release(&self) -> Option<Instant> {
        self.fields
            .iter()
            .filter_map(|(_, s)| match s {
                EditState::Settled(at) => Some(*at + SETTLED_GRACE),
                _ => None,
            })
            .min()
    }

    /// Whether row `f` keeps the user's value rather than the incoming state.
    pub fn shadows(&self, f: Field) -> bool {
        self.state(f).is_some()
    }

    /// When the pending fields are due; `None` with nothing pending.
    pub fn next_deadline(&self) -> Option<Instant> {
        let pending = self.fields.iter().any(|(_, s)| matches!(s, EditState::Pending(_)));
        pending.then(|| self.last_edit.map(|t| t + SETTINGS_DEBOUNCE)).flatten()
    }
}

/// Sets field `f` of `p` to `value`; a value that doesn't parse is left out.
fn put(p: &mut StreamerParams, f: Field, value: &str) {
    match f {
        Field::Quality => p.quality = value.parse().ok(),
        Field::Fps => p.desired_fps = value.parse().ok(),
        Field::Resolution => p.resolution = Some(value.to_owned()),
        Field::H264Bitrate => p.h264_bitrate = value.parse().ok(),
        Field::H264Gop => p.h264_gop = value.parse().ok(),
    }
}

/// The frame rate row's subtitle: kvmd's 0 means no limit.
pub fn fps_subtitle(min: i64) -> Option<&'static str> {
    (min == 0).then_some("0 means as fast as the source allows")
}

/// The jiggler row's subtitle.
pub fn jiggler_subtitle(interval: u32) -> String {
    format!("Moves the mouse slightly every {interval} s so the remote machine doesn't sleep")
}

/// The mouse row's title when the output can't be switched.
pub fn fixed_mouse_title(absolute: bool) -> &'static str {
    if absolute { "Mode: Absolute" } else { "Mode: Relative" }
}

/// A combo row and the values behind its labels.
pub(crate) struct Choice {
    pub(crate) row: adw::ComboRow,
    values: RefCell<Vec<String>>,
}

impl Choice {
    pub(crate) fn new(title: &str) -> Self {
        Choice { row: adw::ComboRow::builder().title(title).build(), values: RefCell::default() }
    }

    /// Shows `options` (value, label) with `active` selected; the model is only replaced when the options change.
    pub(crate) fn show(&self, options: &[(String, String)], active: &str) {
        let values: Vec<String> = options.iter().map(|(v, _)| v.clone()).collect();
        if *self.values.borrow() != values {
            let labels: Vec<&str> = options.iter().map(|(_, l)| l.as_str()).collect();
            self.row.set_model(Some(&gtk::StringList::new(&labels)));
            *self.values.borrow_mut() = values;
        }
        let selected = self.values.borrow().iter().position(|v| v == active);
        self.row.set_selected(selected.map_or(gtk::INVALID_LIST_POSITION, |i| i as u32));
    }

    pub(crate) fn selected_value(&self) -> Option<String> {
        self.values.borrow().get(self.row.selected() as usize).cloned()
    }
}

/// The open Device settings dialog's rows and edits. Owned by the dialog's `closed` handler, so it lives exactly as
/// long as the dialog is open; the viewer and the row handlers only hold weak references.
pub(crate) struct SettingsDialog {
    viewer: Weak<Viewer>,
    video: adw::PreferencesPage,
    stream_group: adw::PreferencesGroup,
    h264_group: adw::PreferencesGroup,
    spins: [(Field, adw::SpinRow); 4],
    resolution: Choice,
    hid: adw::PreferencesPage,
    mouse_group: adw::PreferencesGroup,
    mouse: Choice,
    mouse_fixed: adw::ActionRow,
    jiggler: adw::SwitchRow,
    keyboard_group: adw::PreferencesGroup,
    keyboard: Choice,
    connected: adw::SwitchRow,
    /// Set while rows are updated from the device state, so the changes aren't taken as the user's.
    updating: Cell<bool>,
    edits: RefCell<SettingsEdits>,
    /// The debounce timer of the pending spin edits.
    timer: RefCell<Option<glib::SourceId>>,
    /// The timer that releases answered edits whose event never came (`SETTLED_GRACE`).
    grace: RefCell<Option<glib::SourceId>>,
    /// The streamer settings last shown; a change is an event for `SettingsEdits`.
    last_streamer: RefCell<Option<StreamerSettings>>,
    /// Bumped when a new session forgets the edits: answers to calls of the older one then leave them alone.
    epoch: Cell<u64>,
}

impl SettingsDialog {
    fn spin(&self, f: Field) -> &adw::SpinRow {
        &self.spins.iter().find(|(g, _)| *g == f).expect("every spin field has a row").1
    }

    /// Shows the device state, except in rows with the user's edit in progress.
    pub(crate) fn refresh(&self, v: &Viewer) {
        let (streamer, hid, online) = {
            let d = v.device();
            (d.streamer.clone(), d.hid.clone(), d.online)
        };
        {
            let mut edits = self.edits.borrow_mut();
            if streamer.is_none() {
                // A new session cleared the device state: its edits are gone.
                *edits = SettingsEdits::default();
                self.epoch.set(self.epoch.get() + 1);
                self.stop_timers();
            }
            if *self.last_streamer.borrow() != streamer {
                edits.event_arrived();
                *self.last_streamer.borrow_mut() = streamer.clone();
            }
        }
        let view = settings_view(streamer.as_ref(), hid.as_ref());
        self.updating.set(true);
        self.show(&view);
        self.video.set_sensitive(online);
        self.hid.set_sensitive(online);
        self.updating.set(false);
    }

    fn show(&self, view: &SettingsView) {
        let edits = self.edits.borrow();
        for (f, spin) in [
            (Field::Quality, &view.quality),
            (Field::Fps, &view.fps),
            (Field::H264Bitrate, &view.h264_bitrate),
            (Field::H264Gop, &view.h264_gop),
        ] {
            let row = self.spin(f);
            row.set_visible(spin.is_some());
            if let Some(s) = spin {
                row.set_range(s.min as f64, s.max as f64);
                if !edits.shadows(f) {
                    row.set_value(s.value as f64);
                }
            }
        }
        if let Some(fps) = &view.fps {
            self.spin(Field::Fps).set_subtitle(fps_subtitle(fps.min).unwrap_or(""));
        }
        self.resolution.row.set_visible(view.resolution.is_some());
        if let Some((available, active)) = &view.resolution
            && !edits.shadows(Field::Resolution)
        {
            let options: Vec<(String, String)> = available.iter().map(|r| (r.clone(), r.clone())).collect();
            self.resolution.show(&options, active);
        }
        self.stream_group.set_visible(view.quality.is_some() || view.fps.is_some() || view.resolution.is_some());
        self.h264_group.set_visible(view.h264_bitrate.is_some() || view.h264_gop.is_some());
        self.video.set_visible(self.stream_group.is_visible() || self.h264_group.is_visible());

        self.mouse.row.set_visible(matches!(view.mouse, Some(MouseView::Choice { .. })));
        self.mouse_fixed.set_visible(matches!(view.mouse, Some(MouseView::Fixed { .. })));
        match &view.mouse {
            Some(MouseView::Choice { options, active }) => self.mouse.show(options, active),
            Some(MouseView::Fixed { absolute }) => self.mouse_fixed.set_title(fixed_mouse_title(*absolute)),
            None => {}
        }
        self.jiggler.set_visible(view.jiggler.is_some());
        if let Some((active, interval)) = view.jiggler {
            self.jiggler.set_active(active);
            self.jiggler.set_subtitle(&jiggler_subtitle(interval));
        }
        self.mouse_group.set_visible(view.mouse.is_some());
        self.keyboard_group.set_visible(view.keyboard.is_some());
        if let Some((options, active)) = &view.keyboard {
            self.keyboard.show(options, active);
        }
        self.connected.set_visible(view.connected.is_some());
        self.connected.set_active(view.connected.unwrap_or(false));
        self.hid.set_visible(view.mouse.is_some());
    }

    /// A spin row changed: debounce it.
    fn spin_changed(self: &Rc<Self>, f: Field) {
        if self.updating.get() {
            return;
        }
        let value = (self.spin(f).value().round() as i64).to_string();
        self.edits.borrow_mut().edit(f, value, Instant::now());
        self.schedule();
    }

    /// (Re)arms the debounce timer for the pending edits.
    fn schedule(self: &Rc<Self>) {
        if let Some(id) = self.timer.borrow_mut().take() {
            id.remove();
        }
        let Some(deadline) = self.edits.borrow().next_deadline() else { return };
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(deadline.saturating_duration_since(Instant::now()), move || {
            let Some(this) = weak.upgrade() else { return };
            // The source is gone once it has fired: forget it without removing it.
            this.timer.borrow_mut().take();
            let due = this.edits.borrow_mut().due(Instant::now());
            if let Some(params) = due {
                this.send_streamer(params);
            }
            this.schedule();
        });
        *self.timer.borrow_mut() = Some(id);
    }

    /// Removes the debounce and grace timers.
    fn stop_timers(&self) {
        for timer in [&self.timer, &self.grace] {
            if let Some(id) = timer.borrow_mut().take() {
                id.remove();
            }
        }
    }

    /// (Re)arms the grace timer for the settled edits: once it fires, they show the device state again.
    fn schedule_release(self: &Rc<Self>) {
        if let Some(id) = self.grace.borrow_mut().take() {
            id.remove();
        }
        let Some(at) = self.edits.borrow().next_release() else { return };
        let (weak, epoch) = (Rc::downgrade(self), self.epoch.get());
        let id = glib::timeout_add_local_once(at.saturating_duration_since(Instant::now()), move || {
            let Some(this) = weak.upgrade() else { return };
            // The source is gone once it has fired: forget it without removing it.
            this.grace.borrow_mut().take();
            if this.epoch.get() != epoch {
                return;
            }
            this.edits.borrow_mut().release_settled(Instant::now());
            if let Some(v) = this.viewer.upgrade() {
                this.refresh(&v);
            }
            this.schedule_release();
        });
        *self.grace.borrow_mut() = Some(id);
    }

    /// Sends the streamer `params`; the answer settles the fields in flight.
    fn send_streamer(self: &Rc<Self>, params: StreamerParams) {
        let Some(v) = self.viewer.upgrade() else { return };
        let call = DeviceCall::StreamerSetParams(params);
        let failed = report(call.describe());
        let (weak, epoch) = (Rc::downgrade(self), self.epoch.get());
        // `then` may run once a later session is current (a new login): the epoch tells.
        v.device_call(call, move |v, result| {
            if let Some(this) = weak.upgrade()
                && this.epoch.get() == epoch
            {
                let mut edits = this.edits.borrow_mut();
                edits.settled(Instant::now());
                if result.is_err() {
                    // No event will follow a refused change: show the device's values again now.
                    edits.event_arrived();
                }
                drop(edits);
                this.refresh(v);
                this.schedule_release();
            }
            failed(v, result);
        });
    }

    /// Sends an HID call at once. A failure shows the device's state again.
    fn send_hid(self: &Rc<Self>, call: DeviceCall) {
        let Some(v) = self.viewer.upgrade() else { return };
        let failed = report(call.describe());
        let weak = Rc::downgrade(self);
        v.device_call(call, move |v, result| {
            if result.is_err()
                && let Some(this) = weak.upgrade()
            {
                this.refresh(v);
            }
            failed(v, result);
        });
    }

    /// The dialog closed: an edit still waiting for its debounce goes out now.
    fn closed(self: &Rc<Self>) {
        self.stop_timers();
        let due = {
            let mut edits = self.edits.borrow_mut();
            edits.next_deadline().and_then(|deadline| edits.due(deadline))
        };
        if let Some(params) = due {
            self.send_streamer(params);
        }
    }
}

fn spin_row(title: &str, subtitle: Option<&str>, step: f64) -> adw::SpinRow {
    let row = adw::SpinRow::with_range(0.0, 1.0, step);
    row.set_title(title);
    if let Some(s) = subtitle {
        row.set_subtitle(s);
    }
    row
}

fn group(title: &str) -> adw::PreferencesGroup {
    adw::PreferencesGroup::builder().title(title).build()
}

/// Opens System → Device settings…, unless it is open already.
pub(crate) fn open(viewer: &Rc<Viewer>) {
    if viewer.settings_dialog.borrow().upgrade().is_some() {
        return;
    }
    let dialog = adw::PreferencesDialog::builder().title("Device settings").build();

    let video = adw::PreferencesPage::builder().title("Video").icon_name("video-display-symbolic").build();
    let stream_group = group("Stream");
    stream_group.set_description(Some("Changing these restarts the PiKVM's video stream."));
    let quality = spin_row("JPEG quality", None, 5.0);
    let fps = spin_row("Frame rate limit", None, 1.0);
    let resolution = Choice::new("Resolution");
    stream_group.add(&quality);
    stream_group.add(&fps);
    stream_group.add(&resolution.row);
    let h264_group = group("H.264");
    let bitrate = spin_row("Bitrate", Some("kbit/s"), 100.0);
    let gop = spin_row("Keyframe interval", Some("GOP"), 1.0);
    h264_group.add(&bitrate);
    h264_group.add(&gop);
    video.add(&stream_group);
    video.add(&h264_group);

    let hid = adw::PreferencesPage::builder().title("Keyboard & mouse").icon_name("input-keyboard-symbolic").build();
    let mouse_group = group("Mouse");
    let mouse = Choice::new("Mode");
    let mouse_fixed = adw::ActionRow::builder().subtitle("This PiKVM can't switch the mouse mode").build();
    let jiggler = adw::SwitchRow::builder().title("Mouse jiggler").build();
    mouse_group.add(&mouse.row);
    mouse_group.add(&mouse_fixed);
    mouse_group.add(&jiggler);
    let keyboard_group = group("Keyboard");
    let keyboard = Choice::new("Output");
    keyboard_group.add(&keyboard.row);
    let connection_group = group("Connection");
    let connected = adw::SwitchRow::builder().title("Connected to the remote machine").build();
    let reset = adw::ActionRow::builder().title("Reset keyboard and mouse").activatable(true).build();
    connection_group.add(&connected);
    connection_group.add(&reset);
    hid.add(&mouse_group);
    hid.add(&keyboard_group);
    hid.add(&connection_group);

    dialog.add(&video);
    dialog.add(&hid);

    let this = Rc::new(SettingsDialog {
        viewer: Rc::downgrade(viewer),
        video,
        stream_group,
        h264_group,
        spins: [(Field::Quality, quality), (Field::Fps, fps), (Field::H264Bitrate, bitrate), (Field::H264Gop, gop)],
        resolution,
        hid,
        mouse_group,
        mouse,
        mouse_fixed,
        jiggler,
        keyboard_group,
        keyboard,
        connected,
        updating: Cell::new(false),
        edits: RefCell::default(),
        timer: RefCell::new(None),
        grace: RefCell::new(None),
        last_streamer: RefCell::new(None),
        epoch: Cell::new(0),
    });

    for (f, row) in &this.spins {
        let (weak, f) = (Rc::downgrade(&this), *f);
        row.connect_value_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.spin_changed(f);
            }
        });
    }
    let weak = Rc::downgrade(&this);
    this.resolution.row.connect_selected_notify(move |_| {
        let Some(this) = weak.upgrade() else { return };
        if this.updating.get() {
            return;
        }
        if let Some(value) = this.resolution.selected_value() {
            let params = this.edits.borrow_mut().send_now(Field::Resolution, value);
            this.send_streamer(params);
        }
    });
    let weak = Rc::downgrade(&this);
    this.mouse.row.connect_selected_notify(move |_| {
        let Some(this) = weak.upgrade() else { return };
        if let Some(value) = this.mouse.selected_value().filter(|_| !this.updating.get()) {
            this.send_hid(DeviceCall::HidSetParams(HidParams { mouse_output: Some(value), ..HidParams::default() }));
        }
    });
    let weak = Rc::downgrade(&this);
    this.keyboard.row.connect_selected_notify(move |_| {
        let Some(this) = weak.upgrade() else { return };
        if let Some(value) = this.keyboard.selected_value().filter(|_| !this.updating.get()) {
            this.send_hid(DeviceCall::HidSetParams(HidParams { keyboard_output: Some(value), ..HidParams::default() }));
        }
    });
    let weak = Rc::downgrade(&this);
    this.jiggler.connect_active_notify(move |row| {
        let Some(this) = weak.upgrade() else { return };
        if !this.updating.get() {
            this.send_hid(DeviceCall::HidSetParams(HidParams {
                jiggler: Some(row.is_active()),
                ..HidParams::default()
            }));
        }
    });
    let weak = Rc::downgrade(&this);
    this.connected.connect_active_notify(move |row| {
        let Some(this) = weak.upgrade() else { return };
        if !this.updating.get() {
            this.send_hid(DeviceCall::HidSetConnected(row.is_active()));
        }
    });
    let weak = Rc::downgrade(&this);
    reset.connect_activated(move |_| {
        if let Some(this) = weak.upgrade() {
            this.send_hid(DeviceCall::HidReset);
        }
    });

    *viewer.settings_dialog.borrow_mut() = Rc::downgrade(&this);
    this.refresh(viewer);
    // The only strong reference: dropped once the dialog has closed.
    let owner = RefCell::new(Some(this));
    dialog.connect_closed(move |_| {
        if let Some(this) = owner.borrow_mut().take() {
            this.closed();
        }
    });
    viewer.window().track_bar_dialog(&dialog);
    dialog.present(Some(viewer.window().window()));
}

#[cfg(test)]
mod tests {
    use kvmd_client::proto::kvmd::{KvmdEvent, parse_kvmd_text};

    use super::*;

    /// The full `streamer` state of spec section 4.6.
    fn streamer() -> StreamerSettings {
        let text = r#"{"event_type":"streamer","event":{
            "features": {"quality": true, "resolution": false, "h264": true},
            "limits": {"desired_fps": {"min": 0, "max": 70},
                       "h264_bitrate": {"min": 25, "max": 20000}, "h264_gop": {"min": 0, "max": 60}},
            "params": {"quality": 80, "desired_fps": 40, "h264_bitrate": 5000, "h264_gop": 30},
            "snapshot": {"saved": null}}}"#;
        let KvmdEvent::Streamer(p) = parse_kvmd_text(text).expect("parses") else { panic!("not a streamer event") };
        let mut s = StreamerSettings::default();
        s.apply(&p.settings.expect("has settings"));
        s
    }

    /// The full OTG `hid` state of spec section 4.5.
    fn hid() -> HidState {
        let text = r#"{"event_type":"hid","event":{"enabled": true, "online": true, "busy": false, "connected": null,
            "keyboard": {"online": true, "leds": {"caps": false, "scroll": false, "num": false},
                         "outputs": {"available": [], "active": ""}},
            "mouse": {"online": true, "absolute": true,
                      "outputs": {"available": ["usb", "usb_rel"], "active": "usb"}},
            "jiggler": {"enabled": true, "active": false, "interval": 60}}}"#;
        let KvmdEvent::Hid(p) = parse_kvmd_text(text).expect("parses") else { panic!("not a hid event") };
        let mut h = HidState::default();
        h.apply(&p);
        h
    }

    fn spin(value: i64, min: i64, max: i64) -> Option<SpinView> {
        Some(SpinView { value, min, max })
    }

    #[test]
    fn settings_view_from_fixtures() {
        let (s, h) = (streamer(), hid());
        let v = settings_view(Some(&s), Some(&h));
        assert_eq!(v.quality, spin(80, 1, 100));
        assert_eq!(v.fps, spin(40, 0, 70));
        assert_eq!(v.resolution, None);
        assert_eq!(v.h264_bitrate, spin(5000, 25, 20000));
        assert_eq!(v.h264_gop, spin(30, 0, 60));
        assert_eq!(
            v.mouse,
            Some(MouseView::Choice {
                options: vec![("usb".into(), "Absolute".into()), ("usb_rel".into(), "Relative".into())],
                active: "usb".into(),
            })
        );
        assert_eq!(v.keyboard, None);
        assert_eq!(v.jiggler, Some((false, 60)));
        assert_eq!(v.connected, None);

        let mut no_h264 = s.clone();
        no_h264.features.h264 = false;
        let v = settings_view(Some(&no_h264), None);
        assert_eq!((v.h264_bitrate, v.h264_gop), (None, None));
        assert_eq!(v.mouse, None, "no hid state, no hid rows");

        let mut fixed = h.clone();
        fixed.mouse_outputs.available.clear();
        assert_eq!(settings_view(None, Some(&fixed)).mouse, Some(MouseView::Fixed { absolute: true }));

        let mut no_jiggler = h.clone();
        no_jiggler.jiggler.enabled = false;
        assert_eq!(settings_view(None, Some(&no_jiggler)).jiggler, None);

        let none = settings_view(None, None);
        assert_eq!(none, SettingsView::default());
    }

    #[test]
    fn settings_view_optional_rows() {
        let mut s = streamer();
        s.features.quality = false;
        s.features.resolution = true;
        s.limits.available_resolutions = vec!["1920x1080".into(), "1280x720".into()];
        s.params.resolution = Some("1280x720".into());
        let mut h = hid();
        h.keyboard_outputs.available = vec!["usb".into(), "disabled".into()];
        h.keyboard_outputs.active = "usb".into();
        h.connected = Some(true);
        let v = settings_view(Some(&s), Some(&h));
        assert_eq!(v.quality, None);
        assert_eq!(v.resolution, Some((vec!["1920x1080".into(), "1280x720".into()], "1280x720".into())));
        assert_eq!(
            v.keyboard,
            Some((vec![("usb".into(), "USB".into()), ("disabled".into(), "Off".into())], "usb".into()))
        );
        assert_eq!(v.connected, Some(true));
    }

    #[test]
    fn row_copy() {
        assert_eq!(fps_subtitle(0), Some("0 means as fast as the source allows"));
        assert_eq!(fps_subtitle(1), None);
        assert_eq!(jiggler_subtitle(60), "Moves the mouse slightly every 60 s so the remote machine doesn't sleep");
        assert_eq!(fixed_mouse_title(true), "Mode: Absolute");
        assert_eq!(fixed_mouse_title(false), "Mode: Relative");
    }

    #[test]
    fn output_labels_known_and_unknown() {
        let mouse = [
            ("usb", "Absolute"),
            ("usb_win98", "Absolute, Windows 98"),
            ("usb_rel", "Relative"),
            ("ps2", "PS/2"),
            ("disabled", "Off"),
            ("hdmi_cec", "hdmi_cec"),
        ];
        for (v, label) in mouse {
            assert_eq!(mouse_output_label(v), label);
        }
        for (v, label) in [("usb", "USB"), ("ps2", "PS/2"), ("disabled", "Off"), ("hdmi_cec", "hdmi_cec")] {
            assert_eq!(keyboard_output_label(v), label);
        }
    }

    #[test]
    fn debounce_merges_spin_changes() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut e = SettingsEdits::default();
        assert_eq!(e.next_deadline(), None);
        e.edit(Field::Quality, "70".into(), t0);
        e.edit(Field::Fps, "30".into(), t0 + ms(300));
        assert_eq!(e.next_deadline(), Some(t0 + ms(900)));
        assert_eq!(e.due(t0 + ms(800)), None);
        assert_eq!(
            e.due(t0 + ms(900)),
            Some(StreamerParams { quality: Some(70), desired_fps: Some(30), ..StreamerParams::default() })
        );
        assert_eq!(e.due(t0 + ms(2000)), None, "sent once");
        assert_eq!(e.next_deadline(), None);
    }

    #[test]
    fn edits_shadow_incoming_state_until_settled() {
        let t0 = Instant::now();
        let t1 = t0 + SETTINGS_DEBOUNCE;
        let mut e = SettingsEdits::default();
        assert!(!e.shadows(Field::Quality));
        e.edit(Field::Quality, "70".into(), t0);
        assert!(e.shadows(Field::Quality), "pending");
        assert!(!e.shadows(Field::Fps));
        e.event_arrived();
        assert!(e.shadows(Field::Quality), "an event doesn't end a pending edit");
        assert!(e.due(t1).is_some());
        assert!(e.shadows(Field::Quality), "in flight");
        e.settled(t1);
        assert!(e.shadows(Field::Quality), "settled, waiting for the next event");
        assert_eq!(e.next_release(), Some(t1 + SETTLED_GRACE));
        e.event_arrived();
        assert!(!e.shadows(Field::Quality));
        assert_eq!(e.next_release(), None);
    }

    #[test]
    fn event_before_reply_releases_on_reply() {
        let t0 = Instant::now();
        let t1 = t0 + SETTINGS_DEBOUNCE;
        let mut e = SettingsEdits::default();
        e.edit(Field::Quality, "70".into(), t0);
        assert!(e.due(t1).is_some());
        e.event_arrived();
        assert!(e.shadows(Field::Quality), "an event doesn't end an edit in flight");
        e.settled(t1);
        assert!(!e.shadows(Field::Quality), "its event came first: no further event is needed");
        assert_eq!(e.next_release(), None);
    }

    #[test]
    fn reply_without_event_releases_after_grace() {
        let t0 = Instant::now();
        let t1 = t0 + SETTINGS_DEBOUNCE;
        let mut e = SettingsEdits::default();
        e.edit(Field::Fps, "30".into(), t0);
        assert!(e.due(t1).is_some());
        e.settled(t1);
        assert_eq!(e.next_release(), Some(t1 + SETTLED_GRACE));
        e.release_settled(t1 + SETTLED_GRACE - Duration::from_millis(1));
        assert!(e.shadows(Field::Fps), "still within the grace");
        e.release_settled(t1 + SETTLED_GRACE);
        assert!(!e.shadows(Field::Fps), "the value didn't change: no event came");
        assert_eq!(e.next_release(), None);
    }

    #[test]
    fn grace_leaves_pending_and_in_flight_edits() {
        let t0 = Instant::now();
        let mut e = SettingsEdits::default();
        e.send_now(Field::Resolution, "1280x720".into());
        e.edit(Field::Quality, "50".into(), t0);
        e.release_settled(t0 + 10 * SETTLED_GRACE);
        assert!(e.shadows(Field::Resolution), "in flight");
        assert!(e.shadows(Field::Quality), "pending");
    }

    #[test]
    fn resolution_sends_at_once_and_shadows() {
        let t0 = Instant::now();
        let t1 = t0 + SETTINGS_DEBOUNCE;
        let mut e = SettingsEdits::default();
        let p = e.send_now(Field::Resolution, "1280x720".into());
        assert_eq!(p, StreamerParams { resolution: Some("1280x720".into()), ..StreamerParams::default() });
        assert!(e.shadows(Field::Resolution));
        assert_eq!(e.next_deadline(), None, "nothing to debounce");
        e.edit(Field::Quality, "50".into(), t0);
        assert!(e.due(t1).is_some());
        e.event_arrived();
        assert!(e.shadows(Field::Resolution), "two calls in flight: the event can't be told whose");
        e.settled(t1);
        e.event_arrived();
        assert!(e.shadows(Field::Resolution), "one of two calls answered: both stay in flight");
        e.settled(t1);
        assert!(!e.shadows(Field::Resolution), "the event with one call left in flight was its");
        assert!(!e.shadows(Field::Quality));
    }

    #[test]
    fn edit_during_flight_stays_pending() {
        let t0 = Instant::now();
        let mut e = SettingsEdits::default();
        e.edit(Field::Quality, "70".into(), t0);
        assert!(e.due(t0 + SETTINGS_DEBOUNCE).is_some());
        e.edit(Field::Quality, "60".into(), t0 + SETTINGS_DEBOUNCE);
        e.settled(t0 + SETTINGS_DEBOUNCE);
        e.event_arrived();
        assert!(e.shadows(Field::Quality), "the newer value hasn't been sent");
        assert_eq!(e.due(t0 + 2 * SETTINGS_DEBOUNCE).and_then(|p| p.quality), Some(60));
    }
}
