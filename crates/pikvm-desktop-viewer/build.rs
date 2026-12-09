use std::path::PathBuf;
use std::process::Command;

/// Reads the app's name and macOS bundle ID from `[package.metadata.app]` in Cargo.toml.
fn app_metadata() -> (String, String) {
    let text = std::fs::read_to_string("Cargo.toml").unwrap_or_else(|e| panic!("cannot read Cargo.toml: {e}"));
    let doc: toml::Table = text.parse().unwrap_or_else(|e| panic!("Cargo.toml is not valid TOML: {e}"));
    let field = |key: &str| -> String {
        doc.get("package")
            .and_then(|v| v.get("metadata"))
            .and_then(|v| v.get("app"))
            .and_then(|v| v.get(key))
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("Cargo.toml needs a string [package.metadata.app] {key}"))
            .to_string()
    };
    let name = field("name");
    let chars = name.chars().count();
    assert!((1..=30).contains(&chars), "[package.metadata.app] name must be 1-30 characters, got {chars}: {name:?}");
    if let Some(c) = name.chars().find(|c| "<>&\"'$`\\".contains(*c) || c.is_control()) {
        panic!("[package.metadata.app] name {name:?} contains {c:?}, which is not allowed");
    }
    let id = field("macos-bundle-id");
    assert!(
        !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'),
        "[package.metadata.app] macos-bundle-id must be non-empty and use only A-Z a-z 0-9 . -, got {id:?}"
    );
    (name, id)
}

fn main() {
    println!("cargo:rerun-if-changed=Cargo.toml");
    let (name, bundle_id) = app_metadata();
    println!("cargo:rustc-env=PIKVM_APP_NAME={name}");
    println!("cargo:rustc-env=PIKVM_MACOS_BUNDLE_ID={bundle_id}");
    println!("cargo:rerun-if-changed=resources");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("pikvm-desktop-viewer.gresource");
    let status = Command::new("glib-compile-resources")
        .args(["--sourcedir", "resources", "--target"])
        .arg(&out)
        .arg("resources/resources.gresource.xml")
        .status()
        .unwrap_or_else(|e| panic!("glib-compile-resources (from GLib's development tools) is needed to build: {e}"));
    assert!(status.success(), "glib-compile-resources failed: {status}");
}
