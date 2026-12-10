//! Environment variables, with the names from before the app was renamed to Keyside.
//!
//! The project was called pikvm-viewer, then pikvm-desktop-viewer, and its variables began with those names. The old
//! names are still read when the current one is unset, so existing setups keep working; drop them a release after the
//! rename.

use std::ffi::OsString;

use tracing::debug;

/// Prefix of the variables.
const PREFIX: &str = "KEYSIDE_";
/// The prefixes before the rename, newest first.
const LEGACY_PREFIXES: [&str; 2] = ["PIKVM_DESKTOP_VIEWER_", "PIKVM_VIEWER_"];

/// Reads `KEYSIDE_{suffix}`, or when it is unset, the same variable under its earlier names, newest first.
pub fn var_os(suffix: &str) -> Option<OsString> {
    let (value, name) = pick(suffix, |name| std::env::var_os(name))?;
    if !name.starts_with(PREFIX) {
        debug!("{name} is set and {PREFIX}{suffix} is not; using {name} (an old name)");
    }
    Some(value)
}

/// Like [`var_os`], as a `String`; a value that isn't valid Unicode counts as unset.
pub fn var(suffix: &str) -> Option<String> {
    var_os(suffix).and_then(|v| v.into_string().ok())
}

/// The value of the first variable that `read` finds, and that variable's name.
fn pick<T>(suffix: &str, read: impl Fn(&str) -> Option<T>) -> Option<(T, String)> {
    std::iter::once(PREFIX).chain(LEGACY_PREFIXES).find_map(|prefix| {
        let name = format!("{prefix}{suffix}");
        read(&name).map(|value| (value, name))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `pick` over a made-up environment.
    fn pick_from<'a>(set: &[(&str, &'a str)]) -> Option<(&'a str, String)> {
        pick("X", |name| set.iter().find(|(n, _)| *n == name).map(|(_, v)| *v))
    }

    const NOW: (&str, &str) = ("KEYSIDE_X", "now");
    const NEWER: (&str, &str) = ("PIKVM_DESKTOP_VIEWER_X", "newer");
    const OLDER: (&str, &str) = ("PIKVM_VIEWER_X", "older");

    #[test]
    fn current_wins_over_the_earlier_names() {
        assert_eq!(pick_from(&[OLDER, NEWER, NOW]), Some(("now", "KEYSIDE_X".into())));
    }

    #[test]
    fn newest_earlier_name_wins_when_current_is_unset() {
        assert_eq!(pick_from(&[OLDER, NEWER]), Some(("newer", "PIKVM_DESKTOP_VIEWER_X".into())));
    }

    #[test]
    fn oldest_name_is_still_read() {
        assert_eq!(pick_from(&[OLDER]), Some(("older", "PIKVM_VIEWER_X".into())));
    }

    #[test]
    fn none_set() {
        assert_eq!(pick_from(&[]), None);
    }
}
