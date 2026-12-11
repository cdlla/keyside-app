//! The app's own icons, compiled into a GResource by `build.rs` from `resources/`. They are used on every
//! platform, so the bar looks the same everywhere and never depends on the icon theme (Homebrew GTK on macOS
//! has no Adwaita icons at all).

use gtk::gdk;
use gtk::gio;

/// GtkApplication's default resource base path for the app ID.
pub const RESOURCE_PREFIX: &str = "/io/github/cdlla/keyside";

pub const SYSTEM: &str = "pikvm-system-symbolic";
pub const KEYS: &str = "pikvm-keys-symbolic";
pub const TEXT: &str = "pikvm-text-symbolic";
pub const POWER: &str = "pikvm-power-symbolic";
pub const DRIVE: &str = "pikvm-drive-symbolic";
pub const GPIO: &str = "pikvm-gpio-symbolic";
pub const FULLSCREEN: &str = "pikvm-fullscreen-symbolic";
pub const RESTORE: &str = "pikvm-restore-symbolic";
pub const STOP: &str = "pikvm-stop-symbolic";
pub const PIN: &str = "pikvm-pin-symbolic";
pub const DISCONNECT: &str = "pikvm-disconnect-symbolic";
pub const TRASH: &str = "pikvm-trash-symbolic";
pub const DISPLAY: &str = "pikvm-display-symbolic";
pub const SPEAKER: &str = "pikvm-speaker-symbolic";
pub const SPEAKER_MUTED: &str = "pikvm-speaker-muted-symbolic";
pub const MIC: &str = "pikvm-mic-symbolic";
pub const ADD: &str = "pikvm-add-symbolic";
pub const MORE: &str = "pikvm-more-symbolic";
pub const TOUCHPAD: &str = "pikvm-touchpad-symbolic";
pub const KEYBOARD: &str = "pikvm-keyboard-symbolic";
pub const KEYBOARD_HIDE: &str = "pikvm-keyboard-hide-symbolic";

/// Every icon above, for the tests.
pub const ALL: [&str; 21] = [
    SYSTEM,
    KEYS,
    TEXT,
    POWER,
    DRIVE,
    GPIO,
    FULLSCREEN,
    RESTORE,
    STOP,
    PIN,
    DISCONNECT,
    TRASH,
    DISPLAY,
    SPEAKER,
    SPEAKER_MUTED,
    MIC,
    ADD,
    MORE,
    TOUCHPAD,
    KEYBOARD,
    KEYBOARD_HIDE,
];

/// The app icon's name (the app ID), bundled under `icons/scalable/apps`.
pub(crate) const APP_ICON: &str = "io.github.cdlla.keyside";

/// Registers the compiled GResource. Idempotent; call before building the application.
pub fn register() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| gio::resources_register_include!("keyside.gresource").expect("bundled resources"));
}

/// Adds the bundled icons to `display`'s icon theme.
pub fn install(display: &gdk::Display) {
    gtk::IconTheme::for_display(display).add_resource_path(&format!("{RESOURCE_PREFIX}/icons"));
}

/// For the `gtk_widgets` harness: installs the icons on the default display and checks that the icon theme
/// finds every one, and the app icon. Assumes GTK is initialised and `register` was called.
#[doc(hidden)]
pub fn check_bundled_icons_resolve() {
    let display = gdk::Display::default().expect("a default display");
    install(&display);
    let theme = gtk::IconTheme::for_display(&display);
    for name in ALL.into_iter().chain([APP_ICON]) {
        assert!(theme.has_icon(name), "icon theme lacks {name}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_resource(path: &str) -> bool {
        gio::resources_lookup_data(&format!("{RESOURCE_PREFIX}/{path}"), gio::ResourceLookupFlags::NONE).is_ok()
    }

    #[test]
    fn every_icon_is_in_the_resource() {
        register();
        for name in ALL {
            assert!(in_resource(&format!("icons/scalable/actions/{name}.svg")), "{name} missing");
        }
    }

    #[test]
    fn app_icon_is_in_the_resource() {
        register();
        assert!(in_resource(&format!("icons/scalable/apps/{APP_ICON}.svg")));
    }

    #[test]
    fn icons_are_plain_symbolic_svgs() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/resources/icons/scalable/actions");
        let files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(files.len(), ALL.len(), "{files:?}");
        for name in ALL {
            let text = std::fs::read_to_string(format!("{dir}/{name}.svg")).unwrap();
            assert!(text.contains(r#"viewBox="0 0 16 16""#), "{name}: not 16×16");
            for banned in ["stroke", "<text", "Gradient", "href"] {
                assert!(!text.contains(banned), "{name} contains {banned}");
            }
        }
    }

    #[test]
    fn all_lists_every_constant_once() {
        let distinct: std::collections::HashSet<_> = ALL.into_iter().collect();
        assert_eq!(distinct.len(), ALL.len());
        for name in ALL {
            assert!(name.starts_with("pikvm-") && name.ends_with("-symbolic"), "{name}");
        }
    }
}
