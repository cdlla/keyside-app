//! Editing the profile's saved shortcuts and macros.

use kvmd_client::hid::combo::{SavedShortcut, combo_label};

use super::capture::MacroCapture;
use crate::profiles::Profile;

/// Adds a recorded macro; a blank name falls back to "Macro <n>".
pub fn add_macro(profile: &mut Profile, name: &str, capture: MacroCapture) {
    let name = name.trim();
    let name = if name.is_empty() { default_macro_name(profile) } else { name.to_owned() };
    profile.macros.push(capture.finish(name));
}

pub(super) fn default_macro_name(profile: &Profile) -> String {
    format!("Macro {}", profile.macros.len() + 1)
}

/// Adds a saved shortcut for `codes`; a blank name falls back to the combination's label.
pub fn add_shortcut(profile: &mut Profile, name: &str, codes: &[&str]) {
    let name = name.trim();
    let name = if name.is_empty() { combo_label(codes) } else { name.to_owned() };
    profile.shortcuts.push(SavedShortcut { name, keys: codes.iter().map(|c| (*c).to_owned()).collect() });
}

/// Which saved list a Manage… row belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavedKind {
    Shortcut,
    Macro,
}

/// The name of the saved entry at `index`, if it is still named `expected`. A Manage… row names the entry it was
/// built for, so a row left over from before an edit can't act on whatever entry has since moved to its index.
fn saved_name_mut<'a>(
    profile: &'a mut Profile,
    kind: SavedKind,
    index: usize,
    expected: &str,
) -> Option<&'a mut String> {
    let name = match kind {
        SavedKind::Shortcut => profile.shortcuts.get_mut(index).map(|s| &mut s.name),
        SavedKind::Macro => profile.macros.get_mut(index).map(|m| &mut m.name),
    }?;
    (*name == expected).then_some(name)
}

/// Renames the saved entry at `index`, named `expected`, to `name`. A blank name, a missing entry or one with a
/// different name changes nothing.
pub fn rename_saved(profile: &mut Profile, kind: SavedKind, index: usize, expected: &str, name: &str) {
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    if let Some(slot) = saved_name_mut(profile, kind, index, expected) {
        name.clone_into(slot);
    }
}

/// Deletes the saved entry at `index` if it is named `expected`.
pub fn delete_saved(profile: &mut Profile, kind: SavedKind, index: usize, expected: &str) {
    if saved_name_mut(profile, kind, index, expected).is_none() {
        return;
    }
    match kind {
        SavedKind::Shortcut => drop(profile.shortcuts.remove(index)),
        SavedKind::Macro => drop(profile.macros.remove(index)),
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;

    #[test]
    fn rename_and_delete_saved_entries() {
        let mut p = profile();
        add_shortcut(&mut p, "One", &["KeyA"]);
        add_shortcut(&mut p, "Two", &["KeyB"]);
        p.macros = vec![saved("M", &[("KeyA", true)])];
        rename_saved(&mut p, SavedKind::Shortcut, 1, "Two", "  Second ");
        rename_saved(&mut p, SavedKind::Shortcut, 0, "One", "   ");
        rename_saved(&mut p, SavedKind::Macro, 0, "M", "Mac");
        rename_saved(&mut p, SavedKind::Macro, 5, "M", "nope");
        assert_eq!(p.shortcuts.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["One", "Second"]);
        assert_eq!(p.macros[0].name, "Mac");
        delete_saved(&mut p, SavedKind::Shortcut, 0, "One");
        delete_saved(&mut p, SavedKind::Macro, 3, "Mac");
        assert_eq!(p.shortcuts.len(), 1);
        assert_eq!(p.shortcuts[0].name, "Second");
        assert_eq!(p.macros.len(), 1);
        delete_saved(&mut p, SavedKind::Macro, 0, "Mac");
        assert!(p.macros.is_empty());
    }

    #[test]
    fn a_stale_row_never_acts_on_another_entry() {
        let mut p = profile();
        add_shortcut(&mut p, "One", &["KeyA"]);
        add_shortcut(&mut p, "Two", &["KeyB"]);
        add_shortcut(&mut p, "Three", &["KeyC"]);
        // The rows were built for One (0), Two (1) and Three (2); One is deleted, and Three moves to index 1.
        delete_saved(&mut p, SavedKind::Shortcut, 0, "One");
        // Rows still holding the old indices: Two's row (index 1) now points at Three, Three's (2) at nothing.
        delete_saved(&mut p, SavedKind::Shortcut, 1, "Two");
        rename_saved(&mut p, SavedKind::Shortcut, 1, "Two", "x");
        delete_saved(&mut p, SavedKind::Shortcut, 2, "Three");
        rename_saved(&mut p, SavedKind::Shortcut, 2, "Three", "x");
        assert_eq!(p.shortcuts.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Two", "Three"]);
        // A refilled row (Three, now index 1) acts as expected.
        delete_saved(&mut p, SavedKind::Shortcut, 1, "Three");
        assert_eq!(p.shortcuts.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Two"]);
    }
}
