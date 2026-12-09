//! The environment that points GStreamer, GDK-Pixbuf, GIO and XDG at the copies inside a macOS `.app`.
//!
//! `main` applies it first, before GTK or GStreamer start, because they read these variables once at start-up.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
use anyhow::Context;

/// What `make-app.sh` writes in place of the bundle's `Contents` path in the `loaders.cache` template.
pub const LOADERS_PLACEHOLDER: &str = "@BUNDLE_CONTENTS@";
/// Set by macOS for sandboxed processes.
const SANDBOX_ENV: &str = "APP_SANDBOX_CONTAINER_ID";
/// The variable naming the per-user `loaders.cache`; set only when that file was written.
const PIXBUF_MODULE_FILE: &str = "GDK_PIXBUF_MODULE_FILE";

/// One environment change, in the order applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvChange {
    Set { name: &'static str, value: PathBuf },
    Unset(&'static str),
}

/// A macOS `.app` this process runs from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacBundle {
    contents: PathBuf,
}

impl MacBundle {
    /// `Some` when `exe` is `<…>.app/Contents/MacOS/<name>` (the `.app` suffix compared ignoring ASCII case).
    /// Path components only; no file system access.
    pub fn from_exe(exe: &Path) -> Option<MacBundle> {
        exe.file_name()?;
        let macos = exe.parent()?;
        let contents = macos.parent()?;
        let app = contents.parent()?;
        let is_app = app.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app"));
        (macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" && is_app)
            .then(|| MacBundle { contents: contents.to_path_buf() })
    }

    pub fn contents(&self) -> &Path {
        &self.contents
    }

    /// The template that `make-app.sh` writes, with `@BUNDLE_CONTENTS@` placeholders.
    pub fn loaders_template(&self) -> PathBuf {
        self.contents.join("Resources/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache")
    }

    /// The environment for a bundle whose per-user cache folder is `cache`.
    pub fn env(&self, cache: &Path) -> Vec<EnvChange> {
        let c = &self.contents;
        let set = |name, value: PathBuf| EnvChange::Set { name, value };
        vec![
            set("GST_PLUGIN_SYSTEM_PATH_1_0", c.join("PlugIns/gstreamer")),
            // Unset rather than pointed at the bundle, so only the bundled plugins load.
            EnvChange::Unset("GST_PLUGIN_PATH_1_0"),
            EnvChange::Unset("GST_PLUGIN_PATH"),
            set("GST_PLUGIN_SCANNER_1_0", c.join("MacOS/gst-plugin-scanner")),
            set("GST_REGISTRY_1_0", cache.join("gst-registry.bin")),
            set("XDG_DATA_DIRS", c.join("Resources/share")),
            // An empty bundled folder: the bundled GLib has Homebrew's module folder compiled in.
            set("GIO_MODULE_DIR", c.join("Resources/lib/gio/modules")),
            EnvChange::Unset("GIO_EXTRA_MODULES"),
            set(PIXBUF_MODULE_FILE, cache.join("loaders.cache")),
        ]
    }
}

/// `<home>/Library/Caches/<bundle_id>` (inside the container when sandboxed, because HOME points there).
pub fn cache_dir(home: &Path, bundle_id: &str) -> PathBuf {
    home.join("Library/Caches").join(bundle_id)
}

/// `template` with every `@BUNDLE_CONTENTS@` replaced by `contents`.
pub fn loaders_cache(template: &str, contents: &Path) -> String {
    template.replace(LOADERS_PLACEHOLDER, &contents.to_string_lossy())
}

/// Whether this process runs in the App Sandbox: `APP_SANDBOX_CONTAINER_ID` (set by macOS for sandboxed processes)
/// is present and not empty, or, should that variable ever be missing, `home` is this app's container
/// (`…/Library/Containers/<bundle_id>/Data`), which is where macOS points HOME in the sandbox.
pub fn sandboxed(container_id: Option<&OsStr>, home: Option<&OsStr>, bundle_id: &str) -> bool {
    if container_id.is_some_and(|id| !id.is_empty()) {
        return true;
    }
    let container = Path::new("Library/Containers").join(bundle_id).join("Data");
    !bundle_id.is_empty() && home.is_some_and(|h| Path::new(h).ends_with(&container))
}

pub fn is_sandboxed() -> bool {
    sandboxed(std::env::var_os(SANDBOX_ENV).as_deref(), std::env::var_os("HOME").as_deref(), crate::MACOS_BUNDLE_ID)
}

/// Applies `env` when running from a bundle; returns the `Contents` folder if it did.
///
/// The per-user `loaders.cache` is written first; `GDK_PIXBUF_MODULE_FILE` is set only if that worked. Every other
/// change is applied either way, and the first error is returned afterwards.
///
/// # Safety
/// Calls `std::env::set_var`/`remove_var`: no other thread may exist. Call it first in `main`.
#[cfg(target_os = "macos")]
pub unsafe fn apply_at_start() -> anyhow::Result<Option<PathBuf>> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let Some(bundle) = MacBundle::from_exe(&exe) else {
        return Ok(None);
    };
    // From HOME, never from GLib, which must not start before the environment is set.
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    let cache = cache_dir(&home, crate::MACOS_BUNDLE_ID);
    let written = write_loaders_cache(&bundle, &cache);
    for change in bundle.env(&cache) {
        match change {
            EnvChange::Set { name, .. } if name == PIXBUF_MODULE_FILE && written.is_err() => {}
            // SAFETY: the caller guarantees no other thread exists.
            EnvChange::Set { name, value } => unsafe { std::env::set_var(name, value) },
            // SAFETY: as above.
            EnvChange::Unset(name) => unsafe { std::env::remove_var(name) },
        }
    }
    written?;
    Ok(Some(bundle.contents().to_path_buf()))
}

/// Writes `<cache>/loaders.cache` from the bundle's template, through a temporary file and a rename.
#[cfg(target_os = "macos")]
fn write_loaders_cache(bundle: &MacBundle, cache: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(cache).with_context(|| format!("creating {}", cache.display()))?;
    let template_path = bundle.loaders_template();
    let template =
        std::fs::read_to_string(&template_path).with_context(|| format!("reading {}", template_path.display()))?;
    let tmp = cache.join(format!("loaders.cache.tmp-{}", std::process::id()));
    let dest = cache.join("loaders.cache");
    std::fs::write(&tmp, loaders_cache(&template, bundle.contents()))
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, &dest).with_context(|| format!("renaming {} to {}", tmp.display(), dest.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: &str = "/Applications/PiKVM Desktop Viewer.app/Contents";
    const CACHE: &str = "/Users/u/Library/Caches/io.github.cdlla.pikvm-desktop-viewer";

    fn bundle() -> MacBundle {
        MacBundle::from_exe(&Path::new(C).join("MacOS/pikvm-desktop-viewer")).expect("a bundle")
    }

    fn set(name: &'static str, value: &str) -> EnvChange {
        EnvChange::Set { name, value: PathBuf::from(value) }
    }

    #[test]
    fn from_exe_finds_the_contents_folder() {
        assert_eq!(bundle().contents(), Path::new(C));
    }

    #[test]
    fn from_exe_ignores_a_cargo_build() {
        assert_eq!(MacBundle::from_exe(Path::new("/w/target/release/pikvm-desktop-viewer")), None);
    }

    #[test]
    fn from_exe_needs_an_app_folder() {
        assert_eq!(MacBundle::from_exe(Path::new("/w/Thing/Contents/MacOS/x")), None);
    }

    #[test]
    fn from_exe_needs_contents_and_macos() {
        assert_eq!(MacBundle::from_exe(Path::new("/w/X.app/MacOS/x")), None);
        assert_eq!(MacBundle::from_exe(Path::new("/w/X.app/Contents/Resources/x")), None);
    }

    #[test]
    fn from_exe_matches_the_app_suffix_ignoring_case() {
        let b = MacBundle::from_exe(Path::new("/w/X.APP/Contents/MacOS/x")).expect("a bundle");
        assert_eq!(b.contents(), Path::new("/w/X.APP/Contents"));
    }

    #[test]
    fn env_lists_every_change_in_order() {
        let expected = vec![
            set("GST_PLUGIN_SYSTEM_PATH_1_0", &format!("{C}/PlugIns/gstreamer")),
            EnvChange::Unset("GST_PLUGIN_PATH_1_0"),
            EnvChange::Unset("GST_PLUGIN_PATH"),
            set("GST_PLUGIN_SCANNER_1_0", &format!("{C}/MacOS/gst-plugin-scanner")),
            set("GST_REGISTRY_1_0", &format!("{CACHE}/gst-registry.bin")),
            set("XDG_DATA_DIRS", &format!("{C}/Resources/share")),
            set("GIO_MODULE_DIR", &format!("{C}/Resources/lib/gio/modules")),
            EnvChange::Unset("GIO_EXTRA_MODULES"),
            set("GDK_PIXBUF_MODULE_FILE", &format!("{CACHE}/loaders.cache")),
        ];
        assert_eq!(bundle().env(Path::new(CACHE)), expected);
    }

    #[test]
    fn env_keeps_paths_with_spaces() {
        let under_c: Vec<PathBuf> = bundle()
            .env(Path::new(CACHE))
            .into_iter()
            .filter_map(|c| match c {
                EnvChange::Set { value, .. } if !value.starts_with(CACHE) => Some(value),
                _ => None,
            })
            .collect();
        assert_eq!(under_c.len(), 4);
        for v in under_c {
            assert!(v.to_str().expect("UTF-8").starts_with(C), "{} does not start with {C}", v.display());
        }
    }

    #[test]
    fn cache_dir_is_under_library_caches() {
        assert_eq!(cache_dir(Path::new("/Users/u"), "a.b"), Path::new("/Users/u/Library/Caches/a.b"));
    }

    #[test]
    fn cache_dir_follows_a_sandbox_home() {
        assert_eq!(
            cache_dir(Path::new("/Users/u/Library/Containers/a.b/Data"), "a.b"),
            Path::new("/Users/u/Library/Containers/a.b/Data/Library/Caches/a.b")
        );
    }

    #[test]
    fn loaders_cache_replaces_every_placeholder() {
        let template = "\"@BUNDLE_CONTENTS@/PlugIns/gdk-pixbuf/loaders/libpixbufloader-png.so\"\n\
                        \"png\" 5 \"gdk-pixbuf\" \"PNG\" \"LGPL\"\n\n\
                        \"@BUNDLE_CONTENTS@/PlugIns/gdk-pixbuf/loaders/libpixbufloader-svg.so\"\n\
                        \"svg\" 6 \"gdk-pixbuf\" \"Scalable Vector Graphics\" \"LGPL\"\n";
        let out = loaders_cache(template, Path::new(C));
        for loader in ["libpixbufloader-png.so", "libpixbufloader-svg.so"] {
            let path = format!("\"{C}/PlugIns/gdk-pixbuf/loaders/{loader}\"");
            assert!(out.contains(&path), "{path} missing from:\n{out}");
        }
        assert!(!out.contains(LOADERS_PLACEHOLDER), "placeholder left in:\n{out}");
    }

    #[test]
    fn loaders_cache_without_placeholders_is_unchanged() {
        let template = "# GdkPixbuf Image Loader Modules file\n\"/x/loader.so\"\n";
        assert_eq!(loaders_cache(template, Path::new(C)), template);
    }

    const ID: &str = "a.b";

    fn home(path: &str) -> Option<&OsStr> {
        Some(OsStr::new(path))
    }

    #[test]
    fn sandboxed_needs_a_non_empty_container_id() {
        assert!(!sandboxed(None, home("/Users/u"), ID));
        assert!(!sandboxed(Some(OsStr::new("")), home("/Users/u"), ID));
        assert!(sandboxed(Some(OsStr::new("io.github.cdlla.pikvm-desktop-viewer")), home("/Users/u"), ID));
    }

    #[test]
    fn sandboxed_when_home_is_this_apps_container_without_the_variable() {
        assert!(sandboxed(None, home("/Users/u/Library/Containers/a.b/Data"), ID));
        assert!(sandboxed(Some(OsStr::new("")), home("/Users/u/Library/Containers/a.b/Data/"), ID));
    }

    #[test]
    fn not_sandboxed_when_home_is_not_this_apps_container() {
        assert!(!sandboxed(None, None, ID));
        assert!(!sandboxed(None, home(""), ID));
        assert!(!sandboxed(None, home("/Users/u"), ID));
        assert!(!sandboxed(None, home("/Users/u/Library/Containers/other.app/Data"), ID));
        assert!(!sandboxed(None, home("/Users/u/Library/Containers/a.b"), ID));
        assert!(!sandboxed(None, home("/Users/u/Library/Containers/a.b/Data/sub"), ID));
        assert!(!sandboxed(None, home("/Users/u/Library/Containers/xa.b/Data"), ID));
        assert!(!sandboxed(None, home("/Users/u/Library/Containers/Data"), ""));
    }
}
