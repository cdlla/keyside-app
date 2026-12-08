//! Tracks held keys and buttons so duplicates are dropped and everything can be released.

use crate::hid::event::{InputEvent, MouseButton};

/// Remembers which keys and buttons are held, in press order.
#[derive(Debug, Default)]
pub struct PressedTracker {
    keys: Vec<&'static str>,
    buttons: Vec<MouseButton>,
}

impl PressedTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the event to send, or `None` for auto-repeat presses and unmatched releases.
    pub fn key(&mut self, code: &'static str, pressed: bool) -> Option<InputEvent> {
        let held = self.keys.iter().position(|k| *k == code);
        match (pressed, held) {
            (true, None) => {
                self.keys.push(code);
                Some(InputEvent::Key { code, pressed })
            }
            (false, Some(i)) => {
                self.keys.remove(i);
                Some(InputEvent::Key { code, pressed })
            }
            _ => None,
        }
    }

    /// Whether the key is currently held.
    pub fn is_held(&self, code: &'static str) -> bool {
        self.keys.contains(&code)
    }

    /// Returns the event to send, or `None` for auto-repeat presses and unmatched releases.
    pub fn button(&mut self, b: MouseButton, pressed: bool) -> Option<InputEvent> {
        let held = self.buttons.iter().position(|x| *x == b);
        match (pressed, held) {
            (true, None) => {
                self.buttons.push(b);
                Some(InputEvent::Button { button: b, pressed })
            }
            (false, Some(i)) => {
                self.buttons.remove(i);
                Some(InputEvent::Button { button: b, pressed })
            }
            _ => None,
        }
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
        let (modifiers, others): (Vec<&'static str>, Vec<&'static str>) =
            self.keys.drain(..).partition(|code| is_modifier(code));
        self.keys = modifiers;
        others.into_iter().rev().map(|code| InputEvent::Key { code, pressed: false }).collect()
    }

    /// Releases everything still held: keys in reverse press order, then buttons in reverse press order.
    pub fn release_all(&mut self) -> Vec<InputEvent> {
        let mut out: Vec<InputEvent> =
            self.keys.drain(..).rev().map(|code| InputEvent::Key { code, pressed: false }).collect();
        out.extend(self.buttons.drain(..).rev().map(|button| InputEvent::Button { button, pressed: false }));
        out
    }
}

fn is_modifier(code: &str) -> bool {
    matches!(
        code,
        "ShiftLeft" | "ShiftRight" | "ControlLeft" | "ControlRight" | "AltLeft" | "AltRight" | "MetaLeft" | "MetaRight"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::event::{InputEvent, MouseButton};

    #[test]
    fn drops_autorepeat_and_unmatched_releases() {
        let mut t = PressedTracker::new();
        assert_eq!(t.key("KeyA", true), Some(InputEvent::Key { code: "KeyA", pressed: true }));
        assert_eq!(t.key("KeyA", true), None);
        assert_eq!(t.key("KeyA", false), Some(InputEvent::Key { code: "KeyA", pressed: false }));
        assert_eq!(t.key("KeyA", false), None);
    }

    #[test]
    fn clear_forgets_without_events() {
        let mut t = PressedTracker::new();
        assert!(t.key("KeyA", true).is_some());
        t.button(MouseButton::Left, true);
        t.clear();
        assert!(t.key("KeyA", true).is_some());
        assert!(t.button(MouseButton::Left, true).is_some());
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
