//! Maps hardware keycodes to kvmd key events, with the Command/Control swap and macOS quirks.

use crate::hid::event::InputEvent;
use crate::hid::keys::{code_for_evdev, code_for_mac};
use crate::hid::tracker::PressedTracker;

/// The platform whose hardware keycodes are being mapped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyPlatform {
    Linux,
    Mac,
}

impl KeyPlatform {
    /// The platform this build runs on, or `None` where keys are not mapped.
    pub fn current() -> Option<KeyPlatform> {
        if cfg!(target_os = "macos") {
            Some(KeyPlatform::Mac)
        } else if cfg!(target_os = "linux") {
            Some(KeyPlatform::Linux)
        } else {
            None
        }
    }
}

/// Turns hardware keycodes into kvmd key events.
#[derive(Clone, Copy, Debug)]
pub struct KeyMapper {
    pub platform: KeyPlatform,
    pub swap_cmd_ctrl: bool,
}

impl KeyMapper {
    /// Maps one hardware key press or release. `None` means the key is unknown and should be left to the
    /// toolkit; `Some(vec)` means it was handled, and the vector may be empty (auto-repeat).
    pub fn handle(&self, tracker: &mut PressedTracker, hw_keycode: u32, pressed: bool) -> Option<Vec<InputEvent>> {
        let (mut code, physical_command) = match self.platform {
            KeyPlatform::Linux => {
                let evdev = u16::try_from(hw_keycode.checked_sub(8)?).ok()?;
                (code_for_evdev(evdev)?, false)
            }
            KeyPlatform::Mac => {
                let kvk = u16::try_from(hw_keycode).ok()?;
                (code_for_mac(kvk)?, matches!(kvk, 0x36 | 0x37))
            }
        };

        if self.swap_cmd_ctrl {
            code = match code {
                "MetaLeft" => "ControlLeft",
                "MetaRight" => "ControlRight",
                "ControlLeft" => "MetaLeft",
                "ControlRight" => "MetaRight",
                other => other,
            };
        }

        // macOS Caps Lock only reports toggles, so it is always sent as a tap to avoid a stuck key.
        if self.platform == KeyPlatform::Mac && code == "CapsLock" {
            let mut out = Vec::with_capacity(2);
            out.extend(tracker.key("CapsLock", true));
            out.extend(tracker.key("CapsLock", false));
            return Some(out);
        }

        let mut out = Vec::new();
        // Releasing the physical Command key releases held letters first, so a Command-chord never sticks.
        if physical_command && !pressed {
            out.extend(tracker.release_non_modifier_keys());
        }
        out.extend(tracker.key(code, pressed));
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::event::InputEvent;

    fn key(code: &'static str, pressed: bool) -> InputEvent {
        InputEvent::Key { code, pressed }
    }

    #[test]
    fn linux_offsets_by_8() {
        // evdev 30 = KeyA
        let m = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        assert_eq!(m.handle(&mut t, 38, true), Some(vec![key("KeyA", true)]));
        assert_eq!(m.handle(&mut t, 38, true), Some(vec![])); // auto-repeat
        assert_eq!(m.handle(&mut t, 3, true), None); // below 8
    }

    #[test]
    fn mac_unknown_is_none() {
        let m = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        assert_eq!(m.handle(&mut t, 0x3F, true), None); // Fn
        assert_eq!(m.handle(&mut t, 0x34, true), None);
        assert!(t.release_all().is_empty());
    }

    #[test]
    fn mac_caps_lock_is_always_a_tap() {
        let m = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        let tap = Some(vec![key("CapsLock", true), key("CapsLock", false)]);
        assert_eq!(m.handle(&mut t, 0x39, true), tap);
        assert_eq!(m.handle(&mut t, 0x39, false), tap);
        assert!(t.release_all().is_empty());
    }

    #[test]
    fn mac_cmd_release_releases_held_letters() {
        let m = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        assert_eq!(m.handle(&mut t, 0x37, true), Some(vec![key("MetaLeft", true)]));
        assert_eq!(m.handle(&mut t, 0x08, true), Some(vec![key("KeyC", true)]));
        assert_eq!(m.handle(&mut t, 0x38, true), Some(vec![key("ShiftLeft", true)]));
        assert_eq!(m.handle(&mut t, 0x37, false), Some(vec![key("KeyC", false), key("MetaLeft", false)]));
        // ShiftLeft is still held
        assert_eq!(m.handle(&mut t, 0x38, false), Some(vec![key("ShiftLeft", false)]));
        // late release of KeyC is unmatched
        assert_eq!(m.handle(&mut t, 0x08, false), Some(vec![]));
    }

    #[test]
    fn swap_maps_both_sides() {
        let mac = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: true };
        let mut t = PressedTracker::new();
        assert_eq!(mac.handle(&mut t, 0x37, true), Some(vec![key("ControlLeft", true)]));
        assert_eq!(mac.handle(&mut t, 0x37, false), Some(vec![key("ControlLeft", false)]));
        assert_eq!(mac.handle(&mut t, 0x36, true), Some(vec![key("ControlRight", true)]));
        assert_eq!(mac.handle(&mut t, 0x36, false), Some(vec![key("ControlRight", false)]));
        assert_eq!(mac.handle(&mut t, 0x3B, true), Some(vec![key("MetaLeft", true)]));
        assert_eq!(mac.handle(&mut t, 0x3B, false), Some(vec![key("MetaLeft", false)]));
        assert_eq!(mac.handle(&mut t, 0x3E, true), Some(vec![key("MetaRight", true)]));
        assert_eq!(mac.handle(&mut t, 0x3E, false), Some(vec![key("MetaRight", false)]));

        let linux = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: true };
        assert_eq!(linux.handle(&mut t, 125 + 8, true), Some(vec![key("ControlLeft", true)]));
        assert_eq!(linux.handle(&mut t, 125 + 8, false), Some(vec![key("ControlLeft", false)]));
        assert_eq!(linux.handle(&mut t, 29 + 8, true), Some(vec![key("MetaLeft", true)]));
        assert_eq!(linux.handle(&mut t, 29 + 8, false), Some(vec![key("MetaLeft", false)]));
    }

    #[test]
    fn swap_keeps_cmd_quirk_on_physical_key() {
        let m = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: true };
        let mut t = PressedTracker::new();
        assert_eq!(m.handle(&mut t, 0x37, true), Some(vec![key("ControlLeft", true)]));
        assert_eq!(m.handle(&mut t, 0x08, true), Some(vec![key("KeyC", true)]));
        assert_eq!(m.handle(&mut t, 0x37, false), Some(vec![key("KeyC", false), key("ControlLeft", false)]));

        // Physical Control (0x3B, swapped to MetaLeft) released while KeyC is held: KeyC stays down.
        assert_eq!(m.handle(&mut t, 0x3B, true), Some(vec![key("MetaLeft", true)]));
        assert_eq!(m.handle(&mut t, 0x08, true), Some(vec![key("KeyC", true)]));
        assert_eq!(m.handle(&mut t, 0x3B, false), Some(vec![key("MetaLeft", false)]));
        assert_eq!(m.handle(&mut t, 0x08, false), Some(vec![key("KeyC", false)]));
    }

    #[test]
    fn linux_has_no_mac_quirks() {
        let m = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        // CapsLock = evdev 58
        assert_eq!(m.handle(&mut t, 58 + 8, true), Some(vec![key("CapsLock", true)]));
        assert_eq!(m.handle(&mut t, 58 + 8, false), Some(vec![key("CapsLock", false)]));
        // MetaLeft = evdev 125; releasing it with KeyA held must not release KeyA
        assert_eq!(m.handle(&mut t, 125 + 8, true), Some(vec![key("MetaLeft", true)]));
        assert_eq!(m.handle(&mut t, 30 + 8, true), Some(vec![key("KeyA", true)]));
        assert_eq!(m.handle(&mut t, 125 + 8, false), Some(vec![key("MetaLeft", false)]));
        assert_eq!(m.handle(&mut t, 30 + 8, false), Some(vec![key("KeyA", false)]));
    }
}
