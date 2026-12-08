//! The viewer window: header bar, command bar, video picture, status card and full-screen handling.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Instant;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use kvmd_client::stream::{LocalSupport, StreamMode};

use crate::ui::bar::{self, CommandBar};
use crate::ui::bar_reveal::{BarReveal, EDGE_PX};
use crate::ui::status::DotState;

/// Spec section 6 copy.
const RELATIVE_MOUSE_BANNER: &str = "The PiKVM mouse is in relative mode. Switch it to absolute mode in the PiKVM web UI (System menu) to control the pointer.";

const CSS: &str = ".video-area { background: black; }\n\
    .status-card { background: rgba(0, 0, 0, 0.75); color: white; border-radius: 12px; padding: 16px 24px; }";

/// Hints for the Stream menu items this machine can't play (spec section 5.4).
const NEEDS_WEBRTC: &str = "needs GStreamer WebRTC plugins (libnice)";
const NEEDS_JPEG: &str = "needs GStreamer JPEG plugins";

const STREAM_MODES: [StreamMode; 4] = [StreamMode::Auto, StreamMode::Direct, StreamMode::WebRtc, StreamMode::Mjpeg];

pub struct ViewerWindow {
    window: adw::ApplicationWindow,
    toolbar: adw::ToolbarView,
    picture: gtk::Picture,
    card: gtk::Label,
    banner: adw::Banner,
    stream_banner: adw::Banner,
    title: adw::WindowTitle,
    stream_action: gio::SimpleAction,
    fullscreen_action: gio::SimpleAction,
    placement: Rc<BarPlacement>,
}

/// Where the command bar sits and whether it is revealed: under the header when windowed, floating over the
/// video in full screen, shown and hidden there by `BarReveal`.
struct BarPlacement {
    bar: Rc<CommandBar>,
    /// The header and, when windowed, the bar under it.
    top: gtk::Box,
    overlay: gtk::Overlay,
    reveal: RefCell<BarReveal>,
    /// The single pending `BarReveal` deadline.
    timer: RefCell<Option<glib::SourceId>>,
    /// Last pointer-at-edge value fed to `reveal`, to skip repeated motion events.
    at_edge: Cell<bool>,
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

    fn set_fullscreen(self: &Rc<Self>, on: bool) {
        let revealer = self.bar.widget();
        let in_overlay = revealer.parent().is_some_and(|p| p == *self.overlay.upcast_ref::<gtk::Widget>());
        if on && !in_overlay {
            self.top.remove(revealer);
            revealer.set_halign(gtk::Align::Center);
            revealer.set_valign(gtk::Align::Start);
            self.overlay.add_overlay(revealer);
        } else if !on && in_overlay {
            self.overlay.remove_overlay(revealer);
            revealer.set_halign(gtk::Align::Fill);
            revealer.set_valign(gtk::Align::Fill);
            self.top.append(revealer);
        }
        self.bar.set_floating(on);
        self.bar.set_pin_visible(on);
        self.at_edge.set(false);
        // Reparenting under the pointer (e.g. the bar's own full-screen button) may never deliver a leave, so
        // forget the pointer before the change and take GTK's current view of it afterwards.
        let on_bar = self.bar.contains_pointer();
        self.update(|r, now| {
            r.pointer_on_bar(false, now);
            r.pointer_at_edge(false, now);
            r.set_fullscreen(on, now);
            if on_bar {
                r.pointer_on_bar(true, now);
            }
        });
    }

    fn set_pointer_at_edge(self: &Rc<Self>, at_edge: bool) {
        if self.at_edge.replace(at_edge) != at_edge {
            self.update(|r, now| r.pointer_at_edge(at_edge, now));
        }
    }
}

fn apply_fullscreen(
    window: &adw::ApplicationWindow,
    toolbar: &adw::ToolbarView,
    placement: &Rc<BarPlacement>,
    action: &gio::SimpleAction,
    on: bool,
) {
    window.set_fullscreened(on);
    toolbar.set_reveal_top_bars(!on);
    placement.set_fullscreen(on);
    action.set_state(&on.to_variant());
}

/// The "Stream" menu section: radio items on `win.stream`; modes this machine can't play point at a disabled action.
fn stream_section(local: LocalSupport) -> gio::Menu {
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
    section
}

impl ViewerWindow {
    pub fn new(
        app: &adw::Application,
        title: &str,
        paintable: &gdk::Paintable,
        local: LocalSupport,
        mode: StreamMode,
    ) -> Rc<ViewerWindow> {
        let provider = gtk::CssProvider::new();
        provider.load_from_string(&format!("{CSS}\n{}", bar::CSS));
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }

        let system_menu = gio::Menu::new();
        system_menu.append_section(Some("Stream"), &stream_section(local));
        let session_section = gio::Menu::new();
        session_section.append(Some("Reconnect"), Some("win.reconnect"));
        session_section.append(Some("Trust new certificate…"), Some("win.trust-certificate"));
        system_menu.append_section(None, &session_section);
        let quit_section = gio::Menu::new();
        quit_section.append(Some("Quit"), Some("app.quit"));
        system_menu.append_section(None, &quit_section);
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

        let overlay = gtk::Overlay::builder().child(&picture).css_classes(["video-area"]).build();
        overlay.add_overlay(&card);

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
        toolbar.set_content(Some(&overlay));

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
            overlay: overlay.clone(),
            reveal: RefCell::new(BarReveal::new()),
            timer: RefCell::new(None),
            at_edge: Cell::new(false),
        });
        let motion = gtk::EventControllerMotion::new();
        {
            let weak = Rc::downgrade(&placement);
            motion.connect_motion(move |_, _, y| {
                if let Some(p) = weak.upgrade() {
                    p.set_pointer_at_edge(y <= EDGE_PX);
                }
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
                    p.update(|r, now| r.pointer_on_bar(on, now));
                }
            });
        }
        {
            let weak = Rc::downgrade(&placement);
            placement.bar.on_menu_open_changed(move |open| {
                if let Some(p) = weak.upgrade() {
                    p.update(|r, now| r.menu_open(open, now));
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
        {
            let (window, toolbar, weak) = (window.clone(), toolbar.clone(), Rc::downgrade(&placement));
            fullscreen_action.connect_activate(move |action, _| {
                let Some(placement) = weak.upgrade() else { return };
                let on = !action.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
                apply_fullscreen(&window, &toolbar, &placement, action, on);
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

        Rc::new(ViewerWindow {
            window,
            toolbar,
            picture,
            card,
            banner,
            stream_banner,
            title: window_title,
            stream_action,
            fullscreen_action,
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

    /// Shows or hides the relative-mouse banner.
    pub fn set_relative_mouse_banner(&self, on: bool) {
        self.banner.set_revealed(on);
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

    /// Shows the failed-stream banner with `text`, or hides it for `None`.
    pub fn show_stream_banner(&self, text: Option<&str>) {
        if let Some(t) = text {
            self.stream_banner.set_title(t);
        }
        self.stream_banner.set_revealed(text.is_some());
    }

    /// Calls `f` when the banner's "Use Auto" button is pressed.
    pub fn on_use_auto(&self, f: impl Fn() + 'static) {
        self.stream_banner.connect_button_clicked(move |_| f());
    }

    pub fn picture(&self) -> &gtk::Picture {
        &self.picture
    }

    pub fn window(&self) -> &adw::ApplicationWindow {
        &self.window
    }

    pub fn set_fullscreen(&self, on: bool) {
        apply_fullscreen(&self.window, &self.toolbar, &self.placement, &self.fullscreen_action, on);
    }
}
