//! The app's name and macOS bundle ID live in `[package.metadata.app]` in Cargo.toml; these tests
//! check the values and that the files that repeat the name agree with them.

use pikvm_desktop_viewer::{APP_NAME, MACOS_BUNDLE_ID};
use std::path::PathBuf;

fn repo_file(rel: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn app_name_is_store_safe() {
    assert!(!APP_NAME.is_empty());
    assert!(APP_NAME.chars().count() <= 30, "{APP_NAME:?} is longer than 30 characters");
    for c in APP_NAME.chars() {
        assert!(!"<>&\"'$`\\".contains(c) && !c.is_control(), "{APP_NAME:?} contains {c:?}");
    }
}

#[test]
fn bundle_id_is_valid() {
    assert!(!MACOS_BUNDLE_ID.is_empty());
    assert!(!MACOS_BUNDLE_ID.contains('_'));
    assert!(
        MACOS_BUNDLE_ID.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'),
        "{MACOS_BUNDLE_ID:?} has a character a bundle ID does not allow"
    );
}

#[test]
fn linux_desktop_file_uses_the_app_name() {
    let desktop = repo_file("data/io.github.cdlla.pikvm_desktop_viewer.desktop");
    let name = desktop.lines().find(|l| l.starts_with("Name=")).expect("a Name= line");
    assert_eq!(name, format!("Name={APP_NAME}"));
}

#[test]
fn metainfo_uses_the_app_name() {
    let metainfo = repo_file("data/io.github.cdlla.pikvm_desktop_viewer.metainfo.xml");
    assert!(metainfo.contains(&format!("<name>{APP_NAME}</name>")));
}

#[test]
fn macos_packaging_has_no_literal_name() {
    let plist = repo_file("packaging/macos/Info.plist.in");
    let script = repo_file("packaging/macos/make-app.sh");
    for (file, text) in [("Info.plist.in", &plist), ("make-app.sh", &script)] {
        assert!(!text.contains(APP_NAME), "{file} has the literal app name");
        assert!(!text.contains(MACOS_BUNDLE_ID), "{file} has the literal bundle ID");
    }
    assert!(plist.contains("@APP_NAME@") && plist.contains("@BUNDLE_ID@"));
}

/// The first element after the line holding `<key>NAME</key>`, as the text of that element's line.
fn value_after<'a>(text: &'a str, key: &str) -> &'a str {
    let marker = format!("<key>{key}</key>");
    let mut lines = text.lines();
    lines.find(|l| l.trim() == marker).unwrap_or_else(|| panic!("no {marker}"));
    lines.next().unwrap_or_else(|| panic!("nothing after {marker}")).trim()
}

#[test]
fn info_plist_template_has_store_keys() {
    let plist = repo_file("packaging/macos/Info.plist.in");
    for (key, value) in [
        ("LSApplicationCategoryType", "<string>public.app-category.utilities</string>"),
        ("ITSAppUsesNonExemptEncryption", "<false/>"),
        ("LSMinimumSystemVersion", "<string>@MIN_MACOS@</string>"),
        ("CFBundleVersion", "<string>@BUILD@</string>"),
        ("CFBundleIconFile", "<string>AppIcon</string>"),
    ] {
        assert_eq!(value_after(&plist, key), value, "{key}");
    }
    assert!(value_after(&plist, "NSLocalNetworkUsageDescription").starts_with("<string>@APP_NAME@ connects"));
    // The bundled applemedia plugin references the camera API, so App Store processing wants a purpose string. The
    // app never uses the camera.
    assert!(value_after(&plist, "NSCameraUsageDescription").starts_with("<string>@APP_NAME@ doesn't use the camera."));
}
