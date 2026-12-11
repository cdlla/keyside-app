//! Tracks held keys and buttons so duplicates are dropped and everything can be released.

use crate::hid::event::{InputEvent, MouseButton};

/// What keeps a modifier held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Latch {
    /// Whatever presses it.
    #[default]
    None,
    /// Nothing presses it any more: the next key or click is made with it, and then it is released.
    Once,
    /// Nothing presses it any more: it stays until it is released.
    Locked,
}

#[derive(Debug)]
struct HeldKey {
    code: &'static str,
    latch: Latch,
    /// Another key or a button was pressed with it.
    used: bool,
}

/// Remembers which keys and buttons are held, in press order.
#[derive(Debug, Default)]
pub struct PressedTracker {
    keys: Vec<HeldKey>,
    buttons: Vec<MouseButton>,
}

impl PressedTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the events to send: none for auto-repeat presses and unmatched releases. Modifiers latched for one
    /// key are released after it.
    pub fn key(&mut self, code: &'static str, pressed: bool) -> Vec<InputEvent> {
        let held = self.keys.iter().position(|k| k.code == code);
        match (pressed, held) {
            (true, None) => {
                let mut out = if is_modifier(code) { Vec::new() } else { self.use_modifiers() };
                self.keys.push(HeldKey { code, latch: Latch::None, used: false });
                out.push(InputEvent::Key { code, pressed });
                out
            }
            (false, Some(i)) => {
                self.keys.remove(i);
                let mut out = vec![InputEvent::Key { code, pressed }];
                if !is_modifier(code) {
                    out.extend(self.release_used_once());
                }
                out
            }
            _ => Vec::new(),
        }
    }

    /// Whether the key is currently held.
    pub fn is_held(&self, code: &'static str) -> bool {
        self.latch(code).is_some()
    }

    /// What keeps a key held, if it is.
    pub fn latch(&self, code: &'static str) -> Option<Latch> {
        self.keys.iter().find(|k| k.code == code).map(|k| k.latch)
    }

    /// Changes what keeps a held modifier held. It counts as unused from now on.
    pub fn set_latch(&mut self, code: &'static str, latch: Latch) {
        if let Some(k) = self.keys.iter_mut().find(|k| k.code == code) {
            k.latch = latch;
            k.used = false;
        }
    }

    /// Whether another key or a button was pressed while the key was held, since it went down or was latched.
    pub fn used(&self, code: &'static str) -> bool {
        self.keys.iter().any(|k| k.code == code && k.used)
    }

    /// Returns the events to send: none for auto-repeat presses and unmatched releases. Modifiers latched for one
    /// click are released after it.
    pub fn button(&mut self, b: MouseButton, pressed: bool) -> Vec<InputEvent> {
        let held = self.buttons.iter().position(|x| *x == b);
        match (pressed, held) {
            (true, None) => {
                let mut out = self.use_modifiers();
                self.buttons.push(b);
                out.push(InputEvent::Button { button: b, pressed });
                out
            }
            (false, Some(i)) => {
                self.buttons.remove(i);
                let mut out = vec![InputEvent::Button { button: b, pressed }];
                out.extend(self.release_used_once());
                out
            }
            _ => Vec::new(),
        }
    }

    /// Before a key or button goes down: the held modifiers are used, after what the key before used up is released.
    fn use_modifiers(&mut self) -> Vec<InputEvent> {
        let out = self.release_used_once();
        for k in &mut self.keys {
            k.used = true;
        }
        out
    }

    /// Releases the modifiers that were latched for one key or click, and have had it.
    fn release_used_once(&mut self) -> Vec<InputEvent> {
        self.release_keys(|k| k.latch == Latch::Once && k.used)
    }

    /// Releases every latched modifier.
    pub fn release_latched(&mut self) -> Vec<InputEvent> {
        self.release_keys(|k| k.latch != Latch::None)
    }

    /// Releases the held keys that `which` picks, in reverse press order.
    fn release_keys(&mut self, which: impl Fn(&HeldKey) -> bool) -> Vec<InputEvent> {
        let (released, kept): (Vec<HeldKey>, Vec<HeldKey>) = self.keys.drain(..).partition(which);
        self.keys = kept;
        released.into_iter().rev().map(|k| InputEvent::Key { code: k.code, pressed: false }).collect()
    }

    /// Forgets everything held without producing events (a new session starts clean).
    pub fn clear(&mut self) {
        self.keys.clear();
        self.buttons.clear();
    }

    /// Releases every held button (reverse press order), leaving keys untouched.
    pub fn release_buttons(&mut self) -> Vec<InputEvent> {
        self.buttons.drain(..).rev().map(|button| InputEvent::Button { button, pressed: false }).collect()
    }

    /// Releases held keys that are not modifiers, in reverse press order. Modifiers stay held.
    pub fn release_non_modifier_keys(&mut self) -> Vec<InputEvent> {
        self.release_keys(|k| !is_modifier(k.code))
    }

    /// Releases everything still held: keys in reverse press order, then buttons in reverse press order.
    pub fn release_all(&mut self) -> Vec<InputEvent> {
        let mut out = self.release_keys(|_| true);
        out.extend(self.release_buttons());
        out
    }
}

/// Whether `code` is one of the keys that change what other keys do while held.
pub fn is_modifier(code: &str) -> bool {
    matches!(
        code,
        "ShiftLeft" | "ShiftRight" | "ControlLeft" | "ControlRight" | "AltLeft" | "AltRight" | "MetaLeft" | "MetaRight"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::event::{InputEvent, MouseButton};

    fn down(code: &'static str) -> InputEvent {
        InputEvent::Key { code, pressed: true }
    }

    fn up(code: &'static str) -> InputEvent {
        InputEvent::Key { code, pressed: false }
    }

    fn button(pressed: bool) -> InputEvent {
        InputEvent::Button { button: MouseButton::Left, pressed }
    }

    /// A tracker with `code` held and latched.
    fn latched(code: &'static str, latch: Latch) -> PressedTracker {
        let mut t = PressedTracker::new();
        t.key(code, true);
        t.set_latch(code, latch);
        t
    }

    #[test]
    fn a_modifier_latched_once_goes_with_one_key() {
        let mut t = latched("ControlLeft", Latch::Once);
        assert_eq!(t.key("KeyC", true), [down("KeyC")]);
        assert!(t.is_held("ControlLeft"), "for as long as the key is held: it may repeat");
        assert_eq!(t.key("KeyC", false), [up("KeyC"), up("ControlLeft")]);
        assert_eq!(t.key("KeyV", true), [down("KeyV")]);
    }

    #[test]
    fn a_modifier_latched_once_does_not_go_with_a_second_key_that_overlaps() {
        let mut t = latched("ShiftLeft", Latch::Once);
        t.key("KeyA", true);
        assert_eq!(t.key("KeyB", true), [up("ShiftLeft"), down("KeyB")]);
        assert_eq!(t.key("KeyA", false), [up("KeyA")]);
        assert_eq!(t.key("KeyB", false), [up("KeyB")]);
    }

    #[test]
    fn modifiers_latched_once_add_up() {
        let mut t = latched("ControlLeft", Latch::Once);
        assert_eq!(t.key("AltLeft", true), [down("AltLeft")]);
        t.set_latch("AltLeft", Latch::Once);
        t.key("Delete", true);
        assert_eq!(t.key("Delete", false), [up("Delete"), up("AltLeft"), up("ControlLeft")]);
    }

    #[test]
    fn a_modifier_latched_once_goes_with_one_click() {
        let mut t = latched("ControlLeft", Latch::Once);
        assert_eq!(t.button(MouseButton::Left, true), [button(true)]);
        assert_eq!(t.button(MouseButton::Left, false), [button(false), up("ControlLeft")]);
    }

    #[test]
    fn the_release_of_a_key_pressed_before_leaves_the_latch() {
        let mut t = PressedTracker::new();
        t.key("KeyA", true);
        t.key("ShiftLeft", true);
        t.set_latch("ShiftLeft", Latch::Once);
        assert_eq!(t.key("KeyA", false), [up("KeyA")]);
        assert_eq!(t.latch("ShiftLeft"), Some(Latch::Once));
    }

    #[test]
    fn a_locked_modifier_stays() {
        let mut t = latched("AltLeft", Latch::Locked);
        for _ in 0..2 {
            assert_eq!(t.key("Tab", true), [down("Tab")]);
            assert_eq!(t.key("Tab", false), [up("Tab")]);
        }
        assert_eq!(t.key("AltLeft", false), [up("AltLeft")]);
        assert_eq!(t.latch("AltLeft"), None);
    }

    #[test]
    fn a_modifier_that_is_pressed_stays() {
        let mut t = PressedTracker::new();
        t.key("ShiftLeft", true);
        assert!(!t.used("ShiftLeft"));
        t.key("KeyA", true);
        assert_eq!(t.key("KeyA", false), [up("KeyA")]);
        assert!(t.used("ShiftLeft"));
        t.set_latch("ShiftLeft", Latch::None);
        assert!(!t.used("ShiftLeft"));
    }

    #[test]
    fn release_latched_leaves_what_is_pressed() {
        let mut t = latched("ControlLeft", Latch::Once);
        t.key("ShiftLeft", true);
        t.key("AltLeft", true);
        t.set_latch("AltLeft", Latch::Locked);
        assert_eq!(t.release_latched(), [up("AltLeft"), up("ControlLeft")]);
        assert!(t.is_held("ShiftLeft"));
    }

    #[test]
    fn drops_autorepeat_and_unmatched_releases() {
        let mut t = PressedTracker::new();
        assert_eq!(t.key("KeyA", true), [down("KeyA")]);
        assert_eq!(t.key("KeyA", true), []);
        assert_eq!(t.key("KeyA", false), [up("KeyA")]);
        assert_eq!(t.key("KeyA", false), []);
    }

    #[test]
    fn clear_forgets_without_events() {
        let mut t = PressedTracker::new();
        assert_eq!(t.key("KeyA", true), [down("KeyA")]);
        t.button(MouseButton::Left, true);
        t.clear();
        assert_eq!(t.key("KeyA", true), [down("KeyA")]);
        assert_eq!(
            t.button(MouseButton::Left, true),
            [InputEvent::Button { button: MouseButton::Left, pressed: true }]
        );
    }
    #[test]
    fn release_buttons_leaves_keys() {
        let mut t = PressedTracker::new();
        t.key("KeyA", true);
        t.button(MouseButton::Left, true);
        t.button(MouseButton::Right, true);
        assert_eq!(
            t.release_buttons(),
            vec![
                InputEvent::Button { button: MouseButton::Right, pressed: false },
                InputEvent::Button { button: MouseButton::Left, pressed: false },
            ]
        );
        assert!(t.release_buttons().is_empty());
        assert_eq!(t.release_all(), vec![InputEvent::Key { code: "KeyA", pressed: false }]);
    }
    #[test]
    fn release_all_reverse_order_keys_then_buttons() {
        let mut t = PressedTracker::new();
        t.key("ShiftLeft", true);
        t.key("KeyA", true);
        t.button(MouseButton::Left, true);
        assert_eq!(
            t.release_all(),
            vec![
                InputEvent::Key { code: "KeyA", pressed: false },
                InputEvent::Key { code: "ShiftLeft", pressed: false },
                InputEvent::Button { button: MouseButton::Left, pressed: false },
            ]
        );
        assert_eq!(t.release_all(), vec![]);
    }
    #[test]
    fn is_held_reports_state() {
        let mut t = PressedTracker::new();
        assert!(!t.is_held("KeyA"));
        t.key("KeyA", true);
        assert!(t.is_held("KeyA"));
        t.key("KeyA", false);
        assert!(!t.is_held("KeyA"));
    }

    #[test]
    fn release_non_modifier_keys_keeps_modifiers() {
        let mut t = PressedTracker::new();
        t.key("ShiftLeft", true);
        t.key("KeyA", true);
        t.key("ControlRight", true);
        t.key("KeyB", true);
        assert_eq!(
            t.release_non_modifier_keys(),
            vec![InputEvent::Key { code: "KeyB", pressed: false }, InputEvent::Key { code: "KeyA", pressed: false }]
        );
        assert_eq!(
            t.release_all(),
            vec![
                InputEvent::Key { code: "ControlRight", pressed: false },
                InputEvent::Key { code: "ShiftLeft", pressed: false },
            ]
        );
    }
}
