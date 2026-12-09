# macOS app bundle

`make-app.sh` builds a self-contained `<App Name>.app` from Homebrew's GTK 4, libadwaita and
GStreamer. The result runs on a Mac without Homebrew. The app name and the macOS bundle ID are set in
one place, `[package.metadata.app]` in `crates/pikvm-desktop-viewer/Cargo.toml`; below, `<App Name>`
stands for that name.

## Prerequisites

An Apple silicon Mac with Xcode command-line tools, Rust, and these Homebrew packages:

```sh
brew install gtk4 libadwaita gstreamer libnice-gstreamer librsvg pkgconf
```

The script never installs anything. If a tool or plugin is missing, it stops and names it (for
example `libgstnice.dylib`, which comes from `libnice-gstreamer`). The one download is cairo's
source tarball, on the first run (see below).

## Build

```sh
packaging/macos/make-app.sh
```

Output: `target/macos/<App Name>.app` (about 70 MB). It is under `target/`, so git ignores it.

What the script does, in order:

0. Rebuilds cairo's script interpreter without lzo (`cairo-script-nolzo.sh`, see below), when
   Homebrew's copy links `liblzo2`.
1. `cargo build --release -p pikvm-desktop-viewer`, with `--remap-path-prefix` for the home folder,
   Cargo's home, the Rust toolchain and the repository (to `/home`, `/cargo`, `/rustc` and `/build`).
   The panic messages in the binary carry source paths, which would otherwise hold the home folder and
   so the account name. The flags are added to `CARGO_ENCODED_RUSTFLAGS`, or to `RUSTFLAGS` if that is
   the one set; either replaces `build.rustflags` from a Cargo config file. A release build with other
   flags rebuilds everything once.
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
   `Contents/Frameworks/` once, except cairo's script interpreter, which comes from step 0. It
   rewrites the references to `@rpath/<name>`, removes Homebrew rpaths, and adds an rpath to
   `Contents/Frameworks` that suits each file's depth.
6. Checks the licence of every copied file (see below).
7. Copies the GDK-Pixbuf loaders to `Contents/PlugIns/gdk-pixbuf/loaders/`, and
   writes a `loaders.cache` template to `Contents/Resources/lib/gdk-pixbuf-2.0/2.10.0/` in which
   the placeholder `@BUNDLE_CONTENTS@` stands for the bundle's `Contents` folder. Copies GLib's
   `gschemas.compiled`.
8. Builds `Resources/AppIcon.icns` from the app SVG (`rsvg-convert`, `iconutil`); the iconset includes
   the 1024 px `icon_512x512@2x.png` the store needs.
9. Writes `Info.plist` from `Info.plist.in` (bundle ID `io.github.cdlla.pikvm-desktop-viewer`, version
   from `Cargo.toml`). The keys that matter for the store:
   - `LSApplicationCategoryType` is `public.app-category.utilities`.
   - `ITSAppUsesNonExemptEncryption` is `false`: the app uses only the operating system's and its
     libraries' standard TLS, so it needs no export-compliance paperwork.
   - `NSLocalNetworkUsageDescription` is the text macOS shows when the app first reaches a PiKVM on the
     local network. `NSMicrophoneUsageDescription` is the text for the microphone.
   - `NSCameraUsageDescription` says the app doesn't use the camera. The bundled `applemedia` plugin
     references the camera API, and App Store processing wants a purpose string for it; there is no
     camera entitlement.
   - `CFBundleVersion` is the build number, which must rise with every release: the environment
     variable `APPSTORE_BUILD_NUMBER` if set (digits only, checked before anything is built), else
     `git rev-list --count HEAD` (so CI must fetch the full history).
   - `LSMinimumSystemVersion` is computed as the highest `minos` over every Mach-O in the bundle
     (`LC_BUILD_VERSION`, else `LC_VERSION_MIN_MACOSX`), so it cannot be lower than the bundled libraries
     need. Homebrew builds its libraries for the macOS it runs on, so a bundle built on macOS 26 needs
     macOS 26.0; build on an older macOS for a lower minimum.
9b. Copies `PrivacyInfo.xcprivacy` (the privacy manifest: no tracking, no collected data types, no
    required-reason APIs) to `Contents/Resources/`; the privacy policy is `PRIVACY.md`.
10. Writes `Resources/licenses/THIRD-PARTY.md` (formula, version, licence and homepage of each
    bundled library) and copies each formula's licence files. Runs
    `packaging/third-party-crates.sh` to write `Resources/licenses/rust-crates/` (the Rust crates
    linked into the binary, including MPL-2.0 `gst-plugin-gtk4`, with their licence texts). An MIT
    crate that publishes no licence file gets a generated MIT notice with its Cargo.toml authors; any
    other crate without one stops the build.
11. Fails if any Mach-O file is under `Contents/Resources`, or if `otool` still shows a
    `/opt/homebrew` or `/usr/local` path, or an `@rpath` library that is not bundled, in any Mach-O
    file. Also fails if any file in the bundle is named `liblzo2*` or links it, if any Mach-O file is not
    arm64 only, or (after `chmod -R a+rX`) if any file lacks the other-read bit. Also fails if any
    file in the bundle holds the home folder path or `/Users/<account>`
    (`bundle_checks.py private-paths`, which prints only the count and the file names, never the
    matched text).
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

`ALLOW_GPL=formula[,formula...]` lets the named GPL-only formulae through, for a local test build
only. It stamps `THIRD-PARTY.md` "NOT REDISTRIBUTABLE" and prints a warning at the end; do not share
a bundle built this way. No build needs it today. It stays as an escape hatch in case a new Homebrew
release pulls in another GPL-only library. It does not apply to lzo: `ALLOW_GPL=lzo` no longer
builds anything, because step 11 refuses `liblzo2` whatever `ALLOW_GPL` says.

Formulae whose Homebrew licence lists both GPL and LGPL parts (for example `gettext`, `fribidi`,
`gnutls`, `libidn2`) pass under the rule above. The rule assumes the bundled library is the LGPL
part. Check this before a public release.

## cairo's script interpreter is rebuilt without lzo

**Why.** Homebrew's GTK 4 links `libcairo-script-interpreter.2.dylib`, and Homebrew builds that
library with `liblzo2` from the `lzo` formula, which is GPL-2.0-or-later. A bundle with it can't be
shared under the app's licence. The interpreter itself is cairo's, `LGPL-2.1-only OR MPL-1.1`, and in
cairo's build lzo is optional.

**What GTK uses it for.** Only GSK's render-node parser calls the interpreter, when it reads a
`cairo` render node that holds a script (GTK's inspector and `gtk4-rendernode-tool` do this). The app
never parses render nodes, so the rebuilt copy changes nothing it does. Without lzo, the interpreter
can't read LZO-compressed data in a cairo script, and `cairo_script_interpreter_translate_stream`
stores data uncompressed instead of compressing it. Nothing GTK uses changes.

**The script.** `cairo-script-nolzo.sh` builds the library on its own from the unmodified upstream
source, with `clang`, against Homebrew's installed cairo, freetype and fontconfig:

1. It refuses unless Homebrew's cairo (`pkg-config --modversion cairo`) is the pinned version, and
   unless `pkg-config` finds cairo, freetype and fontconfig in Homebrew's own kegs.
2. It downloads the pinned tarball to `target/macos/deps/` once, and checks its sha256 before every
   build. On a mismatch it deletes the file and stops.
3. It compiles the interpreter's seven C files with a small `config.h` that leaves lzo out, with the
   C flags cairo's own build adds (`-std=gnu11 -fno-strict-aliasing` and the rest), for arm64 and
   the same minimum macOS as Homebrew's `libcairo`. It links them with the same install name
   (`@rpath/libcairo-script-interpreter.2.dylib`) and Darwin versions as cairo's own build.
4. It checks the result against Homebrew's copy and stops on any difference: the same exported
   symbols, the same imported symbols minus lzo's (both sides also leave out the `___*` symbols the
   compiler and C library supply), every cairo symbol it imports exported by Homebrew's `libcairo`,
   no lzo anywhere, the install name, Homebrew's Darwin versions, and arm64 only.
5. It writes `target/macos/deps/cairo-script-interpreter-<version>-nolzo/`: the library, cairo's
   `COPYING*` files, `SOURCE.md` (the source URL, the sha256, the `config.h`, the exact commands and
   the compiler and library versions) and a stamp. The stamp records the script, its pins, the
   sha256 of Homebrew's `libcairo` and interpreter, the freetype and fontconfig versions and the
   header paths. While it matches, a later run prints `up to date` and does nothing. When Homebrew
   changes cairo, even as a rebuild of the same version, the script builds and checks again.

`make-app.sh` runs it only when Homebrew's interpreter links `liblzo2`, bundles the rebuilt copy in
place of Homebrew's, lists it in `THIRD-PARTY.md` as "cairo (libcairo-script-interpreter, rebuilt
without lzo)", and copies `SOURCE.md` and the licence files to `licenses/cairo-script-interpreter/`.
When Homebrew stops linking lzo, `make-app.sh` says so and bundles Homebrew's copy; the script can
then be retired.

**The pins** are the three constants at the top of the script: `CAIRO_VERSION`, `CAIRO_URL` and
`CAIRO_SHA256`. When Homebrew moves to a new cairo, the script refuses until they are updated. Update
all three together: the version Homebrew has installed, the release tarball's URL on
`cairographics.org/releases/`, and its sha256, which must equal the checksum in Homebrew's `cairo`
formula (`urls.stable.checksum` in `brew info --json=v2 cairo`). `make-app.sh` takes the
`THIRD-PARTY.md` row's version, URL and sha256 from the script (`--print-pins`), so nothing else
needs editing. Then run the script: its checks show whether the interpreter's interface changed.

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

## Mac App Store

A sandboxed Mac App Store version, built from the same bundle, is planned. The keys `Info.plist`
carries for it are described in step 9 above, and the app's sandbox support in `macos_bundle.rs` and
`secrets.rs`.

## Notes

- The bundle is assembled and signed in a temporary folder, then moved to `target/macos/`. A file
  provider (for example iCloud Drive's Documents) can add Finder attributes to new folders at any
  time, and codesign then refuses them as "detritus". So after the move the script verifies without
  `--strict`. Running `/usr/bin/xattr -cr` on the bundle clears the attributes for a later strict
  check.
- The app sets `GIO_MODULE_DIR` to an empty bundled folder and unsets `GIO_EXTRA_MODULES`.
  The bundled GLib has Homebrew's module folder compiled in, and must not load modules from there.
