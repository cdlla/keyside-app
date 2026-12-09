//! Save screenshot (spec section 5.5): a file dialog, then kvmd's current frame goes to the chosen file.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use tracing::{debug, warn};

use crate::ui::device::{screenshot_folder, screenshot_name};
use crate::ui::viewer::Viewer;

/// Asks where to save, then saves the current frame there. `gtk::FileDialog` is not an `adw::Dialog` (it is a
/// portal or native window), so it can't go through `track_bar_dialog`: held keys are released before it opens and
/// the bar stays revealed until it closes.
pub(crate) fn save(viewer: &Rc<Viewer>) {
    viewer.release_held();
    let now = glib::DateTime::now_local().ok();
    let stamp = now.map_or((1970, 1, 1, 0, 0, 0), |t| {
        (t.year(), t.month() as u32, t.day_of_month() as u32, t.hour() as u32, t.minute() as u32, t.second() as u32)
    });
    let name = screenshot_name(&viewer.profile.borrow().name, stamp);
    let folder = screenshot_folder(
        cfg!(target_os = "macos"),
        glib::user_special_dir(glib::UserDirectory::Pictures),
        glib::home_dir(),
    );

    let filter = gtk::FileFilter::new();
    filter.set_name(Some("JPEG images"));
    filter.add_mime_type("image/jpeg");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);

    let dialog = gtk::FileDialog::builder()
        .title("Save screenshot")
        .accept_label("Save")
        .initial_name(name)
        .initial_folder(&gio::File::for_path(folder))
        .filters(&filters)
        .default_filter(&filter)
        .build();

    let window = viewer.win.window().clone();
    viewer.win.reveal_bar_for_notice(true);
    let viewer = viewer.clone();
    glib::spawn_future_local(async move {
        let chosen = dialog.save_future(Some(&window)).await;
        viewer.win.reveal_bar_for_notice(false);
        match chosen {
            Ok(file) => match file.path() {
                Some(path) => {
                    debug!("saving a screenshot to {}", path.display());
                    viewer.save_snapshot(path);
                }
                None => viewer.show_notice("Couldn't save the screenshot: not a local file"),
            },
            // Dismissed (Cancel, Escape): nothing to say.
            Err(e) if e.matches(gtk::DialogError::Dismissed) || e.matches(gtk::DialogError::Cancelled) => {
                debug!("screenshot dialog dismissed");
            }
            Err(e) => {
                warn!("screenshot dialog: {e}");
                viewer.show_notice(&format!("Couldn't save the screenshot: {e}"));
            }
        }
    });
}
