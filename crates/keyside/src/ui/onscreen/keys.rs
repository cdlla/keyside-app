//! The on-screen keyboard's keys, and where they are. They are named for a US keyboard; what one types is up to the
//! remote machine's layout.

use kvmd_client::hid::pointer::Rect;

use crate::ui::touch::Point;

/// One key.
#[derive(Debug, PartialEq)]
pub struct Key {
    /// Its `KeyboardEvent.code`; `None` for the key that hides the keyboard.
    pub code: Option<&'static str>,
    pub label: &'static str,
    /// What it types with Shift, where that isn't plain.
    pub shifted: Option<&'static str>,
    /// It does something other than type a character.
    pub special: bool,
    /// In quarters of a letter key's width.
    width: u16,
}

/// A key that types a letter.
const fn letter(code: &'static str, label: &'static str) -> Key {
    Key { code: Some(code), label, shifted: None, special: false, width: 4 }
}

/// A key that types one character, or another one with Shift.
const fn sign(code: &'static str, label: &'static str, shifted: &'static str, width: u16) -> Key {
    Key { code: Some(code), label, shifted: Some(shifted), special: false, width }
}

const fn special(code: &'static str, label: &'static str, width: u16) -> Key {
    Key { code: Some(code), label, shifted: None, special: true, width }
}

/// Six rows. Each one is as wide as the keyboard, however wide its keys say they are.
#[rustfmt::skip]
pub const ROWS: [&[Key]; 6] = [
    &[
        special("Escape", "Esc", 4), special("F1", "F1", 4), special("F2", "F2", 4), special("F3", "F3", 4),
        special("F4", "F4", 4), special("F5", "F5", 4), special("F6", "F6", 4), special("F7", "F7", 4),
        special("F8", "F8", 4), special("F9", "F9", 4), special("F10", "F10", 4), special("F11", "F11", 4),
        special("F12", "F12", 4), special("PrintScreen", "PrtSc", 4), special("Insert", "Ins", 4),
        special("Delete", "Del", 4),
        Key { code: None, label: "Hide", shifted: None, special: true, width: 4 },
    ],
    &[
        sign("Backquote", "`", "~", 4), sign("Digit1", "1", "!", 4), sign("Digit2", "2", "@", 4),
        sign("Digit3", "3", "#", 4), sign("Digit4", "4", "$", 4), sign("Digit5", "5", "%", 4),
        sign("Digit6", "6", "^", 4), sign("Digit7", "7", "&", 4), sign("Digit8", "8", "*", 4),
        sign("Digit9", "9", "(", 4), sign("Digit0", "0", ")", 4), sign("Minus", "-", "_", 4),
        sign("Equal", "=", "+", 4), special("Backspace", "Backspace", 8), special("Home", "Home", 4),
    ],
    &[
        special("Tab", "Tab", 6), letter("KeyQ", "Q"), letter("KeyW", "W"), letter("KeyE", "E"), letter("KeyR", "R"),
        letter("KeyT", "T"), letter("KeyY", "Y"), letter("KeyU", "U"), letter("KeyI", "I"), letter("KeyO", "O"),
        letter("KeyP", "P"), sign("BracketLeft", "[", "{", 4), sign("BracketRight", "]", "}", 4),
        sign("Backslash", "\\", "|", 6), special("PageUp", "PgUp", 4),
    ],
    &[
        special("CapsLock", "Caps", 7), letter("KeyA", "A"), letter("KeyS", "S"), letter("KeyD", "D"),
        letter("KeyF", "F"), letter("KeyG", "G"), letter("KeyH", "H"), letter("KeyJ", "J"), letter("KeyK", "K"),
        letter("KeyL", "L"), sign("Semicolon", ";", ":", 4), sign("Quote", "'", "\"", 4),
        special("Enter", "Enter", 9), special("PageDown", "PgDn", 4),
    ],
    &[
        special("ShiftLeft", "Shift", 5), sign("IntlBackslash", "<", ">", 4), letter("KeyZ", "Z"), letter("KeyX", "X"),
        letter("KeyC", "C"), letter("KeyV", "V"), letter("KeyB", "B"), letter("KeyN", "N"), letter("KeyM", "M"),
        sign("Comma", ",", "<", 4), sign("Period", ".", ">", 4), sign("Slash", "/", "?", 4),
        special("ShiftRight", "Shift", 7), special("ArrowUp", "↑", 4), special("End", "End", 4),
    ],
    &[
        special("ControlLeft", "Ctrl", 5), special("MetaLeft", "Win", 5), special("AltLeft", "Alt", 5),
        sign("Space", "", "", 25), special("AltRight", "AltGr", 4), special("ContextMenu", "Menu", 4),
        special("ControlRight", "Ctrl", 4), special("ArrowLeft", "←", 4), special("ArrowDown", "↓", 4),
        special("ArrowRight", "→", 4),
    ],
];

/// A row's height, where a letter key's row has 1: the top one is lower.
const ROW_HEIGHTS: [f64; 6] = [0.8, 1.0, 1.0, 1.0, 1.0, 1.0];
/// How many letter keys wide the keyboard is.
const COLUMNS: f64 = 16.0;
/// The space around the keys.
const PADDING: f64 = 4.0;
/// The keys get no wider than this in all.
const MAX_WIDTH: f64 = 1500.0;
/// A letter key's height for its width, and the smallest and largest one.
const KEY_SHAPE: f64 = 0.65;
const KEY_HEIGHT: (f64, f64) = (38.0, 56.0);
/// The narrowest keyboard, and how wide it would like to be.
pub const WIDTHS: (i32, i32) = (360, 960);

/// Every key, row by row.
pub fn all() -> impl Iterator<Item = &'static Key> {
    ROWS.into_iter().flatten()
}

/// How high a keyboard `width` wide is.
pub fn height(width: i32) -> i32 {
    let (_, across) = across(f64::from(width));
    let row = (across / COLUMNS * KEY_SHAPE).clamp(KEY_HEIGHT.0, KEY_HEIGHT.1);
    (row * ROW_HEIGHTS.iter().sum::<f64>() + 2.0 * PADDING).round() as i32
}

/// Where the keys of a keyboard `width` wide begin, and how wide they are in all.
fn across(width: f64) -> (f64, f64) {
    let keys = (width - 2.0 * PADDING).clamp(0.0, MAX_WIDTH);
    ((width - keys) / 2.0, keys)
}

/// Every key with the space it has in a `width`×`height` keyboard, in the order of [`all`]. The spaces touch.
pub fn spaces(width: f64, height: f64) -> impl Iterator<Item = (&'static Key, Rect)> {
    let (left, across) = across(width);
    let unit = (height - 2.0 * PADDING).max(0.0) / ROW_HEIGHTS.iter().sum::<f64>();
    let mut top = PADDING;
    ROWS.into_iter().zip(ROW_HEIGHTS).flat_map(move |(row, h)| {
        let (y, h) = (top, h * unit);
        top += h;
        let quarter = across / f64::from(row.iter().map(|k| k.width).sum::<u16>());
        let mut x = left;
        row.iter().map(move |key| {
            let w = f64::from(key.width) * quarter;
            let space = Rect { x, y, w, h };
            x += w;
            (key, space)
        })
    })
}

/// The key at `p` of a `width`×`height` keyboard. The space around the keys belongs to the nearest one.
pub fn at(p: Point, width: f64, height: f64) -> Option<&'static Key> {
    let (left, across) = across(width);
    if across <= 0.0 || p.x < left - PADDING || p.x >= left + across + PADDING || p.y < 0.0 || p.y >= height {
        return None;
    }
    let x = p.x.clamp(left, left + across - 0.01);
    let y = p.y.clamp(PADDING, (height - PADDING - 0.01).max(PADDING));
    let inside = |from: f64, size: f64, at: f64| from <= at && at < from + size;
    spaces(width, height).find(|(_, s)| inside(s.x, s.w, x) && inside(s.y, s.h, y)).map(|(key, _)| key)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use kvmd_client::hid::combo::resolve_code;

    use super::*;

    const W: f64 = 1280.0;

    fn key_at(x: f64, y: f64) -> Option<&'static str> {
        at(Point::new(x, y), W, f64::from(height(W as i32))).map(|k| k.label)
    }

    #[test]
    fn every_key_is_known_to_the_pikvm_and_there_once() {
        let codes: Vec<_> = all().filter_map(|k| k.code).collect();
        for code in &codes {
            assert!(resolve_code(code).is_some(), "{code}");
        }
        assert_eq!(codes.iter().collect::<HashSet<_>>().len(), codes.len());
        assert_eq!(all().filter(|k| k.code.is_none()).count(), 1);
    }

    #[test]
    fn rows_below_the_top_one_line_up() {
        for row in &ROWS[1..] {
            assert_eq!(row.iter().map(|k| k.width).sum::<u16>(), 64);
        }
        let x = |label| spaces(W, 300.0).find(|(k, _)| k.label == label).map(|(_, s)| s.x);
        assert_eq!(x("↑"), x("↓"));
    }

    #[test]
    fn keys_cover_the_keyboard() {
        let (w, h) = (W, f64::from(height(W as i32)));
        for x in 0..w as i32 {
            for y in [0.0, 20.0, 100.0, h - 1.0] {
                assert!(key_at(f64::from(x), y).is_some(), "nothing at {x},{y}");
            }
        }
        for (key, s) in spaces(w, h) {
            assert_eq!(at(Point::new(s.x + s.w / 2.0, s.y + s.h / 2.0), w, h), Some(key));
        }
    }

    #[test]
    fn corners_belong_to_the_keys_there() {
        let h = f64::from(height(W as i32));
        assert_eq!(key_at(0.0, 0.0), Some("Esc"));
        assert_eq!(key_at(W - 1.0, 0.0), Some("Hide"));
        assert_eq!(key_at(0.0, h - 1.0), Some("Ctrl"));
        assert_eq!(key_at(W - 1.0, h - 1.0), Some("→"));
        assert_eq!(key_at(W / 2.0, h), None);
        assert_eq!(key_at(-1.0, 50.0), None);
    }

    #[test]
    fn keys_are_big_enough_for_fingers_and_leave_room_for_the_picture() {
        for (w, most) in [(800, 260), (1280, 320), (1707, 340), (2560, 340)] {
            let h = height(w);
            assert!(h <= most, "{w} wide: {h}");
            let (_, s) = spaces(f64::from(w), f64::from(h)).find(|(k, _)| k.label == "Q").unwrap();
            assert!(s.w >= 44.0 && s.h >= 37.5, "{w} wide: {s:?}");
        }
    }

    #[test]
    fn a_very_wide_keyboard_stays_in_the_middle() {
        let (w, h) = (3000.0, f64::from(height(3000)));
        assert_eq!(at(Point::new(100.0, h / 2.0), w, h), None);
        assert_eq!(at(Point::new(1500.0, h - 20.0), w, h).and_then(|k| k.code), Some("Space"));
    }
}
