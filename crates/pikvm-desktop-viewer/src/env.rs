//! Environment variables, with the names from before the rename to pikvm-desktop-viewer.
//!
//! The project was called pikvm-viewer, and its variables were `PIKVM_VIEWER_*`. For one release the old name is
//! still read when the new one is unset, so existing setups keep working; drop the fallback after that release.

use std::ffi::OsString;

use tracing::debug;

/// Prefix of the variables before the rename. Kept only for the fallback below.
const LEGACY_PREFIX: &str = "PIKVM_VIEWER_";
/// Prefix of the current variables.
const PREFIX: &str = "PIKVM_DESKTOP_VIEWER_";

/// Reads `PIKVM_DESKTOP_VIEWER_{suffix}`, or the old `PIKVM_VIEWER_{suffix}` when the new one is unset.
pub fn var_os(suffix: &str) -> Option<OsString> {
    let name = format!("{PREFIX}{suffix}");
    let legacy = format!("{LEGACY_PREFIX}{suffix}");
    let (value, used_legacy) = pick(std::env::var_os(&name), || std::env::var_os(&legacy));
    if used_legacy {
        debug!("{legacy} is set and {name} is not; using {legacy} (the old name, read for one release)");
    }
    value
}

/// Like [`var_os`], as a `String`; a value that isn't valid Unicode counts as unset.
pub fn var(suffix: &str) -> Option<String> {
    var_os(suffix).and_then(|v| v.into_string().ok())
}

/// The current value if set, otherwise the legacy one; the flag says whether the legacy one was used.
fn pick<T>(current: Option<T>, legacy: impl FnOnce() -> Option<T>) -> (Option<T>, bool) {
    match current {
        Some(v) => (Some(v), false),
        None => match legacy() {
            Some(v) => (Some(v), true),
            None => (None, false),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_wins_over_legacy() {
        assert_eq!(pick(Some("new"), || Some("old")), (Some("new"), false));
    }

    #[test]
    fn legacy_used_when_current_unset() {
        assert_eq!(pick(None, || Some("old")), (Some("old"), true));
    }

    #[test]
    fn neither_set() {
        assert_eq!(pick::<&str>(None, || None), (None, false));
    }

    #[test]
    fn legacy_not_read_when_current_set() {
        let (v, used) = pick(Some(1), || -> Option<i32> { panic!("legacy read") });
        assert_eq!((v, used), (Some(1), false));
    }
}
