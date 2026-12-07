//! The viewer window: header bar, video picture, status card and full-screen handling.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio};

/// Spec section 6 copy.
const RELATIVE_MOUSE_BANNER: &str = "The PiKVM mouse is in relative mode. Switch it to absolute mode in the PiKVM web UI (System menu) to control the pointer.";

const CSS: &str = ".video-area { background: black; }\n\
    .status-card { background: rgba(0, 0, 0, 0.75); color: white; border-radius: 12px; padding: 16px 24px; }";

pub struct ViewerWindow {
    window: adw::ApplicationWindow,
    toolbar: adw::ToolbarView,
    picture: gtk::Picture,
    card: gtk::Label,
    banner: adw::Banner,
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

impl ViewerWindow {
    pub fn new(app: &adw::Application, title: &str, paintable: &gdk::Paintable) -> Rc<ViewerWindow> {
        let provider = gtk::CssProvider::new();
        provider.load_from_string(CSS);
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }

        let menu = gio::Menu::new();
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
        let header_menu = gtk::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(&menu).build();
        header.pack_end(&header_menu);

        let toolbar = adw::ToolbarView::new();
        let banner = adw::Banner::new(RELATIVE_MOUSE_BANNER);
        banner.set_revealed(false);
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&banner);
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

        Rc::new(ViewerWindow { window, toolbar, picture, card, banner, float_button, fullscreen_action })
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
