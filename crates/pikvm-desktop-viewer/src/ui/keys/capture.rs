//! Capturing local key events for the Send combination… and Record macro… dialogs.

use std::time::Instant;

use kvmd_client::hid::combo::{MacroRecorder, RecordOutcome, SavedMacro, combo_label};
use kvmd_client::hid::event::InputEvent;
use kvmd_client::hid::keyboard::KeyMapper;
use kvmd_client::hid::tracker::PressedTracker;

/// Local key events mapped to remote codes the way the session would map them, for the capture dialogs. A scratch
/// tracker filters auto-repeat and releases of keys pressed before the capture began.
#[derive(Default)]
struct KeyCapture {
    tracker: PressedTracker,
    held: Vec<&'static str>,
}

/// One captured key event. `alone` is true for a press made with no other key held.
struct CapturedKey {
    code: &'static str,
    pressed: bool,
    alone: bool,
}

impl KeyCapture {
    /// The remote key events for one local key event; `None` for a bare Esc (pressed with no other key held), which
    /// is not captured.
    fn key(&mut self, mapper: KeyMapper, keycode: u32, pressed: bool) -> Option<Vec<CapturedKey>> {
        let Some(events) = mapper.handle(&mut self.tracker, keycode, pressed, true) else {
            return Some(Vec::new());
        };
        let mut out = Vec::new();
        for ev in events {
            let InputEvent::Key { code, pressed } = ev else { continue };
            if pressed && code == "Escape" && self.held.is_empty() {
                self.tracker.key(code, false);
                return None;
            }
            let alone = pressed && self.held.is_empty();
            if pressed {
                self.held.push(code);
            } else {
                self.held.retain(|c| *c != code);
            }
            out.push(CapturedKey { code, pressed, alone });
        }
        Some(out)
    }

    fn all_released(&self) -> bool {
        self.held.is_empty()
    }
}

/// Captures one key combination from local key events: the remote codes of the presses, in order, until every key
/// is released. A press after a complete combination starts a new one.
#[derive(Default)]
pub struct ComboCapture {
    keys: KeyCapture,
    codes: Vec<&'static str>,
}

/// What a key event means to a capture dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureOutcome {
    /// Keep capturing.
    Continue,
    /// A bare Esc (no other key held): close the dialog like Cancel.
    Cancel,
}

impl ComboCapture {
    /// Feeds one local key event, mapped to remote codes the way the session would map it. A bare Esc is not
    /// recorded and asks for the dialog to close; Esc with another key held is captured like any key.
    pub fn key(&mut self, mapper: KeyMapper, keycode: u32, pressed: bool) -> CaptureOutcome {
        let Some(keys) = self.keys.key(mapper, keycode, pressed) else {
            return CaptureOutcome::Cancel;
        };
        for k in keys.into_iter().filter(|k| k.pressed) {
            if k.alone {
                self.codes.clear();
            }
            if !self.codes.contains(&k.code) {
                self.codes.push(k.code);
            }
        }
        CaptureOutcome::Continue
    }

    /// The captured codes once every key is released; `None` while keys are held or nothing has been pressed.
    pub fn codes(&self) -> Option<&[&'static str]> {
        (self.keys.all_released() && !self.codes.is_empty()).then_some(&self.codes[..])
    }

    /// The combination so far, as shown to the user.
    pub fn label(&self) -> Option<String> {
        (!self.codes.is_empty()).then(|| combo_label(&self.codes))
    }
}

/// Where a macro recording stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordState {
    Recording,
    /// Stopped by a bare Esc; the user can still Save or Cancel.
    Stopped,
    /// Stopped by the 5-minute or 2,000-event limit.
    LimitReached,
}

/// Records local key events, mapped like the session would map them, into a macro. A bare Esc ends the recording:
/// it cancels when nothing has been recorded, and otherwise stops capturing so the user can Save or Cancel. Esc
/// pressed with another key held is recorded.
pub struct MacroCapture {
    keys: KeyCapture,
    recorder: MacroRecorder,
    state: RecordState,
}

impl MacroCapture {
    pub fn new(start: Instant) -> Self {
        MacroCapture { keys: KeyCapture::default(), recorder: MacroRecorder::new(start), state: RecordState::Recording }
    }

    /// Feeds one local key event that happened at `at`. Ignored once the recording has stopped.
    pub fn key(&mut self, mapper: KeyMapper, keycode: u32, pressed: bool, at: Instant) -> CaptureOutcome {
        if self.state != RecordState::Recording {
            return CaptureOutcome::Continue;
        }
        let Some(keys) = self.keys.key(mapper, keycode, pressed) else {
            if self.recorder.is_empty() {
                return CaptureOutcome::Cancel;
            }
            self.state = RecordState::Stopped;
            return CaptureOutcome::Continue;
        };
        for k in keys {
            if self.recorder.push(k.code, k.pressed, at) == RecordOutcome::LimitReached {
                self.state = RecordState::LimitReached;
                break;
            }
        }
        self.tick(at);
        CaptureOutcome::Continue
    }

    /// Stops the recording once a limit is reached at `now`; returns true if this call stopped it.
    pub fn tick(&mut self, now: Instant) -> bool {
        if self.state == RecordState::Recording && self.recorder.limit_reached(now) {
            self.state = RecordState::LimitReached;
            return true;
        }
        false
    }

    pub fn state(&self) -> RecordState {
        self.state
    }

    /// Events recorded so far.
    pub fn len(&self) -> usize {
        self.recorder.len()
    }

    pub fn is_empty(&self) -> bool {
        self.recorder.is_empty()
    }

    /// The recorded macro under `name`.
    pub fn finish(self, name: String) -> SavedMacro {
        self.recorder.finish(name)
    }
}

/// What opening a capture dialog sends first: everything held on the remote machine is released, since the keys
/// that follow go to the dialog.
pub fn release_before_capture(tracker: &mut PressedTracker) -> Vec<InputEvent> {
    tracker.release_all()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gtk::glib;
    use kvmd_client::hid::combo::{MACRO_MAX_DURATION, MACRO_MAX_EVENTS};
    use kvmd_client::hid::keyboard::KeyPlatform;

    use super::super::test_support::*;
    use super::*;
    use crate::ui::input::route_key;
    use crate::ui::viewer::BarUse;

    #[test]
    fn capture_records_presses_until_all_released() {
        let mut c = ComboCapture::default();
        assert_eq!(c.codes(), None);
        assert_eq!(c.label(), None);
        c.key(LINUX, CTRL, true);
        c.key(LINUX, ALT, true);
        c.key(LINUX, ALT, true); // auto-repeat
        c.key(LINUX, F2, true);
        assert_eq!(c.codes(), None, "not complete while keys are held");
        assert_eq!(c.label().as_deref(), Some("Ctrl + Alt + F2"));
        c.key(LINUX, F2, false);
        c.key(LINUX, CTRL, false);
        assert_eq!(c.codes(), None);
        c.key(LINUX, ALT, false);
        assert_eq!(c.codes(), Some(&["ControlLeft", "AltLeft", "F2"][..]));
        assert_eq!(c.label().as_deref(), Some("Ctrl + Alt + F2"));
        // A new press after a complete combination starts over.
        c.key(LINUX, KEY_A, true);
        assert_eq!(c.codes(), None);
        assert_eq!(c.label().as_deref(), Some("A"));
        c.key(LINUX, KEY_A, false);
        assert_eq!(c.codes(), Some(&["KeyA"][..]));
    }

    #[test]
    fn bare_esc_cancels_without_recording() {
        let mut session = PressedTracker::new();
        let mut c = ComboCapture::default();
        let (sent, _) = route_key(LINUX, &mut session, ESC, true, true, BarUse::default());
        assert!(sent.is_empty());
        assert_eq!(c.key(LINUX, ESC, true), CaptureOutcome::Cancel);
        assert_eq!(c.codes(), None);
        assert_eq!(c.label(), None);
        // Its release, if it arrives before the dialog is gone, records and sends nothing either.
        let (sent, _) = route_key(LINUX, &mut session, ESC, false, true, BarUse::default());
        assert!(sent.is_empty());
        assert_eq!(c.key(LINUX, ESC, false), CaptureOutcome::Continue);
        assert_eq!(c.codes(), None);
    }

    #[test]
    fn esc_with_another_key_held_is_captured() {
        let mut c = ComboCapture::default();
        for (keycode, pressed) in [(CTRL, true), (ESC, true), (ESC, false), (CTRL, false)] {
            assert_eq!(c.key(LINUX, keycode, pressed), CaptureOutcome::Continue);
        }
        assert_eq!(c.codes(), Some(&["ControlLeft", "Escape"][..]));
        assert_eq!(c.label().as_deref(), Some("Ctrl + Escape"));
    }

    #[test]
    fn capture_ignores_releases_of_keys_held_before_it_opened() {
        let mut c = ComboCapture::default();
        c.key(LINUX, CTRL, false);
        assert_eq!(c.label(), None);
        c.key(LINUX, KEY_A, true);
        c.key(LINUX, KEY_A, false);
        assert_eq!(c.codes(), Some(&["KeyA"][..]));
    }

    #[test]
    fn capture_stores_codes_after_the_mapper() {
        let swapped = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: true };
        let mut c = ComboCapture::default();
        c.key(swapped, LEFT_META, true);
        c.key(swapped, KEY_A, true);
        c.key(swapped, KEY_A, false);
        c.key(swapped, LEFT_META, false);
        assert_eq!(c.codes(), Some(&["ControlLeft", "KeyA"][..]));
    }

    #[test]
    fn capture_never_reaches_the_remote() {
        // The session's tracker holds Ctrl when the dialog opens.
        let mut session = PressedTracker::new();
        let (sent, _) = route_key(LINUX, &mut session, CTRL, true, false, BarUse::default());
        assert_eq!(sent, vec![key("ControlLeft", true)]);
        assert_eq!(release_before_capture(&mut session), vec![key("ControlLeft", false)]);
        // While the dialog is visible the window's controller forwards nothing; the dialog captures the keys.
        let mut c = ComboCapture::default();
        for (keycode, pressed) in [(CTRL, false), (ALT, true), (F2, true), (F2, false), (ALT, false)] {
            let (sent, prop) = route_key(LINUX, &mut session, keycode, pressed, true, BarUse::default());
            assert!(sent.is_empty(), "{keycode} {pressed} reached the remote");
            assert_eq!(prop, glib::Propagation::Proceed);
            c.key(LINUX, keycode, pressed);
        }
        assert_eq!(c.codes(), Some(&["AltLeft", "F2"][..]));
    }

    #[test]
    fn recording_never_reaches_the_remote() {
        let mut session = PressedTracker::new();
        let mut c = MacroCapture::new(Instant::now());
        for (keycode, pressed) in typed_abc() {
            let (sent, _) = route_key(LINUX, &mut session, keycode, pressed, true, BarUse::default());
            assert!(sent.is_empty());
            c.key(LINUX, keycode, pressed, Instant::now());
        }
        assert_eq!(c.len(), 6);
    }

    #[test]
    fn recording_stores_codes_after_the_mapper() {
        let swapped = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: true };
        let (c, _) = record(swapped, &[(LEFT_META, true), (KEY_A, true), (KEY_A, false), (LEFT_META, false)]);
        let codes: Vec<_> = c.finish("m".into()).steps.into_iter().map(|s| (s.code, s.pressed)).collect();
        assert_eq!(
            codes,
            vec![
                ("ControlLeft".into(), true),
                ("KeyA".into(), true),
                ("KeyA".into(), false),
                ("ControlLeft".into(), false),
            ]
        );
    }

    #[test]
    fn bare_esc_cancels_an_empty_recording() {
        let mut c = MacroCapture::new(Instant::now());
        assert_eq!(c.key(LINUX, ESC, true, Instant::now()), CaptureOutcome::Cancel);
        assert!(c.is_empty());
    }

    #[test]
    fn bare_esc_stops_a_recording_without_being_recorded() {
        let (mut c, at) = record(LINUX, &typed_abc());
        assert_eq!(c.key(LINUX, ESC, true, at), CaptureOutcome::Continue);
        assert_eq!(c.state(), RecordState::Stopped);
        // Nothing more is recorded once stopped, not even Esc's release.
        c.key(LINUX, ESC, false, at);
        c.key(LINUX, KEY_A, true, at);
        assert_eq!(c.len(), 6);
    }

    #[test]
    fn esc_within_a_chord_is_recorded() {
        let (c, _) = record(LINUX, &[(CTRL, true), (ESC, true), (ESC, false), (CTRL, false)]);
        assert_eq!(c.state(), RecordState::Recording);
        let codes: Vec<_> = c.finish("m".into()).steps.into_iter().map(|s| s.code).collect();
        assert_eq!(codes, ["ControlLeft", "Escape", "Escape", "ControlLeft"]);
    }

    #[test]
    fn recording_stops_at_the_time_limit() {
        let start = Instant::now();
        let mut c = MacroCapture::new(start);
        c.key(LINUX, KEY_A, true, start + ms(10));
        assert!(!c.tick(start + Duration::from_secs(299)));
        assert!(c.tick(start + MACRO_MAX_DURATION));
        assert_eq!(c.state(), RecordState::LimitReached);
        assert!(!c.tick(start + MACRO_MAX_DURATION), "reported once");
        c.key(LINUX, KEY_A, false, start + MACRO_MAX_DURATION);
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn recording_stops_at_the_event_limit() {
        let start = Instant::now();
        let mut c = MacroCapture::new(start);
        for i in 0..MACRO_MAX_EVENTS / 2 {
            assert_eq!(c.state(), RecordState::Recording, "event {i}");
            c.key(LINUX, KEY_A, true, start);
            c.key(LINUX, KEY_A, false, start);
        }
        assert_eq!(c.len(), MACRO_MAX_EVENTS);
        assert_eq!(c.state(), RecordState::LimitReached);
    }
}
