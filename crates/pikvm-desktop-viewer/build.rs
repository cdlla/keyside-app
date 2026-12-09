use std::path::PathBuf;
use std::process::Command;

fn main() {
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
