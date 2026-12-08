//! Linux evdev and macOS virtual key codes to `KeyboardEvent.code` names (spec Appendix A).

/// Sorted by evdev code. `ContextMenu` appears twice (127 and 438).
pub(crate) const TABLE: &[(u16, &str)] = &[
    (1, "Escape"),
    (2, "Digit1"),
    (3, "Digit2"),
    (4, "Digit3"),
    (5, "Digit4"),
    (6, "Digit5"),
    (7, "Digit6"),
    (8, "Digit7"),
    (9, "Digit8"),
    (10, "Digit9"),
    (11, "Digit0"),
    (12, "Minus"),
    (13, "Equal"),
    (14, "Backspace"),
    (15, "Tab"),
    (16, "KeyQ"),
    (17, "KeyW"),
    (18, "KeyE"),
    (19, "KeyR"),
    (20, "KeyT"),
    (21, "KeyY"),
    (22, "KeyU"),
    (23, "KeyI"),
    (24, "KeyO"),
    (25, "KeyP"),
    (26, "BracketLeft"),
    (27, "BracketRight"),
    (28, "Enter"),
    (29, "ControlLeft"),
    (30, "KeyA"),
    (31, "KeyS"),
    (32, "KeyD"),
    (33, "KeyF"),
    (34, "KeyG"),
    (35, "KeyH"),
    (36, "KeyJ"),
    (37, "KeyK"),
    (38, "KeyL"),
    (39, "Semicolon"),
    (40, "Quote"),
    (41, "Backquote"),
    (42, "ShiftLeft"),
    (43, "Backslash"),
    (44, "KeyZ"),
    (45, "KeyX"),
    (46, "KeyC"),
    (47, "KeyV"),
    (48, "KeyB"),
    (49, "KeyN"),
    (50, "KeyM"),
    (51, "Comma"),
    (52, "Period"),
    (53, "Slash"),
    (54, "ShiftRight"),
    (55, "NumpadMultiply"),
    (56, "AltLeft"),
    (57, "Space"),
    (58, "CapsLock"),
    (59, "F1"),
    (60, "F2"),
    (61, "F3"),
    (62, "F4"),
    (63, "F5"),
    (64, "F6"),
    (65, "F7"),
    (66, "F8"),
    (67, "F9"),
    (68, "F10"),
    (69, "NumLock"),
    (70, "ScrollLock"),
    (71, "Numpad7"),
    (72, "Numpad8"),
    (73, "Numpad9"),
    (74, "NumpadSubtract"),
    (75, "Numpad4"),
    (76, "Numpad5"),
    (77, "Numpad6"),
    (78, "NumpadAdd"),
    (79, "Numpad1"),
    (80, "Numpad2"),
    (81, "Numpad3"),
    (82, "Numpad0"),
    (83, "NumpadDecimal"),
    (86, "IntlBackslash"),
    (87, "F11"),
    (88, "F12"),
    (89, "IntlRo"),
    (90, "KanaMode"),
    (92, "Convert"),
    (94, "NonConvert"),
    (96, "NumpadEnter"),
    (97, "ControlRight"),
    (98, "NumpadDivide"),
    (99, "PrintScreen"),
    (100, "AltRight"),
    (102, "Home"),
    (103, "ArrowUp"),
    (104, "PageUp"),
    (105, "ArrowLeft"),
    (106, "ArrowRight"),
    (107, "End"),
    (108, "ArrowDown"),
    (109, "PageDown"),
    (110, "Insert"),
    (111, "Delete"),
    (113, "AudioVolumeMute"),
    (114, "AudioVolumeDown"),
    (115, "AudioVolumeUp"),
    (116, "Power"),
    (119, "Pause"),
    (124, "IntlYen"),
    (125, "MetaLeft"),
    (126, "MetaRight"),
    (127, "ContextMenu"),
    (183, "F13"),
    (184, "F14"),
    (185, "F15"),
    (186, "F16"),
    (187, "F17"),
    (188, "F18"),
    (189, "F19"),
    (190, "F20"),
    (191, "F21"),
    (192, "F22"),
    (193, "F23"),
    (194, "F24"),
    (438, "ContextMenu"),
];

/// Returns the `KeyboardEvent.code` name for a Linux evdev key code, if known.
pub fn code_for_evdev(evdev: u16) -> Option<&'static str> {
    TABLE.binary_search_by_key(&evdev, |&(ev, _)| ev).ok().map(|i| TABLE[i].1)
}

/// Macintosh virtual key codes (Carbon `kVK_*`) to `KeyboardEvent.code` names, sorted by code.
/// Fn (`0x3F`) is deliberately absent: it is never forwarded.
pub(crate) const MAC_TABLE: &[(u16, &str)] = &[
    (0x00, "KeyA"),
    (0x01, "KeyS"),
    (0x02, "KeyD"),
    (0x03, "KeyF"),
    (0x04, "KeyH"),
    (0x05, "KeyG"),
    (0x06, "KeyZ"),
    (0x07, "KeyX"),
    (0x08, "KeyC"),
    (0x09, "KeyV"),
    (0x0A, "IntlBackslash"),
    (0x0B, "KeyB"),
    (0x0C, "KeyQ"),
    (0x0D, "KeyW"),
    (0x0E, "KeyE"),
    (0x0F, "KeyR"),
    (0x10, "KeyY"),
    (0x11, "KeyT"),
    (0x12, "Digit1"),
    (0x13, "Digit2"),
    (0x14, "Digit3"),
    (0x15, "Digit4"),
    (0x16, "Digit6"),
    (0x17, "Digit5"),
    (0x18, "Equal"),
    (0x19, "Digit9"),
    (0x1A, "Digit7"),
    (0x1B, "Minus"),
    (0x1C, "Digit8"),
    (0x1D, "Digit0"),
    (0x1E, "BracketRight"),
    (0x1F, "KeyO"),
    (0x20, "KeyU"),
    (0x21, "BracketLeft"),
    (0x22, "KeyI"),
    (0x23, "KeyP"),
    (0x24, "Enter"),
    (0x25, "KeyL"),
    (0x26, "KeyJ"),
    (0x27, "Quote"),
    (0x28, "KeyK"),
    (0x29, "Semicolon"),
    (0x2A, "Backslash"),
    (0x2B, "Comma"),
    (0x2C, "Slash"),
    (0x2D, "KeyN"),
    (0x2E, "KeyM"),
    (0x2F, "Period"),
    (0x30, "Tab"),
    (0x31, "Space"),
    (0x32, "Backquote"),
    (0x33, "Backspace"),
    (0x35, "Escape"),
    (0x36, "MetaRight"),
    (0x37, "MetaLeft"),
    (0x38, "ShiftLeft"),
    (0x39, "CapsLock"),
    (0x3A, "AltLeft"),
    (0x3B, "ControlLeft"),
    (0x3C, "ShiftRight"),
    (0x3D, "AltRight"),
    (0x3E, "ControlRight"),
    (0x40, "F17"),
    (0x41, "NumpadDecimal"),
    (0x43, "NumpadMultiply"),
    (0x45, "NumpadAdd"),
    (0x47, "NumLock"),
    (0x48, "AudioVolumeUp"),
    (0x49, "AudioVolumeDown"),
    (0x4A, "AudioVolumeMute"),
    (0x4B, "NumpadDivide"),
    (0x4C, "NumpadEnter"),
    (0x4E, "NumpadSubtract"),
    (0x4F, "F18"),
    (0x50, "F19"),
    (0x52, "Numpad0"),
    (0x53, "Numpad1"),
    (0x54, "Numpad2"),
    (0x55, "Numpad3"),
    (0x56, "Numpad4"),
    (0x57, "Numpad5"),
    (0x58, "Numpad6"),
    (0x59, "Numpad7"),
    (0x5A, "F20"),
    (0x5B, "Numpad8"),
    (0x5C, "Numpad9"),
    (0x5D, "IntlYen"),
    (0x5E, "IntlRo"),
    (0x60, "F5"),
    (0x61, "F6"),
    (0x62, "F7"),
    (0x63, "F3"),
    (0x64, "F8"),
    (0x65, "F9"),
    (0x67, "F11"),
    (0x69, "F13"),
    (0x6A, "F16"),
    (0x6B, "F14"),
    (0x6D, "F10"),
    (0x6E, "ContextMenu"),
    (0x6F, "F12"),
    (0x71, "F15"),
    (0x72, "Insert"),
    (0x73, "Home"),
    (0x74, "PageUp"),
    (0x75, "Delete"),
    (0x76, "F4"),
    (0x77, "End"),
    (0x78, "F2"),
    (0x79, "PageDown"),
    (0x7A, "F1"),
    (0x7B, "ArrowLeft"),
    (0x7C, "ArrowRight"),
    (0x7D, "ArrowDown"),
    (0x7E, "ArrowUp"),
];

/// Returns the `KeyboardEvent.code` name for a macOS virtual key code, if known.
pub fn code_for_mac(kvk: u16) -> Option<&'static str> {
    MAC_TABLE.binary_search_by_key(&kvk, |&(k, _)| k).ok().map(|i| MAC_TABLE[i].1)
}

/// The distinct kvmd key names (126; `ContextMenu` is listed once).
pub fn known_codes() -> impl Iterator<Item = &'static str> {
    let mut seen: Vec<&'static str> = Vec::new();
    TABLE.iter().map(|&(_, name)| name).filter(move |name| {
        if seen.contains(name) {
            false
        } else {
            seen.push(name);
            true
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evdev_codes() {
        for (ev, code) in [
            (30, "KeyA"),
            (28, "Enter"),
            (125, "MetaLeft"),
            (96, "NumpadEnter"),
            (88, "F12"),
            (99, "PrintScreen"),
            (438, "ContextMenu"),
            (127, "ContextMenu"),
            (194, "F24"),
        ] {
            assert_eq!(code_for_evdev(ev), Some(code), "evdev {ev}");
        }
        assert_eq!(code_for_evdev(0), None);
        assert_eq!(code_for_evdev(999), None);
    }

    #[test]
    fn covers_all_kvmd_names() {
        assert_eq!(known_codes().count(), 126);
    }

    #[test]
    fn mac_codes() {
        for (kvk, code) in [
            (0x00, "KeyA"),
            (0x24, "Enter"),
            (0x37, "MetaLeft"),
            (0x36, "MetaRight"),
            (0x3A, "AltLeft"),
            (0x3D, "AltRight"),
            (0x3B, "ControlLeft"),
            (0x3E, "ControlRight"),
            (0x38, "ShiftLeft"),
            (0x39, "CapsLock"),
            (0x32, "Backquote"),
            (0x0A, "IntlBackslash"),
            (0x7E, "ArrowUp"),
            (0x4C, "NumpadEnter"),
            (0x6F, "F12"),
            (0x75, "Delete"),
            (0x33, "Backspace"),
        ] {
            assert_eq!(code_for_mac(kvk), Some(code), "kvk {kvk:#04x}");
        }
    }

    #[test]
    fn mac_unmapped() {
        for kvk in [0x3F /* Fn */, 0x34, 0x66 /* JIS Eisu */, 0x68 /* JIS Kana */, 0x51, 0x5F, 0xFFFF] {
            assert_eq!(code_for_mac(kvk), None, "kvk {kvk:#04x}");
        }
    }

    #[test]
    fn mac_table_sorted_and_known() {
        assert!(MAC_TABLE.windows(2).all(|w| w[0].0 < w[1].0));
        let known: Vec<_> = known_codes().collect();
        for &(_, name) in MAC_TABLE {
            assert!(known.contains(&name), "{name} is not a kvmd key");
        }
    }
}
