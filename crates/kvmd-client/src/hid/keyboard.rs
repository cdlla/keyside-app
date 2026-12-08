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
    ///
    /// When `presses_allowed` is false (a dialog has focus) presses are dropped, but releases are kept so no
    /// key sticks, and macOS Caps Lock, which is a full tap per event, is dropped.
    pub fn handle(
        &self,
        tracker: &mut PressedTracker,
        hw_keycode: u32,
        pressed: bool,
        presses_allowed: bool,
    ) -> Option<Vec<InputEvent>> {
        let mut pressed = pressed;
        let (mut code, physical_command, mac_modifier) = match self.platform {
            KeyPlatform::Linux => {
                let evdev = u16::try_from(hw_keycode.checked_sub(8)?).ok()?;
                (code_for_evdev(evdev)?, false, false)
            }
            KeyPlatform::Mac => {
                let kvk = u16::try_from(hw_keycode).ok()?;
                (code_for_mac(kvk)?, matches!(kvk, 0x36 | 0x37), matches!(kvk, 0x36..=0x38 | 0x3A..=0x3E))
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

        // GDK on macOS derives modifier press/release from a flag shared by the left and right key, so releasing
        // one side while the other is held arrives as a press. Modifiers never auto-repeat, so a "press" of a
        // modifier that is already held is really its release.
        if mac_modifier && pressed && tracker.is_held(code) {
            pressed = false;
        }

        // macOS Caps Lock only reports toggles, so it is always sent as a tap to avoid a stuck key.
        if self.platform == KeyPlatform::Mac && code == "CapsLock" {
            if !presses_allowed {
                return Some(Vec::new());
            }
            let mut out = Vec::with_capacity(2);
            out.extend(tracker.key("CapsLock", true));
            out.extend(tracker.key("CapsLock", false));
            return Some(out);
        }

        if pressed && !presses_allowed {
            return Some(Vec::new());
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

    fn key(code: &'static str, pressed: bool) -> InputEvent {
        InputEvent::Key { code, pressed }
    }

    #[test]
    fn linux_offsets_by_8() {
        // evdev 30 = KeyA
        let m = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        assert_eq!(m.handle(&mut t, 38, true, true), Some(vec![key("KeyA", true)]));
        assert_eq!(m.handle(&mut t, 38, true, true), Some(vec![])); // auto-repeat
        assert_eq!(m.handle(&mut t, 3, true, true), None); // below 8
    }

    #[test]
    fn mac_unknown_is_none() {
        let m = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        assert_eq!(m.handle(&mut t, 0x3F, true, true), None); // Fn
        assert_eq!(m.handle(&mut t, 0x34, true, true), None);
        assert!(t.release_all().is_empty());
    }

    #[test]
    fn mac_caps_lock_is_always_a_tap() {
        let m = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        let tap = Some(vec![key("CapsLock", true), key("CapsLock", false)]);
        assert_eq!(m.handle(&mut t, 0x39, true, true), tap);
        assert_eq!(m.handle(&mut t, 0x39, false, true), tap);
        assert!(t.release_all().is_empty());
    }

    #[test]
    fn mac_cmd_release_releases_held_letters() {
        let m = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        assert_eq!(m.handle(&mut t, 0x37, true, true), Some(vec![key("MetaLeft", true)]));
        assert_eq!(m.handle(&mut t, 0x08, true, true), Some(vec![key("KeyC", true)]));
        assert_eq!(m.handle(&mut t, 0x38, true, true), Some(vec![key("ShiftLeft", true)]));
        assert_eq!(m.handle(&mut t, 0x37, false, true), Some(vec![key("KeyC", false), key("MetaLeft", false)]));
        // ShiftLeft is still held
        assert_eq!(m.handle(&mut t, 0x38, false, true), Some(vec![key("ShiftLeft", false)]));
        // late release of KeyC is unmatched
        assert_eq!(m.handle(&mut t, 0x08, false, true), Some(vec![]));
    }

    #[test]
    fn swap_maps_both_sides() {
        let mac = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: true };
        let mut t = PressedTracker::new();
        assert_eq!(mac.handle(&mut t, 0x37, true, true), Some(vec![key("ControlLeft", true)]));
        assert_eq!(mac.handle(&mut t, 0x37, false, true), Some(vec![key("ControlLeft", false)]));
        assert_eq!(mac.handle(&mut t, 0x36, true, true), Some(vec![key("ControlRight", true)]));
        assert_eq!(mac.handle(&mut t, 0x36, false, true), Some(vec![key("ControlRight", false)]));
        assert_eq!(mac.handle(&mut t, 0x3B, true, true), Some(vec![key("MetaLeft", true)]));
        assert_eq!(mac.handle(&mut t, 0x3B, false, true), Some(vec![key("MetaLeft", false)]));
        assert_eq!(mac.handle(&mut t, 0x3E, true, true), Some(vec![key("MetaRight", true)]));
        assert_eq!(mac.handle(&mut t, 0x3E, false, true), Some(vec![key("MetaRight", false)]));

        let linux = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: true };
        assert_eq!(linux.handle(&mut t, 125 + 8, true, true), Some(vec![key("ControlLeft", true)]));
        assert_eq!(linux.handle(&mut t, 125 + 8, false, true), Some(vec![key("ControlLeft", false)]));
        assert_eq!(linux.handle(&mut t, 29 + 8, true, true), Some(vec![key("MetaLeft", true)]));
        assert_eq!(linux.handle(&mut t, 29 + 8, false, true), Some(vec![key("MetaLeft", false)]));
    }

    #[test]
    fn swap_keeps_cmd_quirk_on_physical_key() {
        let m = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: true };
        let mut t = PressedTracker::new();
        assert_eq!(m.handle(&mut t, 0x37, true, true), Some(vec![key("ControlLeft", true)]));
        assert_eq!(m.handle(&mut t, 0x08, true, true), Some(vec![key("KeyC", true)]));
        assert_eq!(m.handle(&mut t, 0x37, false, true), Some(vec![key("KeyC", false), key("ControlLeft", false)]));

        // Physical Control (0x3B, swapped to MetaLeft) released while KeyC is held: KeyC stays down.
        assert_eq!(m.handle(&mut t, 0x3B, true, true), Some(vec![key("MetaLeft", true)]));
        assert_eq!(m.handle(&mut t, 0x08, true, true), Some(vec![key("KeyC", true)]));
        assert_eq!(m.handle(&mut t, 0x3B, false, true), Some(vec![key("MetaLeft", false)]));
        assert_eq!(m.handle(&mut t, 0x08, false, true), Some(vec![key("KeyC", false)]));
    }

    #[test]
    fn linux_has_no_mac_quirks() {
        let m = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        // CapsLock = evdev 58
        assert_eq!(m.handle(&mut t, 58 + 8, true, true), Some(vec![key("CapsLock", true)]));
        assert_eq!(m.handle(&mut t, 58 + 8, false, true), Some(vec![key("CapsLock", false)]));
        // MetaLeft = evdev 125; releasing it with KeyA held must not release KeyA
        assert_eq!(m.handle(&mut t, 125 + 8, true, true), Some(vec![key("MetaLeft", true)]));
        assert_eq!(m.handle(&mut t, 30 + 8, true, true), Some(vec![key("KeyA", true)]));
        assert_eq!(m.handle(&mut t, 125 + 8, false, true), Some(vec![key("MetaLeft", false)]));
        assert_eq!(m.handle(&mut t, 30 + 8, false, true), Some(vec![key("KeyA", false)]));
    }

    #[test]
    fn mac_split_shift_release_arrives_as_press() {
        let m = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        assert_eq!(m.handle(&mut t, 0x38, true, true), Some(vec![key("ShiftLeft", true)]));
        assert_eq!(m.handle(&mut t, 0x00, true, true), Some(vec![key("KeyA", true)]));
        assert_eq!(m.handle(&mut t, 0x3C, true, true), Some(vec![key("ShiftRight", true)]));
        // GDK reports releasing ShiftLeft (ShiftRight still held) as a press.
        assert_eq!(m.handle(&mut t, 0x38, true, true), Some(vec![key("ShiftLeft", false)]));
        assert_eq!(m.handle(&mut t, 0x3C, false, true), Some(vec![key("ShiftRight", false)]));
        assert_eq!(m.handle(&mut t, 0x00, false, true), Some(vec![key("KeyA", false)]));
        assert!(t.release_all().is_empty());
    }

    fn both_command_sequence(swap: bool) {
        let m = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: swap };
        let (l, r) = if swap { ("ControlLeft", "ControlRight") } else { ("MetaLeft", "MetaRight") };
        let mut t = PressedTracker::new();
        assert_eq!(m.handle(&mut t, 0x37, true, true), Some(vec![key(l, true)]));
        assert_eq!(m.handle(&mut t, 0x36, true, true), Some(vec![key(r, true)]));
        assert_eq!(m.handle(&mut t, 0x08, true, true), Some(vec![key("KeyC", true)]));
        // Releasing left Command with right held arrives as a press: converted, and the flush fires.
        assert_eq!(m.handle(&mut t, 0x37, true, true), Some(vec![key("KeyC", false), key(l, false)]));
        assert_eq!(m.handle(&mut t, 0x36, false, true), Some(vec![key(r, false)]));
        assert!(t.release_all().is_empty());
    }

    #[test]
    fn mac_both_commands_release_one_then_other() {
        both_command_sequence(false);
    }

    #[test]
    fn mac_both_commands_release_with_swap() {
        both_command_sequence(true);
    }

    #[test]
    fn presses_not_allowed_drops_presses_keeps_releases() {
        let m = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        assert_eq!(m.handle(&mut t, 0x00, true, true), Some(vec![key("KeyA", true)]));
        assert_eq!(m.handle(&mut t, 0x0B, true, false), Some(vec![])); // new press dropped
        assert_eq!(m.handle(&mut t, 0x00, false, false), Some(vec![key("KeyA", false)])); // release kept
        assert!(t.release_all().is_empty());
        assert_eq!(m.handle(&mut t, 0x3F, true, false), None); // unknown stays unhandled
    }

    #[test]
    fn presses_not_allowed_keeps_converted_modifier_release() {
        let m = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        m.handle(&mut t, 0x38, true, true);
        m.handle(&mut t, 0x3C, true, true);
        assert_eq!(m.handle(&mut t, 0x38, true, false), Some(vec![key("ShiftLeft", false)]));
        assert_eq!(m.handle(&mut t, 0x3C, false, false), Some(vec![key("ShiftRight", false)]));
    }

    #[test]
    fn presses_not_allowed_drops_mac_caps_lock_entirely() {
        let m = KeyMapper { platform: KeyPlatform::Mac, swap_cmd_ctrl: false };
        let mut t = PressedTracker::new();
        assert_eq!(m.handle(&mut t, 0x39, true, false), Some(vec![]));
        assert_eq!(m.handle(&mut t, 0x39, false, false), Some(vec![]));
        assert!(t.release_all().is_empty());
    }
}
