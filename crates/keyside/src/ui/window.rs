//! The viewer window: header bar, command bar, video picture, on-screen keyboard, status card and full-screen
//! handling.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Instant;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use kvmd_client::stream::{LocalSupport, StreamMode};

use crate::profiles::BarPosition;
use crate::ui::bar::{self, CommandBar};
use crate::ui::bar_reveal::{BarReveal, EDGE_PX};
use crate::ui::icons;
use crate::ui::onscreen::{self, Keyboard};
use crate::ui::status::DotState;
use crate::ui::viewer::BarUse;
use crate::ui::zoom::ZoomView;

/// Spec section 6 copy.
const RELATIVE_MOUSE_BANNER: &str = "The PiKVM mouse is in relative mode. Switch it to absolute mode in the PiKVM web UI (System menu) to control the pointer.";

/// The relative-mouse banner's text and button label: with a button when the mouse can be switched to `usb`.
pub fn relative_mouse_banner(can_switch: bool) -> (&'static str, Option<&'static str>) {
    if can_switch {
        ("The PiKVM mouse is in relative mode, so the pointer can't follow yours.", Some("Use absolute"))
    } else {
        (RELATIVE_MOUSE_BANNER, None)
    }
}

const CSS: &str = ".video-area { background: black; }\n\
    .status-card { background: rgba(0, 0, 0, 0.75); color: white; border-radius: 12px; padding: 16px 24px; }";

/// Hints for the Stream menu items this machine can't play (spec section 5.4).
const NEEDS_WEBRTC: &str = "needs GStreamer WebRTC plugins (libnice)";
const NEEDS_JPEG: &str = "needs GStreamer JPEG plugins";
/// Hint for Play sound when this machine can't decode the device's sound (spec section 6).
pub(crate) const NEEDS_OPUS: &str = "needs GStreamer Opus plugins";
const PLAY_SOUND: &str = "Play sound (WebRTC)";

pub(crate) const STREAM_MODES: [StreamMode; 4] =
    [StreamMode::Auto, StreamMode::Direct, StreamMode::WebRtc, StreamMode::Mjpeg];

pub struct ViewerWindow {
    window: adw::ApplicationWindow,
    picture: gtk::Picture,
    /// Shows the picture, zoomed in by pinching.
    view: ZoomView,
    card: gtk::Label,
    banner: adw::Banner,
    stream_banner: adw::Banner,
    title: adw::WindowTitle,
    stream_action: gio::SimpleAction,
    play_audio_action: gio::SimpleAction,
    bar_position_action: gio::SimpleAction,
    /// Whether the on-screen keyboard is shown.
    keyboard_action: gio::SimpleAction,
    placement: Rc<BarPlacement>,
}

type BarUseCallback = Box<dyn Fn(BarUse)>;

/// Where the command bar sits and whether it is revealed. Windowed, it is part of the layout on its side: under
/// the header (top), a bottom bar (bottom), or a strip beside the video (left, right). In full screen it floats
/// over the video on its edge, shown and hidden by `BarReveal`.
struct BarPlacement {
    bar: Rc<CommandBar>,
    /// The header and, when windowed at the top, the bar under it.
    top: gtk::Box,
    /// The toolbar's bottom bar: holds the bar when windowed at the bottom, otherwise empty.
    bottom: gtk::Box,
    /// The toolbar's content: the video and, when windowed at the left or right, the bar beside it.
    content: gtk::Box,
    overlay: gtk::Overlay,
    position: Cell<BarPosition>,
    fullscreen: Cell<bool>,
    reveal: RefCell<BarReveal>,
    /// The single pending `BarReveal` deadline.
    timer: RefCell<Option<glib::SourceId>>,
    /// Last pointer-at-edge value fed to `reveal`, to skip repeated motion events.
    at_edge: Cell<bool>,
    /// Last pointer-on-bar value fed to `reveal`, to skip repeated motion events over the bar.
    on_bar: Cell<bool>,
    /// Whether one of the bar's popovers is open.
    menu: Cell<bool>,
    /// How many dialogs from the bar (and their prompts) are open.
    dialogs: Cell<u32>,
    /// Last notice-showing value fed to `reveal`.
    notice: Cell<bool>,
    /// Told whenever the pointer-on-bar or menu-open state may have changed.
    use_changed: RefCell<Vec<BarUseCallback>>,
    /// The tablet tabs. Offered in unpinned full screen while the bar is hidden, when touch is in play.
    tabs: gtk::Box,
    /// Shows the bar.
    tab: gtk::Button,
    /// Shows the on-screen keyboard, while it is hidden.
    keyboard_tab: gtk::Button,
    keyboard: Rc<Keyboard>,
    /// The seat has a touchscreen, or a touch has been seen this session.
    touch: Cell<bool>,
}

/// Whether the pointer at (`x`, `y`) in a `w`×`h` area is within `EDGE_PX` of the edge a `pos` bar sits on.
pub fn at_edge(pos: BarPosition, x: f64, y: f64, w: f64, h: f64) -> bool {
    match pos {
        BarPosition::Top => y <= EDGE_PX,
        BarPosition::Bottom => y >= h - EDGE_PX,
        BarPosition::Left => x <= EDGE_PX,
        BarPosition::Right => x >= w - EDGE_PX,
    }
}

impl BarPlacement {
    /// Applies `f` to the reveal state, then shows or hides the bar and reschedules the deadline.
    fn update(self: &Rc<Self>, f: impl FnOnce(&mut BarReveal, Instant)) {
        f(&mut self.reveal.borrow_mut(), Instant::now());
        self.apply();
    }

    fn apply(self: &Rc<Self>) {
        let now = Instant::now();
        let (visible, deadline) = {
            let mut reveal = self.reveal.borrow_mut();
            (reveal.poll(now), reveal.next_deadline())
        };
        self.bar.widget().set_reveal_child(visible);
        self.tabs.set_visible(self.fullscreen.get() && !visible && self.touch.get());
        self.keyboard_tab.set_visible(!self.keyboard.widget().is_visible());
        if let Some(old) = self.timer.borrow_mut().take() {
            old.remove();
        }
        if let Some(deadline) = deadline {
            let weak: Weak<Self> = Rc::downgrade(self);
            let id = glib::timeout_add_local_once(deadline.saturating_duration_since(now), move || {
                if let Some(this) = weak.upgrade() {
                    // The source is gone once it has fired: forget it without removing it.
                    *this.timer.borrow_mut() = None;
                    this.apply();
                }
            });
            *self.timer.borrow_mut() = Some(id);
        }
    }

    /// The bar's use: an open dialog from the bar counts like an open popover.
    fn bar_use(&self) -> BarUse {
        BarUse { pointer_on_bar: self.on_bar.get(), menu_open: self.menu.get() || self.dialogs.get() > 0 }
    }

    fn notify_use(&self) {
        let u = self.bar_use();
        for f in self.use_changed.borrow().iter() {
            f(u);
        }
    }

    /// A touch has arrived: the tabs and the bar's touch toggles are offered from now on.
    fn touch_seen(self: &Rc<Self>) {
        if !self.touch.replace(true) {
            self.bar.set_touch_visible(true);
            self.apply();
        }
    }

    /// A touch on the picture: if the bar is showing because of a tab tap, hides it and returns true (the touch is
    /// consumed).
    fn tap_outside(self: &Rc<Self>) -> bool {
        if !self.reveal.borrow().shown_by_tap() {
            return false;
        }
        self.update(|r, now| r.tap_outside(now));
        true
    }

    /// Puts the tabs at the centre of the bar's edge, shaped for it.
    fn place_tabs(&self, pos: BarPosition) {
        let (halign, valign) = match pos {
            BarPosition::Top => (gtk::Align::Center, gtk::Align::Start),
            BarPosition::Bottom => (gtk::Align::Center, gtk::Align::End),
            BarPosition::Left => (gtk::Align::Start, gtk::Align::Center),
            BarPosition::Right => (gtk::Align::End, gtk::Align::Center),
        };
        let along = if pos.is_vertical() { gtk::Orientation::Vertical } else { gtk::Orientation::Horizontal };
        self.tabs.set_halign(halign);
        self.tabs.set_valign(valign);
        self.tabs.set_orientation(along);
        for side in BarPosition::ALL {
            self.tabs.remove_css_class(side.as_str());
        }
        self.tabs.add_css_class(pos.as_str());
    }

    /// Moves the bar to where the current position and full-screen state put it.
    fn place(&self) {
        let revealer = self.bar.widget();
        if let Some(parent) = revealer.parent() {
            if let Some(overlay) = parent.downcast_ref::<gtk::Overlay>() {
                overlay.remove_overlay(revealer);
            } else if let Some(container) = parent.downcast_ref::<gtk::Box>() {
                container.remove(revealer);
            }
        }
        let pos = self.position.get();
        if self.fullscreen.get() {
            let (halign, valign) = match pos {
                BarPosition::Top => (gtk::Align::Center, gtk::Align::Start),
                BarPosition::Bottom => (gtk::Align::Center, gtk::Align::End),
                BarPosition::Left => (gtk::Align::Start, gtk::Align::Center),
                BarPosition::Right => (gtk::Align::End, gtk::Align::Center),
            };
            revealer.set_halign(halign);
            revealer.set_valign(valign);
            self.overlay.add_overlay(revealer);
        } else {
            revealer.set_halign(gtk::Align::Fill);
            revealer.set_valign(gtk::Align::Fill);
            match pos {
                BarPosition::Top => self.top.append(revealer),
                BarPosition::Bottom => self.bottom.append(revealer),
                BarPosition::Left => self.content.prepend(revealer),
                BarPosition::Right => self.content.append(revealer),
            }
        }
    }

    /// Re-places the bar, then lets `f` update the reveal state with the pointer forgotten. Reparenting under the
    /// pointer (e.g. the bar's own full-screen button, or its System menu) may never deliver a leave, and GTK may
    /// go on reporting the pointer as inside, so the pointer is forgotten and, once the next frame has laid the bar
    /// out in its new place, its actual position is checked.
    fn relocate(self: &Rc<Self>, f: impl FnOnce(&mut BarReveal, Instant)) {
        self.place();
        self.at_edge.set(false);
        self.on_bar.set(false);
        self.update(|r, now| {
            r.pointer_on_bar(false, now);
            r.pointer_at_edge(false, now);
            f(r, now);
        });
        self.notify_use();
        self.recheck_pointer_after_paint();
    }

    fn set_fullscreen(self: &Rc<Self>, on: bool) {
        self.fullscreen.set(on);
        self.bar.set_floating(on);
        self.bar.set_pin_visible(on);
        self.relocate(|r, now| r.set_fullscreen(on, now));
    }

    fn set_position(self: &Rc<Self>, pos: BarPosition) {
        if self.position.replace(pos) == pos {
            return;
        }
        self.bar.set_position(pos);
        self.place_tabs(pos);
        self.relocate(|_, _| {});
    }

    fn set_pointer_on_bar(self: &Rc<Self>, on: bool) {
        if self.on_bar.replace(on) != on {
            self.update(|r, now| r.pointer_on_bar(on, now));
            self.notify_use();
        }
    }

    /// When a bar popover closes, GTK may go on counting the pointer as over the bar (it was over the popover,
    /// which belongs to the bar) with no leave to follow, so the bar would never hide: take the pointer's actual
    /// position once the next frame is drawn.
    fn set_menu_open(self: &Rc<Self>, open: bool) {
        self.menu.set(open);
        self.update(|r, now| r.menu_open(open, now));
        self.notify_use();
        if !open {
            self.recheck_pointer_after_paint();
        }
    }

    /// A dialog from the bar opened (`true`) or closed. While any is open the bar stays up and counts as in use, so
    /// its opening releases held input; when the last one closes the pointer is re-checked as after a popover.
    fn dialog_changed(self: &Rc<Self>, opened: bool) {
        let before = self.dialogs.get();
        let after = if opened { before + 1 } else { before.saturating_sub(1) };
        self.dialogs.set(after);
        if (before > 0) == (after > 0) {
            return;
        }
        let open = after > 0;
        self.update(|r, now| r.dialog_open(open, now));
        self.notify_use();
        if !open {
            self.recheck_pointer_after_paint();
        }
    }

    /// After the next frame has been laid out and drawn, feeds whether the pointer is really over the bar.
    fn recheck_pointer_after_paint(self: &Rc<Self>) {
        let Some(clock) = self.overlay.frame_clock() else { return };
        let handler: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::default();
        let (weak, once) = (Rc::downgrade(self), handler.clone());
        let id = clock.connect_after_paint(move |clock| {
            if let Some(id) = once.take() {
                clock.disconnect(id);
            }
            if let Some(this) = weak.upgrade() {
                this.set_pointer_on_bar(this.bar.contains_pointer());
            }
        });
        handler.replace(Some(id));
        self.overlay.queue_draw();
    }

    fn set_pointer_at_edge(self: &Rc<Self>, at_edge: bool) {
        if self.at_edge.replace(at_edge) != at_edge {
            self.update(|r, now| r.pointer_at_edge(at_edge, now));
        }
    }
}

/// Lays the window out for its actual full-screen state. Driven by the window's `fullscreened` property, not by
/// our own requests, so leaving full screen by other means (the title-bar button, a system shortcut or gesture,
/// the window manager) restores the header and the docked bar too.
fn apply_fullscreen(toolbar: &adw::ToolbarView, placement: &Rc<BarPlacement>, action: &gio::SimpleAction, on: bool) {
    toolbar.set_reveal_top_bars(!on);
    toolbar.set_reveal_bottom_bars(!on);
    placement.set_fullscreen(on);
    action.set_state(&on.to_variant());
}

/// The "Stream" menu section: radio items on `win.stream`, then Play sound on `win.play-audio`. What this machine
/// can't play points at a disabled action with the reason as tooltip.
fn stream_section(local: LocalSupport, audio: bool) -> gio::Menu {
    let section = gio::Menu::new();
    for mode in STREAM_MODES {
        let hint = match mode {
            StreamMode::WebRtc if !local.webrtc => Some(NEEDS_WEBRTC),
            StreamMode::Mjpeg if !local.mjpeg => Some(NEEDS_JPEG),
            _ => None,
        };
        let action = if hint.is_some() { "win.stream-unavailable" } else { "win.stream" };
        let item = gio::MenuItem::new(Some(mode.label()), None);
        item.set_action_and_target_value(Some(action), Some(&mode.as_str().to_variant()));
        if let Some(hint) = hint {
            item.set_attribute_value("tooltip", Some(&hint.to_variant()));
        }
        section.append_item(&item);
    }
    let item = gio::MenuItem::new(Some(PLAY_SOUND), None);
    if audio {
        item.set_detailed_action("win.play-audio");
    } else {
        item.set_detailed_action("win.play-audio-unavailable");
        item.set_attribute_value("tooltip", Some(&NEEDS_OPUS.to_variant()));
    }
    section.append_item(&item);
    section
}

/// The "Bar position" submenu: radio items on `win.bar-position`.
fn bar_position_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    for pos in BarPosition::ALL {
        let label = match pos {
            BarPosition::Top => "Top",
            BarPosition::Bottom => "Bottom",
            BarPosition::Left => "Left",
            BarPosition::Right => "Right",
        };
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some("win.bar-position"), Some(&pos.as_str().to_variant()));
        menu.append_item(&item);
    }
    menu
}

/// The System menu's device section: Device settings…, Reset video stream, Save screenshot….
fn device_section() -> gio::Menu {
    let section = gio::Menu::new();
    section.append(Some("Device settings…"), Some("win.device-settings"));
    section.append(Some("Reset video stream"), Some("win.reset-stream"));
    section.append(Some("Save screenshot…"), Some("win.save-screenshot"));
    section
}

/// The System menu's last section: "Edit PiKVM…" (app.edit-profile, for profile `name`), "PiKVMs…" (app.profiles),
/// then "Quit" (app.quit).
fn app_section(name: &str) -> gio::Menu {
    let section = gio::Menu::new();
    let edit = gio::MenuItem::new(Some("Edit PiKVM…"), None);
    edit.set_action_and_target_value(Some("app.edit-profile"), Some(&name.to_variant()));
    section.append_item(&edit);
    section.append(Some("PiKVMs…"), Some("app.profiles"));
    section.append(Some("Quit"), Some("app.quit"));
    section
}

impl ViewerWindow {
    /// `title` is the profile's name, which the System menu's Edit PiKVM… names.
    pub fn new(
        app: &adw::Application,
        title: &str,
        paintable: &gdk::Paintable,
        local: LocalSupport,
        mode: StreamMode,
        play_audio: bool,
        audio: bool,
    ) -> Rc<ViewerWindow> {
        let provider = gtk::CssProvider::new();
        let css = [CSS, bar::CSS, onscreen::CSS, crate::ui::power::CSS, crate::ui::gpio::CSS];
        provider.load_from_string(&css.join("\n"));
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }

        let system_menu = gio::Menu::new();
        system_menu.append_section(Some("Stream"), &stream_section(local, audio));
        system_menu.append_section(None, &device_section());
        let bar_section = gio::Menu::new();
        bar_section.append_submenu(Some("Bar position"), &bar_position_menu());
        system_menu.append_section(None, &bar_section);
        let session_section = gio::Menu::new();
        session_section.append(Some("Reconnect"), Some("win.reconnect"));
        session_section.append(Some("Trust new certificate…"), Some("win.trust-certificate"));
        system_menu.append_section(None, &session_section);
        system_menu.append_section(None, &app_section(title));
        let bar = CommandBar::new(title, &system_menu);

        let picture = gtk::Picture::for_paintable(paintable);
        picture.set_content_fit(gtk::ContentFit::Contain);
        picture.set_can_shrink(true);
        picture.set_hexpand(true);
        picture.set_vexpand(true);

        let card = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .max_width_chars(60)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .css_classes(["status-card"])
            .visible(false)
            .can_target(false)
            .build();

        let view = ZoomView::new(&picture);
        let overlay = gtk::Overlay::builder().child(view.widget()).css_classes(["video-area"]).build();
        overlay.add_overlay(&card);
        let tab = gtk::Button::builder().tooltip_text("Show the command bar").focusable(false).build();
        let keyboard_tab = gtk::Button::builder()
            .icon_name(icons::KEYBOARD)
            .tooltip_text("On-screen keyboard")
            .action_name("win.keyboard")
            .focusable(false)
            .build();
        let tabs = gtk::Box::builder().spacing(4).css_classes(["pikvm-bar-tabs"]).visible(false).build();
        tabs.append(&tab);
        tabs.append(&keyboard_tab);
        overlay.add_overlay(&tabs);
        let seat_has_touch = gdk::Display::default()
            .and_then(|d| d.default_seat())
            .is_some_and(|seat| seat.capabilities().contains(gdk::SeatCapabilities::TOUCH));
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        content.append(&overlay);
        // Under the picture, which keeps the rest of the height: what is typed is never behind the keyboard.
        let keyboard = Keyboard::new();
        let content_and_keyboard = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content_and_keyboard.append(&content);
        content_and_keyboard.append(keyboard.widget());

        let header = adw::HeaderBar::new();
        let window_title = adw::WindowTitle::new(title, "");
        header.set_title_widget(Some(&window_title));
        let top = gtk::Box::new(gtk::Orientation::Vertical, 0);
        top.append(&header);
        top.append(bar.widget());

        let toolbar = adw::ToolbarView::new();
        let banner = adw::Banner::new(RELATIVE_MOUSE_BANNER);
        banner.set_revealed(false);
        toolbar.add_top_bar(&top);
        toolbar.add_top_bar(&banner);
        let stream_banner = adw::Banner::new("");
        stream_banner.set_button_label(Some("Use Auto"));
        stream_banner.set_revealed(false);
        toolbar.add_top_bar(&stream_banner);
        let bottom = gtk::Box::new(gtk::Orientation::Vertical, 0);
        toolbar.add_bottom_bar(&bottom);
        toolbar.set_content(Some(&content_and_keyboard));

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title(title)
            .default_width(1280)
            .default_height(720)
            .content(&toolbar)
            .build();

        let placement = Rc::new(BarPlacement {
            bar,
            top,
            bottom,
            content,
            overlay: overlay.clone(),
            position: Cell::new(BarPosition::Top),
            fullscreen: Cell::new(false),
            reveal: RefCell::new(BarReveal::new()),
            timer: RefCell::new(None),
            at_edge: Cell::new(false),
            on_bar: Cell::new(false),
            menu: Cell::new(false),
            dialogs: Cell::new(0),
            notice: Cell::new(false),
            use_changed: RefCell::default(),
            tabs,
            tab,
            keyboard_tab,
            keyboard,
            touch: Cell::new(seat_has_touch),
        });
        placement.place_tabs(BarPosition::Top);
        placement.bar.set_touch_visible(seat_has_touch);
        {
            let weak = Rc::downgrade(&placement);
            placement.tab.connect_clicked(move |_| {
                if let Some(p) = weak.upgrade() {
                    p.update(|r, now| r.tap_handle(now));
                }
            });
        }
        let motion = gtk::EventControllerMotion::new();
        {
            let weak = Rc::downgrade(&placement);
            motion.connect_motion(move |controller, x, y| {
                let Some(p) = weak.upgrade() else { return };
                let Some(area) = controller.widget() else { return };
                let (w, h) = (f64::from(area.width()), f64::from(area.height()));
                p.set_pointer_at_edge(at_edge(p.position.get(), x, y, w, h));
            });
        }
        {
            let weak = Rc::downgrade(&placement);
            motion.connect_leave(move |_| {
                if let Some(p) = weak.upgrade() {
                    p.set_pointer_at_edge(false);
                }
            });
        }
        overlay.add_controller(motion);
        {
            let weak = Rc::downgrade(&placement);
            placement.bar.on_pointer_on_bar(move |on| {
                if let Some(p) = weak.upgrade() {
                    p.set_pointer_on_bar(on);
                }
            });
        }
        {
            let weak = Rc::downgrade(&placement);
            placement.bar.on_menu_open_changed(move |open| {
                if let Some(p) = weak.upgrade() {
                    p.set_menu_open(open);
                }
            });
        }
        {
            let weak = Rc::downgrade(&placement);
            placement.bar.on_pin_toggled(move |on| {
                if let Some(p) = weak.upgrade() {
                    p.update(|r, now| r.set_pinned(on, now));
                }
            });
        }

        let fullscreen_action = gio::SimpleAction::new_stateful("fullscreen", None, &false.to_variant());
        fullscreen_action.connect_activate({
            let window = window.downgrade();
            move |_, _| {
                if let Some(window) = window.upgrade() {
                    window.set_fullscreened(!window.is_fullscreen());
                }
            }
        });
        {
            let (toolbar, action, weak) = (toolbar.clone(), fullscreen_action.clone(), Rc::downgrade(&placement));
            window.connect_fullscreened_notify(move |window| {
                let Some(placement) = weak.upgrade() else { return };
                apply_fullscreen(&toolbar, &placement, &action, window.is_fullscreen());
            });
        }
        window.add_action(&fullscreen_action);

        let stream_action =
            gio::SimpleAction::new_stateful("stream", Some(glib::VariantTy::STRING), &mode.as_str().to_variant());
        window.add_action(&stream_action);
        // Targets of the items this machine can't play; never enabled.
        let unavailable = gio::SimpleAction::new("stream-unavailable", Some(glib::VariantTy::STRING));
        unavailable.set_enabled(false);
        window.add_action(&unavailable);
        let play_audio_action = gio::SimpleAction::new_stateful("play-audio", None, &play_audio.to_variant());
        window.add_action(&play_audio_action);
        let play_audio_unavailable = gio::SimpleAction::new("play-audio-unavailable", None);
        play_audio_unavailable.set_enabled(false);
        window.add_action(&play_audio_unavailable);

        let bar_position_action = gio::SimpleAction::new_stateful(
            "bar-position",
            Some(glib::VariantTy::STRING),
            &BarPosition::Top.as_str().to_variant(),
        );
        window.add_action(&bar_position_action);

        // Activating it flips it.
        let keyboard_action = gio::SimpleAction::new_stateful("keyboard", None, &false.to_variant());
        {
            let weak = Rc::downgrade(&placement);
            keyboard_action.connect_state_notify(move |action| {
                let Some(p) = weak.upgrade() else { return };
                p.keyboard.widget().set_visible(action.state().and_then(|s| s.get()).unwrap_or(false));
                p.apply();
            });
        }
        window.add_action(&keyboard_action);

        Rc::new(ViewerWindow {
            window,
            picture,
            view,
            card,
            banner,
            stream_banner,
            title: window_title,
            stream_action,
            play_audio_action,
            bar_position_action,
            keyboard_action,
            placement,
        })
    }

    /// Shows the status card with `text`, or hides it for `None`.
    pub fn show_status(&self, text: Option<&str>) {
        match text {
            Some(t) => {
                self.card.set_label(t);
                self.card.set_visible(true);
            }
            None => self.card.set_visible(false),
        }
    }

    /// Shows or hides the relative-mouse banner; with a "Use absolute" button when `can_switch`.
    pub fn set_relative_mouse_banner(&self, on: bool, can_switch: bool) {
        let (title, button) = relative_mouse_banner(can_switch);
        self.banner.set_title(title);
        self.banner.set_button_label(button);
        self.banner.set_revealed(on);
    }

    /// Calls `f` when the relative-mouse banner's "Use absolute" button is pressed.
    pub fn on_use_absolute(&self, f: impl Fn() + 'static) {
        self.banner.connect_button_clicked(move |_| f());
    }

    /// Calls `f` with the mode picked in the Stream menu. The radio state doesn't change until `set_stream_state`.
    pub fn on_stream_chosen(&self, f: impl Fn(StreamMode) + 'static) {
        self.stream_action.connect_activate(move |_, target| {
            if let Some(mode) = target.and_then(|t| t.str()).and_then(|s| s.parse().ok()) {
                f(mode);
            }
        });
    }

    /// Selects `mode` in the Stream menu.
    pub fn set_stream_state(&self, mode: StreamMode) {
        self.stream_action.set_state(&mode.as_str().to_variant());
    }

    /// Calls `f` with the new value when Play sound is toggled in the menu. The check mark doesn't change until
    /// `set_play_audio_state`.
    pub fn on_play_audio_toggled(&self, f: impl Fn(bool) + 'static) {
        self.play_audio_action.connect_activate(move |action, _| {
            let on = action.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
            f(!on);
        });
    }

    /// Checks or unchecks Play sound in the menu.
    pub fn set_play_audio_state(&self, on: bool) {
        self.play_audio_action.set_state(&on.to_variant());
    }

    /// The stream status: the subtitle under the window title (empty clears it) and the command bar's text and dot.
    pub fn set_stream_status(&self, text: &str, dot: DotState) {
        self.title.set_subtitle(text);
        self.placement.bar.set_stream_status(text, dot);
    }

    pub fn bar(&self) -> &Rc<CommandBar> {
        &self.placement.bar
    }

    /// Sets the bar's pin (from the profile) without reporting it as a user toggle.
    pub fn set_bar_pinned(&self, on: bool) {
        self.placement.bar.set_pinned(on);
        self.placement.update(|r, now| r.set_pinned(on, now));
    }

    /// Calls `f` whenever the bar's use (pointer over it, a popover open) may have changed.
    pub fn on_bar_use_changed(&self, f: impl Fn(BarUse) + 'static) {
        self.placement.use_changed.borrow_mut().push(Box::new(f));
    }

    /// Counts `dialog` as a dialog from the bar until it closes: the bar stays up and in use (held remote input is
    /// released now) while it is open. Call before presenting it.
    pub fn track_bar_dialog(&self, dialog: &impl IsA<adw::Dialog>) {
        self.placement.dialog_changed(true);
        let weak = Rc::downgrade(&self.placement);
        dialog.as_ref().connect_closed(move |_| {
            if let Some(p) = weak.upgrade() {
                p.dialog_changed(false);
            }
        });
    }

    /// The pointer is over the picture or the on-screen keyboard (it moved or pressed there), so it is not on the
    /// bar: that is a sibling of theirs, not inside them. This heals a pointer-on-bar state left behind by a leave
    /// GTK never delivered or a re-check that read a stale layout, which would otherwise block pointer input. A
    /// no-op when the pointer was already off the bar.
    pub fn pointer_off_bar(&self) {
        self.placement.set_pointer_on_bar(false);
    }

    /// A touch has arrived, so the tablet tabs are offered from now on.
    pub fn note_touch(&self) {
        self.placement.touch_seen();
    }

    /// A touch outside the bar while that is shown by a tab tap hides it; returns true if it did. On the picture,
    /// the touch is then not forwarded.
    pub fn tap_outside_bar(&self) -> bool {
        self.placement.tap_outside()
    }

    /// Calls `f` with the side picked in System → Bar position. Nothing moves until `set_bar_position`.
    pub fn on_bar_position_chosen(&self, f: impl Fn(BarPosition) + 'static) {
        let f = Rc::new(f);
        let window = self.window.downgrade();
        self.bar_position_action.connect_activate(move |_, target| {
            let Some(pos) = target.and_then(|t| t.str()).and_then(|s| s.parse().ok()) else { return };
            // After the popover that picked it has closed: moving the bar reparents the menu button under it.
            let (f, window) = (f.clone(), window.clone());
            glib::idle_add_local_once(move || {
                // Unless the window was closed in the meantime.
                if window.upgrade().is_some_and(|w| w.is_realized()) {
                    f(pos);
                }
            });
        });
    }

    /// Puts the command bar on side `pos` now, and selects it in the Bar position menu.
    pub fn set_bar_position(&self, pos: BarPosition) {
        self.bar_position_action.set_state(&pos.as_str().to_variant());
        self.placement.set_position(pos);
    }

    /// Shows the failed-stream banner with `text`, or hides it for `None`.
    pub fn show_stream_banner(&self, text: Option<&str>) {
        if let Some(t) = text {
            self.stream_banner.set_title(t);
        }
        self.stream_banner.set_revealed(text.is_some());
    }

    /// Keeps the bar revealed (in unpinned full screen too) while a notice shows in its activity slot; once it
    /// ends, the usual hiding rules apply.
    pub fn reveal_bar_for_notice(&self, on: bool) {
        if self.placement.notice.replace(on) != on {
            self.placement.update(|r, now| r.notice(on, now));
        }
    }

    /// Calls `f` when the banner's "Use Auto" button is pressed.
    pub fn on_use_auto(&self, f: impl Fn() + 'static) {
        self.stream_banner.connect_button_clicked(move |_| f());
    }

    pub fn picture(&self) -> &gtk::Picture {
        &self.picture
    }

    pub fn keyboard(&self) -> &Rc<Keyboard> {
        &self.placement.keyboard
    }

    /// Shows or hides the on-screen keyboard.
    pub fn show_keyboard(&self, on: bool) {
        self.keyboard_action.set_state(&on.to_variant());
    }

    pub fn zoom_view(&self) -> &ZoomView {
        &self.view
    }

    pub fn window(&self) -> &adw::ApplicationWindow {
        &self.window
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_section_items() {
        let m = device_section();
        let attr = |i, name| m.item_attribute_value(i, name, None).and_then(|v| v.get::<String>());
        let got: Vec<_> = (0..m.n_items())
            .map(|i| (attr(i, gio::MENU_ATTRIBUTE_LABEL).unwrap(), attr(i, gio::MENU_ATTRIBUTE_ACTION).unwrap()))
            .collect();
        let want = [
            ("Device settings…", "win.device-settings"),
            ("Reset video stream", "win.reset-stream"),
            ("Save screenshot…", "win.save-screenshot"),
        ];
        assert_eq!(got, want.map(|(a, b)| (a.to_owned(), b.to_owned())));
    }

    #[test]
    fn app_section_items() {
        let m = app_section("R&D <lab>");
        let attr = |i, name| m.item_attribute_value(i, name, None).and_then(|v| v.get::<String>());
        let got: Vec<_> = (0..m.n_items())
            .map(|i| {
                let label = attr(i, gio::MENU_ATTRIBUTE_LABEL).unwrap();
                (label, attr(i, gio::MENU_ATTRIBUTE_ACTION).unwrap(), attr(i, gio::MENU_ATTRIBUTE_TARGET))
            })
            .collect();
        let want = [
            ("Edit PiKVM…", "app.edit-profile", Some("R&D <lab>")),
            ("PiKVMs…", "app.profiles", None),
            ("Quit", "app.quit", None),
        ];
        assert_eq!(got, want.map(|(a, b, c)| (a.to_owned(), b.to_owned(), c.map(str::to_owned))));
    }

    #[test]
    fn relative_mouse_banner_copy() {
        assert_eq!(
            relative_mouse_banner(true),
            ("The PiKVM mouse is in relative mode, so the pointer can't follow yours.", Some("Use absolute"))
        );
        assert_eq!(
            relative_mouse_banner(false),
            (
                "The PiKVM mouse is in relative mode. Switch it to absolute mode in the PiKVM web UI (System menu) to control the pointer.",
                None
            )
        );
    }

    #[test]
    fn at_edge_per_position() {
        let (w, h) = (1000.0, 800.0);
        assert!(at_edge(BarPosition::Top, 500.0, 2.0, w, h));
        assert!(!at_edge(BarPosition::Top, 500.0, 10.0, w, h));
        assert!(at_edge(BarPosition::Bottom, 500.0, 798.0, w, h));
        assert!(!at_edge(BarPosition::Bottom, 500.0, 2.0, w, h));
        assert!(at_edge(BarPosition::Left, 2.0, 400.0, w, h));
        assert!(!at_edge(BarPosition::Left, 998.0, 400.0, w, h));
        assert!(at_edge(BarPosition::Right, 998.0, 400.0, w, h));
    }
}
