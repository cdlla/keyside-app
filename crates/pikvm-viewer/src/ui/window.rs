//! The viewer window: header bar, video picture, status card and full-screen handling.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use kvmd_client::stream::{LocalSupport, StreamMode};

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
    float_button: gtk::MenuButton,
    fullscreen_action: gio::SimpleAction,
}

fn apply_fullscreen(
    window: &adw::ApplicationWindow,
    toolbar: &adw::ToolbarView,
    float_button: &gtk::MenuButton,
    action: &gio::SimpleAction,
    on: bool,
) {
    window.set_fullscreened(on);
    toolbar.set_reveal_top_bars(!on);
    float_button.set_visible(on);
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
        provider.load_from_string(CSS);
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }

        let menu = gio::Menu::new();
        menu.append_section(Some("Stream"), &stream_section(local));
        menu.append(Some("Full screen"), Some("win.fullscreen"));
        menu.append(Some("Reconnect"), Some("win.reconnect"));
        menu.append(Some("Trust new certificate…"), Some("win.trust-certificate"));
        menu.append(Some("Quit"), Some("app.quit"));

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

        let float_button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .menu_model(&menu)
            .css_classes(["osd"])
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .margin_top(12)
            .margin_end(12)
            .visible(false)
            .build();

        let overlay = gtk::Overlay::builder().child(&picture).css_classes(["video-area"]).build();
        overlay.add_overlay(&card);
        overlay.add_overlay(&float_button);

        let header = adw::HeaderBar::new();
        let window_title = adw::WindowTitle::new(title, "");
        header.set_title_widget(Some(&window_title));
        let header_menu = gtk::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(&menu).build();
        header.pack_end(&header_menu);

        let toolbar = adw::ToolbarView::new();
        let banner = adw::Banner::new(RELATIVE_MOUSE_BANNER);
        banner.set_revealed(false);
        toolbar.add_top_bar(&header);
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

        let fullscreen_action = gio::SimpleAction::new_stateful("fullscreen", None, &false.to_variant());
        {
            let (window, toolbar, button) = (window.clone(), toolbar.clone(), float_button.clone());
            fullscreen_action.connect_activate(move |action, _| {
                let on = !action.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
                apply_fullscreen(&window, &toolbar, &button, action, on);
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
            float_button,
            fullscreen_action,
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

    /// The subtitle under the window title (empty clears it).
    pub fn set_subtitle(&self, text: &str) {
        self.title.set_subtitle(text);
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
        apply_fullscreen(&self.window, &self.toolbar, &self.float_button, &self.fullscreen_action, on);
    }
}
