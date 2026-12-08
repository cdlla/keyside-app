//! Key combinations and recorded macros: pure model, no I/O.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::event::InputEvent;
use super::keys::known_codes;

/// Shortest wait between macro steps on playback.
pub const MACRO_MIN_GAP: Duration = Duration::from_millis(20);
/// Longest wait between macro steps on playback.
pub const MACRO_MAX_GAP: Duration = Duration::from_secs(2);
/// Most events a recording may hold.
pub const MACRO_MAX_EVENTS: usize = 2000;
/// Longest a recording may run.
pub const MACRO_MAX_DURATION: Duration = Duration::from_secs(300);

/// Built-in shortcuts shown in the command bar.
pub const BUILTIN_SHORTCUTS: &[(&str, &[&str])] = &[
    ("Ctrl+Alt+Del", &["ControlLeft", "AltLeft", "Delete"]),
    ("Ctrl+Alt+Backspace", &["ControlLeft", "AltLeft", "Backspace"]),
    ("Alt+Tab", &["AltLeft", "Tab"]),
    ("Alt+F4", &["AltLeft", "F4"]),
    ("Super", &["MetaLeft"]),
    ("Print Screen", &["PrintScreen"]),
];

/// The kvmd key name matching `name`, if it is a known one.
pub fn resolve_code(name: &str) -> Option<&'static str> {
    known_codes().find(|c| *c == name)
}

/// Presses in order, then releases in reverse order.
pub fn combo_events(codes: &[&'static str]) -> Vec<InputEvent> {
    let down = codes.iter().map(|&code| InputEvent::Key { code, pressed: true });
    let up = codes.iter().rev().map(|&code| InputEvent::Key { code, pressed: false });
    down.chain(up).collect()
}

/// A short human label for a key code.
pub fn key_label(code: &str) -> String {
    match code {
        "ControlLeft" | "ControlRight" => "Ctrl".into(),
        "AltLeft" | "AltRight" => "Alt".into(),
        "ShiftLeft" | "ShiftRight" => "Shift".into(),
        "MetaLeft" | "MetaRight" => "Super".into(),
        "PrintScreen" => "Print Screen".into(),
        "Delete" => "Del".into(),
        _ => {
            if let Some(rest) = code.strip_prefix("Key").filter(|r| r.len() == 1) {
                rest.into()
            } else if let Some(rest) = code.strip_prefix("Digit").filter(|r| r.len() == 1) {
                rest.into()
            } else {
                code.into()
            }
        }
    }
}

/// Labels joined with " + ".
pub fn combo_label(codes: &[&str]) -> String {
    codes.iter().map(|c| key_label(c)).collect::<Vec<_>>().join(" + ")
}

/// Ctrl+Alt+F`n` for a virtual-console switch. Panics unless `n` is in 1..=12.
pub fn ctrl_alt_f(n: u8) -> [&'static str; 3] {
    const F: [&str; 12] = ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12"];
    assert!((1..=12).contains(&n), "function key {n} out of range 1..=12");
    ["ControlLeft", "AltLeft", F[usize::from(n) - 1]]
}

/// A user-saved key combination, stored by key code. A field missing from a hand-edited file loads empty, which
/// leaves the entry disabled rather than failing the whole file.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct SavedShortcut {
    pub name: String,
    pub keys: Vec<String>,
}

impl SavedShortcut {
    /// The key codes, or `None` if the list is empty or any key is unknown.
    pub fn resolve(&self) -> Option<Vec<&'static str>> {
        if self.keys.is_empty() {
            return None;
        }
        self.keys.iter().map(|k| resolve_code(k)).collect()
    }
}

/// One recorded key event; `delay_ms` is the wait before it.
///
/// Loads from a hand-edited file even with fields missing: a missing `delay_ms` is no wait (the shortest gap), and
/// a step without `code` or `pressed` has no usable key, so its macro shows disabled. (Without `pressed` the step's
/// code is dropped: guessing press or release would play something the user never recorded.)
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(from = "StoredStep")]
pub struct MacroStep {
    pub code: String,
    pub pressed: bool,
    pub delay_ms: u32,
}

/// A `MacroStep` as read from the file, every field optional.
#[derive(Deserialize, Default)]
#[serde(default)]
struct StoredStep {
    code: String,
    pressed: Option<bool>,
    delay_ms: u32,
}

impl From<StoredStep> for MacroStep {
    fn from(s: StoredStep) -> Self {
        match s.pressed {
            Some(pressed) => MacroStep { code: s.code, pressed, delay_ms: s.delay_ms },
            None => MacroStep { code: String::new(), pressed: false, delay_ms: s.delay_ms },
        }
    }
}

/// A recorded key sequence. A field missing from a hand-edited file loads empty, which leaves the macro disabled.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct SavedMacro {
    pub name: String,
    pub steps: Vec<MacroStep>,
}

impl SavedMacro {
    /// Playback schedule with each wait clamped to the gap limits; `None` if empty or any code is unknown.
    pub fn schedule(&self) -> Option<Vec<(Duration, InputEvent)>> {
        if self.steps.is_empty() {
            return None;
        }
        self.steps
            .iter()
            .map(|s| {
                let code = resolve_code(&s.code)?;
                let gap = Duration::from_millis(u64::from(s.delay_ms)).clamp(MACRO_MIN_GAP, MACRO_MAX_GAP);
                Some((gap, InputEvent::Key { code, pressed: s.pressed }))
            })
            .collect()
    }
}

/// Result of recording one event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordOutcome {
    Recorded,
    LimitReached,
}

/// Collects key events with their timing.
pub struct MacroRecorder {
    start: Instant,
    last: Instant,
    steps: Vec<MacroStep>,
}

impl MacroRecorder {
    pub fn new(start: Instant) -> Self {
        MacroRecorder { start, last: start, steps: Vec::new() }
    }

    /// Stores the event unless a limit is reached.
    pub fn push(&mut self, code: &'static str, pressed: bool, at: Instant) -> RecordOutcome {
        if self.steps.len() >= MACRO_MAX_EVENTS || self.limit_reached(at) {
            return RecordOutcome::LimitReached;
        }
        let gap = at.saturating_duration_since(self.last);
        let delay_ms = u32::try_from(gap.as_millis()).unwrap_or(u32::MAX);
        self.steps.push(MacroStep { code: code.into(), pressed, delay_ms });
        self.last = at;
        RecordOutcome::Recorded
    }

    /// True once the recording has run for the maximum duration or holds the maximum events.
    pub fn limit_reached(&self, now: Instant) -> bool {
        self.steps.len() >= MACRO_MAX_EVENTS || now.saturating_duration_since(self.start) >= MACRO_MAX_DURATION
    }

    pub fn len(&self) -> usize {
        self.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub fn finish(self, name: String) -> SavedMacro {
        SavedMacro { name, steps: self.steps }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: &'static str, pressed: bool) -> InputEvent {
        InputEvent::Key { code, pressed }
    }

    #[test]
    fn combo_presses_in_order_releases_in_reverse() {
        let ev = combo_events(&["ControlLeft", "AltLeft", "Delete"]);
        assert_eq!(
            ev,
            vec![
                key("ControlLeft", true),
                key("AltLeft", true),
                key("Delete", true),
                key("Delete", false),
                key("AltLeft", false),
                key("ControlLeft", false),
            ]
        );
    }

    #[test]
    fn builtin_codes_are_known() {
        for (name, codes) in BUILTIN_SHORTCUTS {
            for c in *codes {
                assert!(resolve_code(c).is_some(), "{name}: {c}");
            }
        }
        for n in 1..=12 {
            for c in ctrl_alt_f(n) {
                assert!(resolve_code(c).is_some(), "F{n}: {c}");
            }
        }
        assert_eq!(ctrl_alt_f(12)[2], "F12");
    }

    #[test]
    #[should_panic]
    fn ctrl_alt_f_rejects_zero() {
        ctrl_alt_f(0);
    }

    #[test]
    fn combo_label_reads_naturally() {
        assert_eq!(combo_label(&["ControlLeft", "AltLeft", "F2"]), "Ctrl + Alt + F2");
        assert_eq!(combo_label(&["KeyA"]), "A");
        assert_eq!(key_label("Digit5"), "5");
        assert_eq!(key_label("PrintScreen"), "Print Screen");
        assert_eq!(key_label("Delete"), "Del");
        assert_eq!(key_label("MetaRight"), "Super");
    }

    #[test]
    fn shortcut_with_unknown_code_does_not_resolve() {
        let s = SavedShortcut { name: "x".into(), keys: vec!["ControlLeft".into(), "NoSuchKey".into()] };
        assert_eq!(s.resolve(), None);
        let e = SavedShortcut { name: "x".into(), keys: vec![] };
        assert_eq!(e.resolve(), None);
        let ok = SavedShortcut { name: "x".into(), keys: vec!["ControlLeft".into(), "KeyC".into()] };
        assert_eq!(ok.resolve(), Some(vec!["ControlLeft", "KeyC"]));
    }

    #[test]
    fn macro_schedule_clamps_gaps() {
        let step = |delay_ms| MacroStep { code: "KeyA".into(), pressed: true, delay_ms };
        let m = SavedMacro { name: "m".into(), steps: vec![step(0), step(5000), step(100)] };
        let gaps: Vec<_> = m.schedule().unwrap().into_iter().map(|(d, _)| d).collect();
        assert_eq!(gaps, vec![MACRO_MIN_GAP, MACRO_MAX_GAP, Duration::from_millis(100)]);
    }

    #[test]
    fn macro_schedule_rejects_unknown_or_empty() {
        let bad = SavedMacro {
            name: "m".into(),
            steps: vec![MacroStep { code: "Bogus".into(), pressed: true, delay_ms: 50 }],
        };
        assert!(bad.schedule().is_none());
        assert!(SavedMacro { name: "m".into(), steps: vec![] }.schedule().is_none());
    }

    #[test]
    fn recorder_stops_at_event_limit() {
        let start = Instant::now();
        let mut r = MacroRecorder::new(start);
        for i in 0..MACRO_MAX_EVENTS {
            assert_eq!(r.push("KeyA", i % 2 == 0, start), RecordOutcome::Recorded);
        }
        assert_eq!(r.push("KeyA", true, start), RecordOutcome::LimitReached);
        assert_eq!(r.len(), 2000);
    }

    #[test]
    fn recorder_stops_at_time_limit() {
        let start = Instant::now();
        let mut r = MacroRecorder::new(start);
        assert!(!r.limit_reached(start + Duration::from_secs(299)));
        assert!(r.limit_reached(start + Duration::from_secs(300)));
        assert_eq!(r.push("KeyA", true, start + Duration::from_secs(301)), RecordOutcome::LimitReached);
        assert_eq!(r.len(), 0);
    }

    #[test]
    fn recorder_records_gaps() {
        let start = Instant::now();
        let mut r = MacroRecorder::new(start);
        r.push("KeyA", true, start + Duration::from_millis(500));
        r.push("KeyA", false, start + Duration::from_millis(800));
        let m = r.finish("m".into());
        assert_eq!(m.steps.iter().map(|s| s.delay_ms).collect::<Vec<_>>(), vec![500, 300]);
    }
}
