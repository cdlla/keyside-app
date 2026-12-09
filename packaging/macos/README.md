# macOS app bundle

`make-app.sh` builds a self-contained `PiKVM Desktop Viewer.app` from Homebrew's GTK 4, libadwaita and
GStreamer. The result runs on a Mac without Homebrew.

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

Output: `target/macos/PiKVM Desktop Viewer.app` (about 70 MB). It is under `target/`, so git ignores it.

What the script does, in order:

1. `cargo build --release -p pikvm-desktop-viewer`.
2. Creates the bundle folders.
3. Copies the binary to `Contents/MacOS/pikvm-desktop-viewer-bin` and installs `launcher.sh` as
   `Contents/MacOS/pikvm-desktop-viewer`.
4. Copies a fixed list of GStreamer plugins and `gst-plugin-scanner`:
   `coreelements app typefindfunctions videoparsersbad applemedia jpeg videoconvertscale opengl
   webrtc nice rtp rtpmanager srtp dtls sctp`. H.264 is decoded by `vtdec` (VideoToolbox, in
   `applemedia`). The script does not bundle FFmpeg (`avdec_h264`), because Homebrew builds it as
   GPL, or `openh264`.
5. Walks `otool -L` of every Mach-O file and copies each Homebrew library into
   `Contents/Frameworks/` once. It rewrites the references to `@rpath/<name>`, removes Homebrew
   rpaths, and adds an rpath to `Contents/Frameworks` that suits each file's depth.
6. Checks the licence of every copied file (see below).
7. Copies the GDK-Pixbuf loaders with a `loaders.cache` that uses bundle-relative paths, and
   GLib's `gschemas.compiled`.
8. Builds `PiKVM Desktop Viewer.icns` from the app SVG (`rsvg-convert`, `iconutil`).
9. Writes `Info.plist` (bundle ID `io.github.cdlla.pikvm-desktop-viewer`, version from `Cargo.toml`,
   macOS 13.0 or later).
10. Writes `Resources/licenses/THIRD-PARTY.md` (formula, version, licence and homepage of each
    bundled library) and copies each formula's licence files. Runs
    `packaging/third-party-crates.sh` to write `Resources/licenses/rust-crates/` (the Rust crates
    linked into the binary, including MPL-2.0 `gst-plugin-gtk4`, with their licence texts).
11. Fails if `otool` still shows a `/opt/homebrew` or `/usr/local` path, or an `@rpath` library
    that is not bundled, in any Mach-O file.
12. Signs the bundle ad hoc (`codesign --sign -`) and verifies the signature. Apple silicon will
    not run modified binaries without a signature. An ad-hoc signature carries no identity.

At start, the launcher points GStreamer (plugins, scanner and a registry in
`~/Library/Caches/io.github.cdlla.pikvm-desktop-viewer/`), GDK-Pixbuf, GIO modules and
`XDG_DATA_DIRS` at the bundle. Then it runs the real binary.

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
xattr -dr com.apple.quarantine "PiKVM Desktop Viewer.app"
```

## Public release

A public release needs a Developer ID signature with the hardened runtime, and notarisation. Only
the owner can do this, and the script never does it:

```sh
codesign --force --deep --options runtime --sign "Developer ID Application: …" "PiKVM Desktop Viewer.app"
xcrun notarytool submit "PiKVM Desktop Viewer.zip" --keychain-profile … --wait
xcrun stapler staple "PiKVM Desktop Viewer.app"
```

The app uses the microphone only when the user turns it on, so `Info.plist` carries
`NSMicrophoneUsageDescription` ("PiKVM Desktop Viewer sends your microphone to the remote computer when you
turn the microphone on."). A Developer ID build with the hardened runtime (`--options runtime`) also
needs the `com.apple.security.device.audio-input` entitlement, passed to `codesign --entitlements`;
ad-hoc builds don't.

## Notes

- The bundle is assembled and signed in a temporary folder, then moved to `target/macos/`. A file
  provider (for example iCloud Drive's Documents) can add Finder attributes to new folders at any
  time, and codesign then refuses them as "detritus". So after the move the script verifies without
  `--strict`. Running `/usr/bin/xattr -cr` on the bundle clears the attributes for a later strict
  check.
- The launcher sets `GIO_MODULE_DIR` to an empty bundled folder and unsets `GIO_EXTRA_MODULES`.
  The bundled GLib has Homebrew's module folder compiled in, and must not load modules from there.
