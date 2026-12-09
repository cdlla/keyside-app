# macOS app bundle

`make-app.sh` builds a self-contained `<App Name>.app` from Homebrew's GTK 4, libadwaita and
GStreamer. The result runs on a Mac without Homebrew. The app name and the macOS bundle ID are set in
one place, `[package.metadata.app]` in `crates/pikvm-desktop-viewer/Cargo.toml`; below, `<App Name>`
stands for that name.

## Prerequisites

Apple silicon or Intel Mac with Xcode command-line tools, Rust, and these Homebrew packages:

```sh
brew install gtk4 libadwaita gstreamer libnice-gstreamer librsvg
```

The script never installs anything. If a tool or plugin is missing, it stops and names it (for
example `libgstnice.dylib`, which comes from `libnice-gstreamer`).

## Build

```sh
packaging/macos/make-app.sh
```

Output: `target/macos/<App Name>.app` (about 70 MB). It is under `target/`, so git ignores it.

What the script does, in order:

1. `cargo build --release -p pikvm-desktop-viewer`.
2. Creates the bundle folders in Apple's layout: code goes in `Contents/MacOS`,
   `Contents/Frameworks` and `Contents/PlugIns`, and `Contents/Resources` holds no code.
3. Copies the binary to `Contents/MacOS/pikvm-desktop-viewer`, the bundle's main executable.
4. Copies a fixed list of GStreamer plugins to `Contents/PlugIns/gstreamer/`, and
   `gst-plugin-scanner` to `Contents/MacOS/`:
   `coreelements app typefindfunctions videoparsersbad applemedia jpeg videoconvertscale opengl
   webrtc nice rtp rtpmanager srtp dtls sctp opus audioconvert audioresample volume autodetect
   osxaudio`. H.264 is decoded by `vtdec` (VideoToolbox, in
   `applemedia`). The script does not bundle FFmpeg (`avdec_h264`), because Homebrew builds it as
   GPL, or `openh264`.
5. Walks `otool -L` of every Mach-O file and copies each Homebrew library into
   `Contents/Frameworks/` once. It rewrites the references to `@rpath/<name>`, removes Homebrew
   rpaths, and adds an rpath to `Contents/Frameworks` that suits each file's depth.
6. Checks the licence of every copied file (see below).
7. Copies the GDK-Pixbuf loaders to `Contents/PlugIns/gdk-pixbuf/loaders/`, and
   writes a `loaders.cache` template to `Contents/Resources/lib/gdk-pixbuf-2.0/2.10.0/` in which
   the placeholder `@BUNDLE_CONTENTS@` stands for the bundle's `Contents` folder. Copies GLib's
   `gschemas.compiled`.
8. Builds `<App Name>.icns` from the app SVG (`rsvg-convert`, `iconutil`).
9. Writes `Info.plist` (bundle ID `io.github.cdlla.pikvm-desktop-viewer`, version from `Cargo.toml`,
   macOS 13.0 or later).
10. Writes `Resources/licenses/THIRD-PARTY.md` (formula, version, licence and homepage of each
    bundled library) and copies each formula's licence files. Runs
    `packaging/third-party-crates.sh` to write `Resources/licenses/rust-crates/` (the Rust crates
    linked into the binary, including MPL-2.0 `gst-plugin-gtk4`, with their licence texts).
11. Fails if any Mach-O file is under `Contents/Resources`, or if `otool` still shows a
    `/opt/homebrew` or `/usr/local` path, or an `@rpath` library that is not bundled, in any Mach-O
    file.
12. Signs the bundle ad hoc (`codesign --sign -`) and verifies the signature. Apple silicon will
    not run modified binaries without a signature. An ad-hoc signature carries no identity.

At start, before GTK or GStreamer initialise, the app itself
(`crates/pikvm-desktop-viewer/src/macos_bundle.rs`) sees that it runs from
`<…>.app/Contents/MacOS/` and points GStreamer, GDK-Pixbuf, GIO and XDG at the bundle:

- `GST_PLUGIN_SYSTEM_PATH_1_0` is `Contents/PlugIns/gstreamer`, and `GST_PLUGIN_PATH_1_0` and
  `GST_PLUGIN_PATH` are unset, so only the bundled plugins load. `GST_PLUGIN_SCANNER_1_0` is
  `Contents/MacOS/gst-plugin-scanner`.
- The GStreamer registry and the GDK-Pixbuf `loaders.cache` live in the per-user cache folder,
  `~/Library/Caches/<bundle ID>/` (inside the app's container when sandboxed). The app writes
  `loaders.cache` from the bundle's template, with the placeholder replaced by the bundle's
  `Contents` path, and points `GDK_PIXBUF_MODULE_FILE` at it.
- `XDG_DATA_DIRS` is `Contents/Resources/share`.

A build run straight from `target/` changes nothing. If a step fails, the app logs a warning and
starts anyway; some image formats may then fail to load.

## Licence policy

The app is MIT OR Apache-2.0, so the bundle must not contain GPL-only code.

- A GStreamer plugin is refused when `gst-inspect-1.0` reports a licence that names GPL but not
  LGPL.
- A library is refused when the licence that `brew info` gives for its formula names GPL but not
  LGPL, unless the SPDX expression offers a permissive choice (`A OR B`). The script holds an
  override table for formulae whose library is permissive while other parts are GPL: `xz`
  (liblzma, 0BSD) and `zstd` (libzstd, BSD-3-Clause).

**Known blocker.** Homebrew's GTK 4 links `libcairo-script-interpreter`, which links `liblzo2`
from the `lzo` formula (GPL-2.0-or-later). So with the current Homebrew GTK the script refuses to
build. To build anyway for a local test:

```sh
ALLOW_GPL=lzo packaging/macos/make-app.sh
```

This stamps `THIRD-PARTY.md` "NOT REDISTRIBUTABLE" and prints a warning at the end. Do not share a
bundle built this way. Shipping one needs one of: a GTK/cairo build without lzo, or distributing
the bundle (not the source repository) under GPL-3.0-or-later with an offer of the corresponding
source. Which one is the maintainer's call.

Formulae whose Homebrew licence lists both GPL and LGPL parts (for example `gettext`, `fribidi`,
`gnutls`, `libidn2`) pass under the rule above. The rule assumes the bundled library is the LGPL
part. Check this before a public release.

## Gatekeeper

A downloaded copy carries the quarantine flag. Gatekeeper blocks it because it has no Developer ID
signature. To open it, right-click the app and choose Open, or run:

```sh
xattr -dr com.apple.quarantine "<App Name>.app"
```

## Public release

A public release needs a Developer ID signature with the hardened runtime, and notarisation. Only
the owner can do this, and the script never does it:

```sh
codesign --force --deep --options runtime --sign "Developer ID Application: …" "<App Name>.app"
xcrun notarytool submit "<App Name>.zip" --keychain-profile … --wait
xcrun stapler staple "<App Name>.app"
```

The app uses the microphone only when the user turns it on, so `Info.plist` carries
`NSMicrophoneUsageDescription` ("<App Name> sends your microphone to the remote computer when you
turn the microphone on."). A Developer ID build with the hardened runtime (`--options runtime`) also
needs the `com.apple.security.device.audio-input` entitlement, passed to `codesign --entitlements`;
ad-hoc builds don't.

## Notes

- The bundle is assembled and signed in a temporary folder, then moved to `target/macos/`. A file
  provider (for example iCloud Drive's Documents) can add Finder attributes to new folders at any
  time, and codesign then refuses them as "detritus". So after the move the script verifies without
  `--strict`. Running `/usr/bin/xattr -cr` on the bundle clears the attributes for a later strict
  check.
- The app sets `GIO_MODULE_DIR` to an empty bundled folder and unsets `GIO_EXTRA_MODULES`.
  The bundled GLib has Homebrew's module folder compiled in, and must not load modules from there.
