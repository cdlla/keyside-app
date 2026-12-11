//! Pure show/hide state machine for the full-screen command bar.
//!
//! Nothing here reads the clock or touches GTK: callers pass `now` to every
//! method and call [`BarReveal::poll`] when [`BarReveal::next_deadline`] is due.

use std::time::{Duration, Instant};

/// Height of the top band, in pixels, that counts as "at the edge".
pub const EDGE_PX: f64 = 3.0;
/// How long the pointer must rest at the edge before the bar shows.
pub const EDGE_DWELL: Duration = Duration::from_millis(400);
/// Delay between the pointer/menu leaving and the bar hiding.
pub const HIDE_AFTER: Duration = Duration::from_secs(1);
/// How long the bar stays visible after entering full screen.
pub const ENTRY_FLASH: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct BarReveal {
    fullscreen: bool,
    pinned: bool,
    at_edge: bool,
    on_bar: bool,
    menu: bool,
    /// A dialog opened from the bar is open.
    dialog: bool,
    /// A notice is showing in the bar's activity slot.
    notice: bool,
    /// Latched visibility while in unpinned full screen.
    shown: bool,
    /// Shown by a handle tap: stays until `tap_outside`.
    tapped: bool,
    show_at: Option<Instant>,
    hide_at: Option<Instant>,
}

impl Default for BarReveal {
    fn default() -> Self {
        Self::new()
    }
}

impl BarReveal {
    /// Windowed, unpinned, visible.
    pub fn new() -> Self {
        Self {
            fullscreen: false,
            pinned: false,
            at_edge: false,
            on_bar: false,
            menu: false,
            dialog: false,
            notice: false,
            shown: true,
            tapped: false,
            show_at: None,
            hide_at: None,
        }
    }

    pub fn set_fullscreen(&mut self, on: bool, now: Instant) {
        self.fullscreen = on;
        self.show_at = None;
        self.hide_at = None;
        self.tapped = false;
        self.shown = true;
        if on && !self.pinned && !self.on_bar && !self.held_open() {
            self.hide_at = Some(now + ENTRY_FLASH);
        }
    }

    pub fn set_pinned(&mut self, on: bool, now: Instant) {
        self.pinned = on;
        if on {
            self.shown = true;
            self.hide_at = None;
        } else {
            self.schedule_hide(now);
        }
    }

    pub fn pointer_at_edge(&mut self, at_edge: bool, now: Instant) {
        if at_edge == self.at_edge {
            return;
        }
        self.at_edge = at_edge;
        if at_edge {
            if self.shown {
                if !self.tapped {
                    self.hide_at = None;
                }
            } else {
                self.show_at = Some(now + EDGE_DWELL);
            }
        } else {
            self.show_at = None;
            self.schedule_hide(now);
        }
    }

    pub fn pointer_on_bar(&mut self, on: bool, now: Instant) {
        self.on_bar = on;
        if on {
            self.hide_at = None;
        } else {
            self.schedule_hide(now);
        }
    }

    /// A popover from the bar opened or closed.
    pub fn menu_open(&mut self, open: bool, now: Instant) {
        self.menu = open;
        self.held_open_changed(now);
    }

    /// A dialog from the bar (or one of its prompts) opened, or the last one closed. Tracked apart from popovers,
    /// since a popover may report closing after the dialog it launched has opened.
    pub fn dialog_open(&mut self, open: bool, now: Instant) {
        self.dialog = open;
        self.held_open_changed(now);
    }

    /// A notice (an error from the Text menu) started or ended. While it shows, the bar is shown and held like with
    /// an open popover; afterwards the usual hiding rules apply.
    pub fn notice(&mut self, on: bool, now: Instant) {
        if on == self.notice {
            return;
        }
        self.notice = on;
        if on {
            self.shown = true;
            self.show_at = None;
        }
        self.held_open_changed(now);
    }

    /// Something keeps the bar up: an open popover or dialog from it, or a notice in it.
    fn held_open(&self) -> bool {
        self.menu || self.dialog || self.notice
    }

    fn held_open_changed(&mut self, now: Instant) {
        if self.held_open() {
            self.hide_at = None;
        } else {
            self.schedule_hide(now);
        }
    }

    pub fn tap_handle(&mut self, _now: Instant) {
        self.shown = true;
        self.tapped = true;
        self.show_at = None;
        self.hide_at = None;
    }

    /// A tap outside the bar is done with a bar that a handle tap showed.
    pub fn tap_outside(&mut self, _now: Instant) {
        if self.pinned || self.menu || self.dialog {
            return;
        }
        self.tapped = false;
        // A notice keeps it up a little longer. The next tap is none of its business.
        if !self.notice {
            self.shown = false;
            self.hide_at = None;
        }
    }

    /// Applies due deadlines and returns visibility.
    pub fn poll(&mut self, now: Instant) -> bool {
        if self.show_at.is_some_and(|t| now >= t) {
            self.show_at = None;
            if self.at_edge {
                self.shown = true;
                self.hide_at = None;
            }
        }
        if self.hide_at.is_some_and(|t| now >= t) {
            self.hide_at = None;
            if !self.on_bar && !self.held_open() && !self.at_edge {
                self.shown = false;
                self.tapped = false;
            }
        }
        self.visible()
    }

    /// When `poll` must next be called, if anything is pending.
    pub fn next_deadline(&self) -> Option<Instant> {
        match (self.show_at, self.hide_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Whether the bar is showing because of a handle tap, so a tap outside it should hide it.
    pub fn shown_by_tap(&self) -> bool {
        self.fullscreen && !self.pinned && self.tapped
    }

    pub fn visible(&self) -> bool {
        !self.fullscreen || self.pinned || self.shown
    }

    fn schedule_hide(&mut self, now: Instant) {
        if self.fullscreen
            && !self.pinned
            && self.shown
            && !self.tapped
            && !self.on_bar
            && !self.held_open()
            && !self.at_edge
            && self.hide_at.is_none()
        {
            self.hide_at = Some(now + HIDE_AFTER);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Unpinned full screen with the entry flash already expired.
    fn hidden_fullscreen(t: Instant) -> BarReveal {
        let mut b = BarReveal::new();
        b.set_fullscreen(true, t);
        assert!(!b.poll(t + ENTRY_FLASH));
        b
    }

    #[test]
    fn windowed_is_always_visible() {
        let t = Instant::now();
        let mut b = BarReveal::new();
        assert!(b.visible());
        b.pointer_on_bar(true, t);
        b.pointer_on_bar(false, t);
        assert!(b.poll(t + Duration::from_secs(60)));
    }

    #[test]
    fn pinned_never_hides() {
        let t = Instant::now();
        let mut b = BarReveal::new();
        b.set_pinned(true, t);
        b.set_fullscreen(true, t);
        assert!(b.poll(t + Duration::from_secs(60)));
    }

    #[test]
    fn entering_fullscreen_flashes_then_hides() {
        let t = Instant::now();
        let mut b = BarReveal::new();
        b.set_fullscreen(true, t);
        assert!(b.poll(t + ms(1900)));
        assert!(!b.poll(t + ms(2000)));
    }

    #[test]
    fn quick_pass_through_edge_does_not_show() {
        let t = Instant::now();
        let mut b = hidden_fullscreen(t);
        b.pointer_at_edge(true, t);
        b.pointer_at_edge(false, t + ms(300));
        assert!(!b.poll(t + Duration::from_secs(1)));
    }

    #[test]
    fn dwell_at_edge_shows() {
        let t = Instant::now();
        let mut b = hidden_fullscreen(t);
        b.pointer_at_edge(true, t);
        assert!(!b.poll(t + ms(399)));
        assert!(b.poll(t + ms(400)));
    }

    #[test]
    fn leaving_bar_hides_after_one_second() {
        let t = Instant::now();
        let mut b = hidden_fullscreen(t);
        b.pointer_at_edge(true, t);
        assert!(b.poll(t + EDGE_DWELL));
        b.pointer_on_bar(true, t + ms(500));
        b.pointer_at_edge(false, t + ms(500));
        let leave = t + Duration::from_secs(3);
        b.pointer_on_bar(false, leave);
        assert!(b.poll(leave + ms(999)));
        assert!(!b.poll(leave + Duration::from_secs(1)));
    }

    #[test]
    fn open_menu_blocks_hiding() {
        let t = Instant::now();
        let mut b = BarReveal::new();
        b.set_fullscreen(true, t);
        b.pointer_on_bar(true, t);
        b.menu_open(true, t);
        b.pointer_on_bar(false, t);
        assert!(b.poll(t + Duration::from_secs(5)));
        let close = t + Duration::from_secs(5);
        b.menu_open(false, close);
        assert!(b.poll(close + ms(999)));
        assert!(!b.poll(close + Duration::from_secs(1)));
    }

    #[test]
    fn open_dialog_blocks_hiding_after_its_popover_closes() {
        let t = Instant::now();
        let mut b = hidden_fullscreen(t);
        b.pointer_at_edge(true, t);
        assert!(b.poll(t + EDGE_DWELL));
        b.pointer_on_bar(true, t + ms(500));
        b.pointer_at_edge(false, t + ms(500));
        b.menu_open(true, t + ms(600));
        // The menu item opens a dialog; the popover reports closing afterwards, and the pointer moves away.
        b.dialog_open(true, t + ms(700));
        b.menu_open(false, t + ms(710));
        b.pointer_on_bar(false, t + ms(800));
        assert!(b.poll(t + Duration::from_secs(30)));
        let close = t + Duration::from_secs(30);
        b.dialog_open(false, close);
        assert!(b.poll(close + ms(999)));
        assert!(!b.poll(close + Duration::from_secs(1)));
    }

    #[test]
    fn a_tap_outside_is_taken_once_while_a_notice_shows() {
        let t = Instant::now();
        let mut b = hidden_fullscreen(t);
        b.tap_handle(t);
        b.notice(true, t);
        assert!(b.shown_by_tap());
        b.tap_outside(t + ms(100));
        assert!(!b.shown_by_tap(), "the taps after it go to the remote machine");
        assert!(b.poll(t + Duration::from_secs(4)), "the notice still shows");
        let end = t + Duration::from_secs(5);
        b.notice(false, end);
        assert!(!b.poll(end + HIDE_AFTER));
    }

    #[test]
    fn entering_fullscreen_with_a_dialog_open_does_not_flash_hide() {
        let t = Instant::now();
        let mut b = BarReveal::new();
        b.dialog_open(true, t);
        b.set_fullscreen(true, t);
        assert_eq!(b.next_deadline(), None);
        assert!(b.poll(t + Duration::from_secs(10)));
        b.tap_handle(t);
        b.tap_outside(t);
        assert!(b.visible(), "a tap outside leaves the bar while a dialog is open");
    }

    #[test]
    fn tap_handle_shows_until_tap_outside() {
        let t = Instant::now();
        let mut b = hidden_fullscreen(t);
        assert!(!b.shown_by_tap());
        b.tap_handle(t);
        assert!(b.shown_by_tap());
        assert!(b.poll(t + Duration::from_secs(60)));
        b.tap_outside(t + Duration::from_secs(61));
        assert!(!b.shown_by_tap());
        assert!(!b.poll(t + Duration::from_secs(61)));
    }

    #[test]
    fn pinned_bar_is_not_shown_by_tap() {
        let t = Instant::now();
        let mut b = hidden_fullscreen(t);
        b.tap_handle(t);
        b.set_pinned(true, t);
        assert!(!b.shown_by_tap());
    }

    #[test]
    fn tap_outside_ignored_when_pinned_or_menu_open() {
        let t = Instant::now();
        let mut b = hidden_fullscreen(t);
        b.tap_handle(t);
        b.menu_open(true, t);
        b.tap_outside(t);
        assert!(b.visible());
        b.menu_open(false, t);
        b.set_pinned(true, t);
        b.tap_outside(t);
        assert!(b.visible());
    }

    #[test]
    fn unpinning_keeps_bar_until_normal_hide() {
        let t = Instant::now();
        let mut b = BarReveal::new();
        b.set_pinned(true, t);
        b.set_fullscreen(true, t);
        assert!(b.poll(t + Duration::from_secs(3)));
        b.set_pinned(false, t + Duration::from_secs(3));
        let u = t + Duration::from_secs(3);
        assert!(b.poll(u));
        assert!(b.poll(u + ms(999)));
        assert!(!b.poll(u + Duration::from_secs(1)));
    }

    #[test]
    fn notice_reveals_a_hidden_bar_then_normal_hiding_resumes() {
        let t = Instant::now();
        let mut b = hidden_fullscreen(t);
        b.notice(true, t);
        assert!(b.poll(t));
        assert_eq!(b.next_deadline(), None, "nothing hides it while the notice shows");
        assert!(b.poll(t + ms(4999)));
        let end = t + Duration::from_secs(5);
        b.notice(false, end);
        assert!(b.poll(end + ms(999)));
        assert!(!b.poll(end + HIDE_AFTER));
    }

    #[test]
    fn notice_ending_with_the_pointer_on_the_bar_keeps_it() {
        let t = Instant::now();
        let mut b = hidden_fullscreen(t);
        b.notice(true, t);
        b.pointer_on_bar(true, t + ms(100));
        b.notice(false, t + Duration::from_secs(5));
        assert!(b.poll(t + Duration::from_secs(30)));
        let leave = t + Duration::from_secs(30);
        b.pointer_on_bar(false, leave);
        assert!(!b.poll(leave + HIDE_AFTER));
    }

    #[test]
    fn notice_while_windowed_or_pinned_changes_nothing_visible() {
        let t = Instant::now();
        let mut b = BarReveal::new();
        b.notice(true, t);
        assert!(b.poll(t + Duration::from_secs(60)));
        // Entering full screen during the notice doesn't flash-hide; it hides after the notice like any other.
        b.set_fullscreen(true, t + Duration::from_secs(1));
        assert_eq!(b.next_deadline(), None);
        let end = t + Duration::from_secs(5);
        b.notice(false, end);
        assert!(!b.poll(end + HIDE_AFTER));
        let mut p = BarReveal::new();
        p.set_pinned(true, t);
        p.set_fullscreen(true, t);
        p.notice(true, t);
        p.notice(false, t);
        assert!(p.poll(t + Duration::from_secs(60)));
    }

    #[test]
    fn tap_outside_leaves_the_bar_while_a_notice_shows() {
        let t = Instant::now();
        let mut b = hidden_fullscreen(t);
        b.tap_handle(t);
        b.notice(true, t);
        b.tap_outside(t + ms(10));
        assert!(b.visible());
    }

    #[test]
    fn next_deadline_matches_pending_transition() {
        let t = Instant::now();
        let mut b = hidden_fullscreen(t);
        assert_eq!(b.next_deadline(), None);
        b.pointer_at_edge(true, t);
        assert_eq!(b.next_deadline(), Some(t + EDGE_DWELL));
        b.pointer_at_edge(false, t + ms(100));
        b.tap_handle(t);
        b.tap_outside(t);
        let mut c = BarReveal::new();
        c.set_fullscreen(true, t);
        assert_eq!(c.next_deadline(), Some(t + ENTRY_FLASH));
    }
}
