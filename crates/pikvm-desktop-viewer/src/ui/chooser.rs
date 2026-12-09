//! The window shown when the app starts with no arguments and there is not exactly one profile (spec §5.6).

use adw::prelude::*;

use crate::profiles::Profile;
use crate::ui::icons::APP_ICON;

const TITLE: &str = "PiKVM Desktop Viewer";

/// Lists the profiles; activating one calls `open(profile)` and closes the chooser.
pub fn show_chooser(app: &adw::Application, profiles: Vec<Profile>, open: impl Fn(Profile) + 'static) {
    let window = chooser_window(profiles, open);
    window.set_application(Some(app));
    window.present();
}

/// Says there are no profiles and how to add one.
pub fn show_no_profiles(app: &adw::Application) {
    let window = no_profiles_window();
    window.set_application(Some(app));
    window.present();
}

fn window_with(content: &impl IsA<gtk::Widget>) -> adw::ApplicationWindow {
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(content));
    adw::ApplicationWindow::builder().title(TITLE).default_width(420).default_height(360).content(&toolbar).build()
}

fn chooser_window(profiles: Vec<Profile>, open: impl Fn(Profile) + 'static) -> adw::ApplicationWindow {
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    list.set_valign(gtk::Align::Start);
    for p in &profiles {
        let row = adw::ActionRow::builder()
            .title(p.name.as_str())
            .subtitle(format!("{}@{}:{}", p.user, p.host, p.port))
            .activatable(true)
            .build();
        list.append(&row);
    }
    let clamp =
        adw::Clamp::builder().child(&list).margin_top(12).margin_bottom(12).margin_start(12).margin_end(12).build();
    let window = window_with(&clamp);
    let weak = window.downgrade();
    list.connect_row_activated(move |_, row| {
        let Some(profile) = usize::try_from(row.index()).ok().and_then(|i| profiles.get(i)) else { return };
        // Open first so the app still has a window when the chooser closes.
        open(profile.clone());
        if let Some(w) = weak.upgrade() {
            w.close();
        }
    });
    window
}

fn no_profiles_window() -> adw::ApplicationWindow {
    let page = adw::StatusPage::builder()
        .icon_name(APP_ICON)
        .title("No PiKVM profiles")
        .description("Add one from a terminal:\npikvm-desktop-viewer --add NAME --host HOST --user USER")
        .build();
    window_with(&page)
}

/// Checks run by `tests/gtk_widgets.rs` on the main thread.
#[doc(hidden)]
pub mod widget_checks {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    fn profile(name: &str) -> Profile {
        Profile {
            name: name.into(),
            host: "127.0.0.1".into(),
            port: 443,
            user: "admin".into(),
            fingerprint: None,
            uses_2fa: false,
            swap_cmd_ctrl: false,
            stream: Default::default(),
            bar_pinned: false,
            bar_position: Default::default(),
            shortcuts: vec![],
            macros: vec![],
            play_audio: false,
            paste_keymap: None,
        }
    }

    fn find<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Vec<T> {
        let mut found = vec![];
        let mut stack = vec![root.clone()];
        while let Some(w) = stack.pop() {
            if let Ok(t) = w.clone().downcast::<T>() {
                found.push(t);
            }
            let mut child = w.first_child();
            while let Some(c) = child {
                child = c.next_sibling();
                stack.push(c);
            }
        }
        found
    }

    pub fn chooser_lists_profiles_and_opens_one() {
        let opened: Rc<RefCell<Vec<String>>> = Rc::default();
        let sink = opened.clone();
        let window = chooser_window(vec![profile("b"), profile("a")], move |p| sink.borrow_mut().push(p.name));
        assert_eq!(window.title().as_deref(), Some(TITLE));
        assert_eq!(window.default_size(), (420, 360));
        let list = find::<gtk::ListBox>(window.upcast_ref()).pop().expect("a list");
        assert!(list.has_css_class("boxed-list"));
        let titles: Vec<String> = (0..)
            .map_while(|i| list.row_at_index(i))
            .map(|r| r.downcast::<adw::ActionRow>().expect("action row"))
            .map(|r| {
                assert!(r.is_activatable());
                assert_eq!(r.subtitle().as_deref(), Some("admin@127.0.0.1:443"));
                r.title().to_string()
            })
            .collect();
        assert_eq!(titles, ["b", "a"]);
        list.row_at_index(1).expect("row").activate();
        assert_eq!(*opened.borrow(), ["a"]);
    }

    pub fn no_profiles_page_builds() {
        let window = no_profiles_window();
        let page = find::<adw::StatusPage>(window.upcast_ref()).pop().expect("a status page");
        assert_eq!(page.title(), "No PiKVM profiles");
        assert_eq!(page.icon_name().as_deref(), Some(APP_ICON));
        window.destroy();
    }
}
