//! GTK widget checks. GTK must run on the process's main thread, which libtest never uses, so this binary has
//! its own `main` (`harness = false`). Skips (no display) are reported with `fake_kvmd::skip`.
use fake_kvmd::skip::{Need, skip};
use keyside::ui::bar::widget_checks;
use keyside::ui::chooser::widget_checks as chooser;
use keyside::ui::hidden::widget_checks as hidden;
use keyside::ui::onscreen::widget_checks as onscreen;
use keyside::ui::open_viewers::widget_checks as open_viewers;
use keyside::ui::profile_dialog::widget_checks as profile_dialog;
use keyside::ui::zoom::widget_checks as zoom;

const CHECKS: &[(&str, fn())] = &[
    ("a_window_nobody_can_see_is_hidden", hidden::a_window_nobody_can_see_is_hidden),
    ("bar_builds_and_shows_activity", widget_checks::bar_builds_and_shows_activity),
    ("bar_audio_buttons_follow_state", widget_checks::bar_audio_buttons_follow_state),
    ("bar_touch_toggles", widget_checks::bar_touch_toggles),
    ("bar_tracks_all_menu_buttons", widget_checks::bar_tracks_all_menu_buttons),
    ("bundled_icons_resolve", keyside::ui::icons::check_bundled_icons_resolve),
    ("onscreen_keyboard_lays_out_its_keys", onscreen::onscreen_keyboard_lays_out_its_keys),
    ("onscreen_keyboard_lights_held_keys", onscreen::onscreen_keyboard_lights_held_keys),
    ("open_viewers_track_windows", open_viewers::open_viewers_track_windows),
    ("pikvms_window_add_edit_and_remove", chooser::pikvms_window_add_edit_and_remove),
    ("pikvms_window_empty_state", chooser::pikvms_window_empty_state),
    ("pikvms_window_lists_profiles_and_opens_one", chooser::pikvms_window_lists_profiles_and_opens_one),
    ("pikvms_window_edit_closes_the_open_viewer", chooser::pikvms_window_edit_closes_the_open_viewer),
    (
        "pikvms_window_reused_while_a_dialog_holds_its_close",
        chooser::pikvms_window_reused_while_a_dialog_holds_its_close,
    ),
    ("pikvms_window_uses_the_stored_profile", chooser::pikvms_window_uses_the_stored_profile),
    ("profile_dialog_add_validates_as_you_type", profile_dialog::profile_dialog_add_validates_as_you_type),
    (
        "profile_dialog_edit_prefills_and_shows_submit_error",
        profile_dialog::profile_dialog_edit_prefills_and_shows_submit_error,
    ),
    ("profile_dialog_keeps_itself_alive_while_shown", profile_dialog::profile_dialog_keeps_itself_alive_while_shown),
    ("quit_closes_windows_with_dialogs_open", chooser::quit_closes_windows_with_dialogs_open),
    ("remove_alert_copy", chooser::remove_alert_copy),
    ("text_menu_layouts_fill", keyside::ui::text::widget_checks::text_menu_layouts_fill),
    (
        "viewer_saves_nothing_once_its_window_closed",
        keyside::ui::viewer::widget_checks::viewer_saves_nothing_once_its_window_closed,
    ),
    (
        "zoom_view_shows_the_picture_where_the_fingers_put_it",
        zoom::zoom_view_shows_the_picture_where_the_fingers_put_it,
    ),
];

fn main() {
    keyside::ui::icons::register();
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
