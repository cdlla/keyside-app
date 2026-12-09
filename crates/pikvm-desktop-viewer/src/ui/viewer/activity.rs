//! The bar's activity slot: what it shows, and the notices and typing that feed it.

use std::borrow::Cow;
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use tracing::{debug, warn};

use super::{UiMsg, Viewer};
use crate::ui::text::print_keymap;

/// The bar's activity while text sent to kvmd's typer hasn't been accepted yet (the remote may go on typing after).
const TYPING: &str = "Typing…";

/// How long a notice (`Viewer::show_notice`) stays in the bar's activity slot.
const NOTICE_FOR: Duration = Duration::from_secs(5);

/// What the bar's activity slot shows: a passing notice, else the playing macro (with Stop), else this app's upload
/// (with Stop), else "Typing…". A newer activity (a macro starting, an upload starting, more text to type) replaces
/// the notice; an activity ending, or an upload's progress, doesn't. The upload outlives the Mass storage dialog
/// (spec decision 13) and sits below a macro: a macro is short and its Stop must stay reachable, while the upload's
/// progress also shows in the dialog.
#[derive(Default, Debug)]
pub(crate) struct Activity {
    /// "Playing <name>…" while a macro plays.
    playing: Option<String>,
    /// The image name and percentage while this app uploads.
    uploading: Option<(String, u8)>,
    /// How many `print_text` calls have not reported back yet.
    typing: u32,
    /// The notice showing, with its id.
    notice: Option<(u64, String)>,
    /// The id of the latest notice.
    last_notice: u64,
}

impl Activity {
    pub fn macro_started(&mut self, name: &str) {
        self.notice = None;
        self.playing = Some(format!("Playing {name}…"));
    }

    pub fn macro_ended(&mut self) {
        self.playing = None;
    }

    pub fn upload_started(&mut self, name: &str) {
        self.notice = None;
        self.uploading = Some((name.to_owned(), 0));
    }

    /// The running upload is at `percent`; nothing without one.
    pub fn upload_progress(&mut self, percent: u8) {
        if let Some((_, p)) = &mut self.uploading {
            *p = percent;
        }
    }

    pub fn upload_ended(&mut self) {
        self.uploading = None;
    }

    pub fn typing_started(&mut self) {
        self.notice = None;
        self.typing += 1;
    }

    pub fn typing_ended(&mut self) {
        self.typing = self.typing.saturating_sub(1);
    }

    /// Whether text sent to kvmd's typer hasn't been accepted (or refused) yet.
    pub fn typing(&self) -> bool {
        self.typing > 0
    }

    /// Shows `text` in place of any other activity until `notice_ended` with the returned id, or until a newer
    /// activity or notice replaces it.
    pub fn notice(&mut self, text: String) -> u64 {
        self.last_notice += 1;
        self.notice = Some((self.last_notice, text));
        self.last_notice
    }

    /// The time of notice `id` is up. Returns whether it was still showing; if it was replaced meanwhile, nothing
    /// changes.
    pub fn notice_ended(&mut self, id: u64) -> bool {
        if self.notice.as_ref().is_some_and(|(n, _)| *n == id) {
            self.notice = None;
            return true;
        }
        false
    }

    pub fn has_notice(&self) -> bool {
        self.notice.is_some()
    }

    /// The text to show, and whether it gets a Stop button.
    pub fn shown(&self) -> Option<(Cow<'_, str>, bool)> {
        if let Some((_, text)) = &self.notice {
            return Some((text.into(), false));
        }
        if let Some(playing) = &self.playing {
            return Some((playing.into(), true));
        }
        if let Some((name, percent)) = &self.uploading {
            return Some((format!("Uploading {name}… {percent}%").into(), true));
        }
        self.typing().then_some((TYPING.into(), false))
    }

    /// What the Stop button shown with `shown()` stops, if it shows one.
    pub fn stop_target(&self) -> Option<StopTarget> {
        if self.notice.is_some() {
            None
        } else if self.playing.is_some() {
            Some(StopTarget::Macro)
        } else if self.uploading.is_some() {
            Some(StopTarget::Upload)
        } else {
            None
        }
    }
}

/// What the bar's Stop button stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopTarget {
    Macro,
    Upload,
}

/// The bar's notice for a failed `print_text`.
fn type_error(e: &kvmd_client::Error) -> String {
    format!("Couldn't type the text: {e}")
}

impl Viewer {
    /// Shows the current activity in the bar, and keeps the bar revealed while a notice shows.
    pub(super) fn refresh_activity(&self) {
        // Copied out, so no borrow is held while GTK runs.
        let (shown, notice) = {
            let activity = self.activity.borrow();
            (activity.shown().map(|(t, stop)| (t.into_owned(), stop)), activity.has_notice())
        };
        self.win.bar().set_activity(shown.as_ref().map(|(t, _)| t.as_str()), shown.as_ref().is_some_and(|(_, s)| *s));
        self.win.reveal_bar_for_notice(notice);
    }

    /// Shows the one-line `text` in the bar's activity slot for 5 s, without a Stop button, in place of any other
    /// activity. In unpinned full screen the bar is revealed meanwhile. A newer activity replaces it.
    pub(crate) fn show_notice(self: &Rc<Self>, text: &str) {
        if let Some(id) = self.notice_timer.borrow_mut().take() {
            id.remove();
        }
        let id = self.activity.borrow_mut().notice(text.to_owned());
        self.refresh_activity();
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local_once(NOTICE_FOR, move || {
            let Some(v) = weak.upgrade() else { return };
            // The source is gone once it has fired: forget it without removing it.
            v.notice_timer.borrow_mut().take();
            let ended = v.activity.borrow_mut().notice_ended(id);
            if ended {
                v.refresh_activity();
            }
        });
        *self.notice_timer.borrow_mut() = Some(source);
    }

    /// Types `text` on the remote machine with kvmd's typer. A playing macro is stopped first (its releases go out
    /// before the text). The bar shows "Typing…" until kvmd accepts the text, which can be before the remote has
    /// finished typing it; an error shows in the bar's activity slot for 5 s.
    pub fn type_text(self: &Rc<Self>, text: String) {
        self.stop_macro();
        debug!("typing {} characters", text.chars().count());
        let session = self.session.borrow();
        let Some(s) = session.as_ref() else {
            self.show_notice(&type_error(&kvmd_client::Error::Unreachable("not connected".into())));
            return;
        };
        self.activity.borrow_mut().typing_started();
        self.refresh_activity();
        let keymap = print_keymap(self.profile.borrow().paste_keymap.as_deref(), self.device().keymaps.as_ref());
        let tx = self.tx.clone();
        s.print_text(
            text,
            keymap,
            Box::new(move |result| {
                let _ = tx.send_blocking(UiMsg::Printed(result));
            }),
        );
    }

    /// A `print_text` has reported back: kvmd accepted the text (it may still be typing it) or refused it.
    pub(super) fn printed(self: &Rc<Self>, result: Result<(), kvmd_client::Error>) {
        self.activity.borrow_mut().typing_ended();
        match result {
            Ok(()) => {
                debug!("text accepted by the typer");
                self.refresh_activity();
            }
            Err(e) => {
                warn!("typing text: {e}");
                self.show_notice(&type_error(&e));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_error_is_one_line() {
        let e = kvmd_client::Error::Unreachable("not connected".into());
        assert_eq!(type_error(&e), "Couldn't type the text: unreachable: not connected");
    }

    fn shown(a: &Activity) -> Option<(String, bool)> {
        a.shown().map(|(t, stop)| (t.into_owned(), stop))
    }

    fn text(t: &str, stoppable: bool) -> Option<(String, bool)> {
        Some((t.to_owned(), stoppable))
    }

    #[test]
    fn notice_shows_until_its_time_is_up() {
        let mut a = Activity::default();
        assert_eq!(shown(&a), None);
        let id = a.notice("Couldn't type the text: x".into());
        assert!(a.has_notice());
        assert_eq!(shown(&a), text("Couldn't type the text: x", false));
        assert!(a.notice_ended(id));
        assert!(!a.has_notice());
        assert_eq!(shown(&a), None);
    }

    #[test]
    fn newer_activity_replaces_the_notice_and_its_timer_leaves_it_alone() {
        let mut a = Activity::default();
        let id = a.notice("Couldn't type the text: x".into());
        a.macro_started("Login");
        assert!(!a.has_notice());
        assert_eq!(shown(&a), text("Playing Login…", true));
        assert!(!a.notice_ended(id), "the old notice's timer must not clear the macro");
        assert_eq!(shown(&a), text("Playing Login…", true));
        a.macro_ended();

        let id = a.notice("Couldn't type the text: x".into());
        a.typing_started();
        assert_eq!(shown(&a), text(TYPING, false));
        assert!(!a.notice_ended(id));
        assert_eq!(shown(&a), text(TYPING, false));
    }

    #[test]
    fn a_newer_notice_outlives_the_older_ones_timer() {
        let mut a = Activity::default();
        let old = a.notice("first".into());
        let new = a.notice("second".into());
        assert!(!a.notice_ended(old));
        assert_eq!(shown(&a), text("second", false));
        assert!(a.notice_ended(new));
        assert_eq!(shown(&a), None);
    }

    #[test]
    fn typing_that_ends_during_a_notice_leaves_it_and_other_typing_returns_after() {
        let mut a = Activity::default();
        a.typing_started();
        a.typing_started();
        // The first print fails: its error covers "Typing…" for the second.
        a.typing_ended();
        let id = a.notice("Couldn't type the text: x".into());
        assert!(a.typing());
        assert_eq!(shown(&a), text("Couldn't type the text: x", false));
        assert!(a.notice_ended(id));
        assert_eq!(shown(&a), text(TYPING, false));
        a.typing_ended();
        assert!(!a.typing());
        assert_eq!(shown(&a), None);
        a.typing_ended();
        assert!(!a.typing(), "never below zero");
    }

    #[test]
    fn activity_upload_is_stoppable_and_below_macro() {
        let mut a = Activity::default();
        a.upload_started("a.iso");
        assert_eq!(shown(&a), text("Uploading a.iso… 0%", true));
        a.upload_progress(42);
        assert_eq!(shown(&a), text("Uploading a.iso… 42%", true));
        assert_eq!(a.stop_target(), Some(StopTarget::Upload));

        a.typing_started();
        assert_eq!(shown(&a), text("Uploading a.iso… 42%", true), "typing shows below the upload");
        a.typing_ended();

        a.macro_started("Login");
        assert_eq!(shown(&a), text("Playing Login…", true));
        assert_eq!(a.stop_target(), Some(StopTarget::Macro));

        let id = a.notice("Couldn't remove x".into());
        assert_eq!(shown(&a), text("Couldn't remove x", false));
        assert_eq!(a.stop_target(), None);
        a.upload_progress(43);
        assert!(a.has_notice(), "progress doesn't replace a notice");
        assert!(a.notice_ended(id));

        a.macro_ended();
        assert_eq!(shown(&a), text("Uploading a.iso… 43%", true));
        a.upload_ended();
        assert_eq!(shown(&a), None);
        assert_eq!(a.stop_target(), None);
        a.upload_progress(50);
        assert_eq!(shown(&a), None, "progress after the end shows nothing");
    }

    #[test]
    fn upload_start_replaces_the_notice() {
        let mut a = Activity::default();
        let id = a.notice("Upload cancelled".into());
        a.upload_started("b.img");
        assert!(!a.has_notice());
        assert!(!a.notice_ended(id));
        assert_eq!(shown(&a), text("Uploading b.img… 0%", true));
    }
}
