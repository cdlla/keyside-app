//! Playing a saved macro.

use std::collections::VecDeque;
use std::time::Duration;

use kvmd_client::hid::combo::{MACRO_MAX_EVENTS, SavedMacro};
use kvmd_client::hid::event::InputEvent;

/// The playback schedule of `saved`, or `None` if it can't be played: it is empty, names an unknown key, or holds
/// more events than a recording may.
pub fn playable_schedule(saved: &SavedMacro) -> Option<Vec<(Duration, InputEvent)>> {
    if saved.steps.len() > MACRO_MAX_EVENTS {
        return None;
    }
    saved.schedule()
}

/// Plays a macro schedule one step at a time, remembering which keys it holds so a stop can release them.
pub struct MacroPlayer {
    steps: VecDeque<(Duration, InputEvent)>,
    held: Vec<&'static str>,
}

impl MacroPlayer {
    pub fn new(schedule: Vec<(Duration, InputEvent)>) -> Self {
        MacroPlayer { steps: schedule.into(), held: Vec::new() }
    }

    /// The wait before the next step, or `None` when playback is over.
    pub fn next_delay(&self) -> Option<Duration> {
        self.steps.front().map(|(d, _)| *d)
    }

    /// Ends playback: the releases for keys pressed by played steps and not yet released, latest first.
    pub fn stop(&mut self) -> Vec<InputEvent> {
        self.steps.clear();
        self.held.drain(..).rev().map(|code| InputEvent::Key { code, pressed: false }).collect()
    }
}

impl Iterator for MacroPlayer {
    type Item = (Duration, InputEvent);

    /// The next step, counted as played: its wait and the event to send.
    fn next(&mut self) -> Option<Self::Item> {
        let step = self.steps.pop_front()?;
        if let InputEvent::Key { code, pressed } = step.1 {
            if pressed {
                if !self.held.contains(&code) {
                    self.held.push(code);
                }
            } else {
                self.held.retain(|c| *c != code);
            }
        }
        Some(step)
    }
}

/// The macro playing in a viewer: at most one at a time.
#[derive(Default)]
pub struct Playback {
    /// The player and the saved entry it plays, whole, to recognise it after a profile edit.
    playing: Option<(MacroPlayer, SavedMacro)>,
}

impl Playback {
    /// Starts playing `saved`'s schedule. Returns the releases of the macro it replaces, to be sent before
    /// anything of the new one.
    pub fn start(&mut self, saved: &SavedMacro, schedule: Vec<(Duration, InputEvent)>) -> Vec<InputEvent> {
        let released = self.stop().unwrap_or_default();
        self.playing = Some((MacroPlayer::new(schedule), saved.clone()));
        released
    }

    /// Stops playback: the releases of the keys it held, or `None` if nothing was playing.
    pub fn stop(&mut self) -> Option<Vec<InputEvent>> {
        self.playing.take().map(|(mut player, _)| player.stop())
    }

    /// Stops playback if the playing macro is no longer among `macros` as it was started (an edit deleted or renamed
    /// it): its releases, or `None` if nothing stopped.
    pub fn stop_if_removed(&mut self, macros: &[SavedMacro]) -> Option<Vec<InputEvent>> {
        match &self.playing {
            Some((_, saved)) if !macros.contains(saved) => self.stop(),
            _ => None,
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playing.is_some()
    }

    /// The wait before the next step; `None` when nothing plays or the macro has no steps left.
    pub fn next_delay(&self) -> Option<Duration> {
        self.playing.as_ref().and_then(|(p, _)| p.next_delay())
    }

    /// The next event to send.
    pub fn next_event(&mut self) -> Option<InputEvent> {
        self.playing.as_mut().and_then(|(p, _)| p.next()).map(|(_, ev)| ev)
    }
}

#[cfg(test)]
mod tests {
    use super::super::saved::{SavedKind, delete_saved, rename_saved};
    use super::super::test_support::*;
    use super::*;

    #[test]
    fn player_yields_schedule_in_order() {
        let s = sched(&[("KeyA", true), ("KeyA", false), ("KeyB", true), ("KeyB", false)]);
        let mut player = MacroPlayer::new(s.clone());
        assert_eq!(player.next_delay(), Some(Duration::from_millis(30)));
        let played: Vec<_> = player.by_ref().collect();
        assert_eq!(played, s);
        assert_eq!(player.next_delay(), None);
    }

    #[test]
    fn stopping_playback_releases_held_keys() {
        let s = sched(&[("ControlLeft", true), ("AltLeft", true), ("AltLeft", false), ("ControlLeft", false)]);
        let mut player = MacroPlayer::new(s);
        player.next();
        player.next();
        assert_eq!(player.stop(), vec![key("AltLeft", false), key("ControlLeft", false)]);
        assert_eq!(player.next(), None);
        assert_eq!(player.stop(), vec![]);
    }

    #[test]
    fn stopping_after_completion_releases_nothing() {
        let s = sched(&[("ControlLeft", true), ("AltLeft", true), ("AltLeft", false), ("ControlLeft", false)]);
        let mut player = MacroPlayer::new(s);
        assert_eq!(player.by_ref().count(), 4);
        assert_eq!(player.stop(), vec![]);
    }

    #[test]
    fn starting_a_second_macro_stops_the_first_releases_first() {
        let first = saved("first", &[("ControlLeft", true), ("KeyC", true), ("KeyC", false), ("ControlLeft", false)]);
        let second = saved("second", &[("KeyB", true), ("KeyB", false)]);
        let mut playback = Playback::default();
        assert!(!playback.is_playing());
        assert!(playback.start(&first, first.schedule().unwrap()).is_empty());
        assert_eq!(playback.next_event(), Some(key("ControlLeft", true)));
        assert_eq!(playback.next_event(), Some(key("KeyC", true)));
        // What `Viewer::play_macro` sends, in order: the first macro's releases, then the second's steps.
        let mut sent = playback.start(&second, second.schedule().unwrap());
        while playback.next_delay().is_some() {
            sent.extend(playback.next_event());
        }
        assert_eq!(sent, vec![key("KeyC", false), key("ControlLeft", false), key("KeyB", true), key("KeyB", false)]);
        assert_eq!(playback.stop(), Some(vec![]));
        assert_eq!(playback.stop(), None);
    }

    #[test]
    fn stopping_mid_play_releases_every_held_key() {
        let m = saved("m", &[("ShiftLeft", true), ("KeyA", true), ("ControlLeft", true), ("KeyA", false)]);
        let mut playback = Playback::default();
        playback.start(&m, m.schedule().unwrap());
        for _ in 0..4 {
            playback.next_event();
        }
        assert_eq!(playback.stop(), Some(vec![key("ControlLeft", false), key("ShiftLeft", false)]));
        assert!(!playback.is_playing());
        assert_eq!(playback.next_event(), None);
    }

    #[test]
    fn deleting_the_playing_macro_stops_it() {
        let a = saved("a", &[("KeyA", true), ("KeyA", false)]);
        let b = saved("b", &[("KeyB", true), ("KeyB", false)]);
        let mut p = profile();
        p.macros = vec![a.clone(), b.clone()];
        let mut playback = Playback::default();
        playback.start(&b, b.schedule().unwrap());
        playback.next_event();
        rename_saved(&mut p, SavedKind::Macro, 0, "a", "other");
        assert_eq!(playback.stop_if_removed(&p.macros), None, "another macro's rename keeps it playing");
        delete_saved(&mut p, SavedKind::Macro, 0, "other");
        assert_eq!(playback.stop_if_removed(&p.macros), None, "another macro's deletion keeps it playing");
        delete_saved(&mut p, SavedKind::Macro, 0, "b");
        assert_eq!(playback.stop_if_removed(&p.macros), Some(vec![key("KeyB", false)]));
        assert!(!playback.is_playing());
    }

    #[test]
    fn renaming_the_playing_macro_stops_it() {
        let a = saved("a", &[("KeyA", true), ("KeyA", false)]);
        let twin = saved("twin", &[("KeyA", true), ("KeyA", false)]);
        let mut p = profile();
        p.macros = vec![a.clone(), twin];
        let mut playback = Playback::default();
        playback.start(&a, a.schedule().unwrap());
        playback.next_event();
        rename_saved(&mut p, SavedKind::Macro, 0, "a", "renamed");
        // A different entry with the same steps doesn't count as the playing one.
        assert_eq!(playback.stop_if_removed(&p.macros), Some(vec![key("KeyA", false)]));
        assert!(!playback.is_playing());
    }
}
