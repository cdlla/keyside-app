//! GTK widget checks. GTK must run on the process's main thread, which libtest never uses, so this binary has
//! its own `main` (`harness = false`). Skips (no display) are reported with `fake_kvmd::skip`.
use fake_kvmd::skip::{Need, skip};
use pikvm_desktop_viewer::ui::bar::widget_checks;
use pikvm_desktop_viewer::ui::chooser::widget_checks as chooser;

const CHECKS: &[(&str, fn())] = &[
    ("bar_builds_and_shows_activity", widget_checks::bar_builds_and_shows_activity),
    ("bar_audio_buttons_follow_state", widget_checks::bar_audio_buttons_follow_state),
    ("bar_tracks_all_menu_buttons", widget_checks::bar_tracks_all_menu_buttons),
    ("bundled_icons_resolve", pikvm_desktop_viewer::ui::icons::check_bundled_icons_resolve),
    ("chooser_lists_profiles_and_opens_one", chooser::chooser_lists_profiles_and_opens_one),
    ("no_profiles_page_builds", chooser::no_profiles_page_builds),
    ("text_menu_layouts_fill", pikvm_desktop_viewer::ui::text::widget_checks::text_menu_layouts_fill),
];

fn main() {
    pikvm_desktop_viewer::ui::icons::register();
    if gtk::init().is_err() {
        skip("gtk_widgets", Need::Display, "GTK could not initialise (no display?)");
        return;
    }
    for (name, check) in CHECKS {
        check();
        println!("test {name} ... ok");
    }
    println!("gtk_widgets: {} passed", CHECKS.len());
}
