//! Pure state machine of the on-screen keyboard: turns fingers on keys into key events.
//!
//! Nothing here reads the clock or touches GTK: callers pass `now`, and call [`Fingers::poll`] when
//! [`Fingers::deadline`] is due.
//!
//! - A key is held on the remote machine for as long as a finger is on it, so holding one repeats it.
//! - Shift, Ctrl and Alt work under a second finger like on a real keyboard. Tapped, they stay for the next key or
//!   click; tapped twice, until they are tapped again.
//! - Win is tapped like any other key, since on its own it opens the Start menu. Held for a while, it stays for the
//!   next key or click.
//!
//! What is held is for [`PressedTracker`] to know, so a key that it released meanwhile (the window lost the focus, the
//! pointer went to the bar) isn't released or latched again here.

use std::time::{Duration, Instant};

use kvmd_client::hid::event::InputEvent;
use kvmd_client::hid::tracker::{Latch, PressedTracker, is_modifier};

use crate::ui::touch::FingerId;

/// Two taps on a modifier, no further apart than this, lock it.
pub const DOUBLE_TAP: Duration = Duration::from_millis(400);
/// Win stays for the next key when it was held for this long.
pub const LONG_PRESS: Duration = Duration::from_millis(500);
/// A finger not heard from for this long is taken for lifted: a key must never get stuck, and GTK doesn't always
/// report the end of a touch.
pub const LOST: Duration = Duration::from_secs(10);

#[derive(Debug)]
struct Finger {
    id: FingerId,
    code: &'static str,
    since: Instant,
    heard: Instant,
    /// What kept the key held before the finger came.
    before: Option<Latch>,
    /// The second tap of two.
    again: bool,
}

#[derive(Debug, Default)]
pub struct Fingers {
    down: Vec<Finger>,
    /// The modifier that the last tap left held, and when.
    tapped: Option<(&'static str, Instant)>,
}

impl Fingers {
    /// A finger came down on a key.
    #[must_use]
    pub fn begin(
        &mut self,
        id: FingerId,
        code: &'static str,
        now: Instant,
        tracker: &mut PressedTracker,
    ) -> Vec<InputEvent> {
        let mut out = self.lift(tracker, |f| f.id == id);
        let again = self.tapped.take().is_some_and(|(last, at)| last == code && now <= at + DOUBLE_TAP);
        let before = tracker.latch(code);
        self.down.push(Finger { id, code, since: now, heard: now, before, again });
        out.extend(tracker.key(code, true));
        tracker.set_latch(code, Latch::None);
        out
    }

    /// A finger is still there.
    pub fn moved(&mut self, id: FingerId, now: Instant) {
        if let Some(f) = self.down.iter_mut().find(|f| f.id == id) {
            f.heard = now;
        }
    }

    /// A finger lifted.
    #[must_use]
    pub fn end(&mut self, id: FingerId, now: Instant, tracker: &mut PressedTracker) -> Vec<InputEvent> {
        let Some(i) = self.down.iter().position(|f| f.id == id) else { return Vec::new() };
        let finger = self.down.remove(i);
        match finger.leaves(now, tracker) {
            Some(latch) => {
                tracker.set_latch(finger.code, latch);
                self.tapped = Some((finger.code, now));
                Vec::new()
            }
            None => tracker.key(finger.code, false),
        }
    }

    /// Forgets the fingers, and releases what they held or left held.
    #[must_use]
    pub fn reset(&mut self, tracker: &mut PressedTracker) -> Vec<InputEvent> {
        self.tapped = None;
        let mut out = self.lift(tracker, |_| true);
        out.extend(tracker.release_latched());
        out
    }

    /// When [`poll`](Self::poll) has something to do.
    pub fn deadline(&self) -> Option<Instant> {
        self.down.iter().map(|f| f.heard + LOST).min()
    }

    /// Lifts the fingers that were not heard from for too long.
    #[must_use]
    pub fn poll(&mut self, now: Instant, tracker: &mut PressedTracker) -> Vec<InputEvent> {
        self.lift(tracker, |f| now >= f.heard + LOST)
    }

    /// Takes the fingers that `which` picks off their keys, leaving nothing held.
    fn lift(&mut self, tracker: &mut PressedTracker, which: impl Fn(&Finger) -> bool) -> Vec<InputEvent> {
        self.down.extract_if(.., |f| which(f)).flat_map(|f| tracker.key(f.code, false)).collect()
    }
}

impl Finger {
    /// What keeps the key held once the finger has lifted at `now`, if anything does.
    fn leaves(&self, now: Instant, tracker: &PressedTracker) -> Option<Latch> {
        if !is_modifier(self.code) || !tracker.is_held(self.code) || tracker.used(self.code) {
            return None;
        }
        match self.before {
            Some(Latch::Once) if self.again => Some(Latch::Locked),
            Some(Latch::Once | Latch::Locked) => None,
            _ if matches!(self.code, "MetaLeft" | "MetaRight") && now < self.since + LONG_PRESS => None,
            _ => Some(Latch::Once),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAP: u64 = 60;

    /// Fingers on a keyboard, with a clock in milliseconds.
    struct Rig {
        start: Instant,
        ms: u64,
        fingers: Fingers,
        tracker: PressedTracker,
    }

    impl Rig {
        fn new() -> Rig {
            Rig { start: Instant::now(), ms: 0, fingers: Fingers::default(), tracker: PressedTracker::new() }
        }

        fn now(&self) -> Instant {
            self.start + Duration::from_millis(self.ms)
        }

        fn wait(&mut self, ms: u64) {
            self.ms += ms;
        }

        fn down(&mut self, id: FingerId, code: &'static str) -> Vec<String> {
            let now = self.now();
            text(self.fingers.begin(id, code, now, &mut self.tracker))
        }

        fn up(&mut self, id: FingerId) -> Vec<String> {
            let now = self.now();
            text(self.fingers.end(id, now, &mut self.tracker))
        }

        fn hold(&mut self, code: &'static str, ms: u64) -> Vec<String> {
            let mut out = self.down(1, code);
            self.wait(ms);
            out.extend(self.up(1));
            out
        }

        /// A tap, and a pause after it that is too long for a double tap.
        fn tap(&mut self, code: &'static str) -> Vec<String> {
            let out = self.hold(code, TAP);
            self.wait(1000);
            out
        }
    }

    fn text(events: Vec<InputEvent>) -> Vec<String> {
        let one = |ev| match ev {
            InputEvent::Key { code, pressed: true } => format!("+{code}"),
            InputEvent::Key { code, pressed: false } => format!("-{code}"),
            other => format!("{other:?}"),
        };
        events.into_iter().map(one).collect()
    }

    #[test]
    fn a_key_is_held_while_the_finger_is_on_it() {
        let mut r = Rig::new();
        assert_eq!(r.down(1, "KeyA"), ["+KeyA"]);
        r.wait(3000);
        assert!(r.tracker.is_held("KeyA"));
        assert_eq!(r.up(1), ["-KeyA"]);
    }

    #[test]
    fn fast_typing_overlaps() {
        let mut r = Rig::new();
        assert_eq!(r.down(1, "KeyA"), ["+KeyA"]);
        assert_eq!(r.down(2, "KeyB"), ["+KeyB"]);
        assert_eq!(r.up(1), ["-KeyA"]);
        assert_eq!(r.up(2), ["-KeyB"]);
    }

    #[test]
    fn a_tapped_modifier_goes_with_the_next_key() {
        let mut r = Rig::new();
        assert_eq!(r.tap("ControlLeft"), ["+ControlLeft"]);
        assert_eq!(r.tap("KeyC"), ["+KeyC", "-KeyC", "-ControlLeft"]);
        assert_eq!(r.tap("KeyC"), ["+KeyC", "-KeyC"]);
    }

    #[test]
    fn tapped_modifiers_add_up() {
        let mut r = Rig::new();
        r.tap("ControlLeft");
        r.tap("AltLeft");
        assert_eq!(r.tap("Delete"), ["+Delete", "-Delete", "-AltLeft", "-ControlLeft"]);
    }

    #[test]
    fn a_modifier_tapped_again_is_let_go() {
        let mut r = Rig::new();
        r.tap("AltLeft");
        assert_eq!(r.tap("AltLeft"), ["-AltLeft"]);
        assert_eq!(r.tap("Tab"), ["+Tab", "-Tab"]);
    }

    #[test]
    fn a_modifier_tapped_twice_locks() {
        let mut r = Rig::new();
        assert_eq!(r.hold("ShiftLeft", TAP), ["+ShiftLeft"]);
        r.wait(100);
        assert!(r.tap("ShiftLeft").is_empty());
        assert_eq!(r.tracker.latch("ShiftLeft"), Some(Latch::Locked));
        for _ in 0..2 {
            assert_eq!(r.tap("KeyA"), ["+KeyA", "-KeyA"]);
        }
        assert_eq!(r.tap("ShiftLeft"), ["-ShiftLeft"]);
    }

    #[test]
    fn two_modifiers_tapped_fast_do_not_lock() {
        let mut r = Rig::new();
        r.hold("ControlLeft", TAP);
        r.wait(100);
        r.hold("AltLeft", TAP);
        r.wait(100);
        assert_eq!(r.hold("ControlLeft", TAP), ["-ControlLeft"]);
        assert_eq!(r.tracker.latch("AltLeft"), Some(Latch::Once));
    }

    #[test]
    fn a_modifier_under_another_finger_is_let_go_with_it() {
        let mut r = Rig::new();
        assert_eq!(r.down(1, "ShiftLeft"), ["+ShiftLeft"]);
        assert_eq!(r.down(2, "KeyA"), ["+KeyA"]);
        assert_eq!(r.up(2), ["-KeyA"]);
        assert_eq!(r.down(2, "KeyB"), ["+KeyB"]);
        assert_eq!(r.up(2), ["-KeyB"]);
        assert_eq!(r.up(1), ["-ShiftLeft"]);
    }

    #[test]
    fn a_locked_modifier_used_under_a_finger_is_let_go() {
        let mut r = Rig::new();
        r.hold("ShiftLeft", TAP);
        r.tap("ShiftLeft");
        assert!(r.down(1, "ShiftLeft").is_empty());
        r.down(2, "KeyA");
        assert_eq!(r.up(1), ["-ShiftLeft"]);
        assert_eq!(r.up(2), ["-KeyA"]);
    }

    #[test]
    fn win_is_a_key_of_its_own() {
        let mut r = Rig::new();
        assert_eq!(r.tap("MetaLeft"), ["+MetaLeft", "-MetaLeft"]);
        // With another finger.
        assert_eq!(r.down(1, "MetaLeft"), ["+MetaLeft"]);
        assert_eq!(r.down(2, "KeyL"), ["+KeyL"]);
        assert_eq!(r.up(1), ["-MetaLeft"]);
        assert_eq!(r.up(2), ["-KeyL"]);
    }

    #[test]
    fn win_held_for_a_while_goes_with_the_next_key() {
        let mut r = Rig::new();
        assert_eq!(r.hold("MetaLeft", 600), ["+MetaLeft"]);
        assert_eq!(r.tap("KeyR"), ["+KeyR", "-KeyR", "-MetaLeft"]);
        r.hold("MetaLeft", 600);
        r.wait(1000);
        assert_eq!(r.tap("MetaLeft"), ["-MetaLeft"]);
    }

    #[test]
    fn what_was_let_go_meanwhile_stays_so() {
        let mut r = Rig::new();
        r.down(1, "ControlLeft");
        r.down(2, "KeyA");
        assert_eq!(text(r.tracker.release_all()), ["-KeyA", "-ControlLeft"]);
        assert!(r.up(1).is_empty() && r.up(2).is_empty());
        assert_eq!(r.tap("KeyC"), ["+KeyC", "-KeyC"]);
    }

    #[test]
    fn reset_lets_go_of_everything() {
        let mut r = Rig::new();
        r.tap("ControlLeft");
        r.hold("AltLeft", TAP);
        r.tap("AltLeft");
        r.down(1, "ShiftLeft");
        r.down(2, "KeyA");
        let mut tracker = std::mem::take(&mut r.tracker);
        let mut released = text(r.fingers.reset(&mut tracker));
        released.sort();
        assert_eq!(released, ["-AltLeft", "-ControlLeft", "-KeyA", "-ShiftLeft"]);
        assert!(tracker.release_all().is_empty());
        assert_eq!(r.fingers.deadline(), None);
    }

    #[test]
    fn a_finger_whose_end_got_lost_lets_go() {
        let mut r = Rig::new();
        r.down(1, "Delete");
        r.wait(9000);
        let now = r.now();
        r.fingers.moved(1, now);
        assert_eq!(r.fingers.deadline(), Some(now + LOST));
        r.wait(9999);
        let now = r.now();
        assert!(r.fingers.poll(now, &mut r.tracker).is_empty());
        r.wait(1);
        let now = r.now();
        assert_eq!(text(r.fingers.poll(now, &mut r.tracker)), ["-Delete"]);
        assert!(r.up(1).is_empty());
        // The same finger again, without an end.
        r.down(1, "KeyA");
        assert_eq!(r.down(1, "KeyB"), ["-KeyA", "+KeyB"]);
    }
}
