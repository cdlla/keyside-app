#!/usr/bin/env bash
# Builds a self-contained "<app name>.app" (the name is in Cargo.toml) from Homebrew's GTK and GStreamer (spec §5.8).
# Run from anywhere on a Mac with the Homebrew packages already installed; see README.md.
# It never installs anything, never signs with an identity (ad-hoc only) and never notarises.
#
# Homebrew's cairo script interpreter links the GPL library liblzo2, so step 0 rebuilds it without lzo
# (cairo-script-nolzo.sh) and the bundle gets that copy instead.
#
# ALLOW_GPL=formula[,formula...] lets the named GPL-only formulae through for a local smoke
# build only. THIRD-PARTY.md is then stamped NOT REDISTRIBUTABLE. It never lets lzo through:
# step 11 refuses liblzo2 whatever ALLOW_GPL says.
set -euo pipefail

PLUGINS=(coreelements app typefindfunctions videoparsersbad applemedia jpeg videoconvertscale opengl webrtc nice rtp rtpmanager srtp dtls sctp opus audioconvert audioresample volume autodetect osxaudio)
BREW="$(brew --prefix)"
ICON_SVG="packaging/macos/AppIcon.svg"  # the tiled macOS form of the app icon

# Formulae whose Homebrew licence names GPL parts that are not in the bundled library.
# Format: "formula|licence of the bundled library|reason".
LICENCE_OVERRIDES=(
  "xz|0BSD|liblzma is 0BSD; the GPL parts of xz are scripts that are not bundled"
  "zstd|BSD-3-Clause|libzstd is dual BSD-3-Clause OR GPL-2.0-only; the BSD side is taken"
)

cd "$(dirname "$0")/../.."
ROOT="$(pwd)"

die() { echo "make-app: $*" >&2; exit 1; }

# CFBundleVersion: a number that rises with every release; APPSTORE_BUILD_NUMBER overrides the commit count.
# Checked before anything is built.
BUILD="${APPSTORE_BUILD_NUMBER:-$(git rev-list --count HEAD)}"
[[ "$BUILD" =~ ^[0-9]+$ ]] || die "APPSTORE_BUILD_NUMBER must be digits, got '$BUILD'"
export BUILD

# The version, the app name and the macOS bundle ID come from Cargo.toml; nothing is built here.
METADATA="$(cargo metadata --no-deps --format-version 1 | ruby -rjson -e '
  p = JSON.parse(STDIN.read)["packages"].find { |x| x["name"] == "pikvm-desktop-viewer" } or abort "package not found"
  app = (p["metadata"] || {})["app"] or abort "no [package.metadata.app] in Cargo.toml"
  puts p["version"], app["name"], app["macos-bundle-id"]')" || die "cannot read the package metadata"
{ IFS= read -r VERSION; IFS= read -r APP_NAME; IFS= read -r BUNDLE_ID; } <<< "$METADATA"
[ -n "$VERSION" ] && [ -n "$APP_NAME" ] && [ -n "$BUNDLE_ID" ] || die "version, name or macos-bundle-id missing in Cargo.toml"
export VERSION APP_NAME BUNDLE_ID
OUT="target/macos/$APP_NAME.app"

# fill_template <in> <out>: replace every @NAME@ with the environment variable NAME; fail if one is unset.
fill_template() {
  python3 -I -c '
import os, re, sys
src, dst = sys.argv[1:3]
text = open(src, encoding="utf-8").read()
text = re.sub(r"@([A-Z_]+)@", lambda m: os.environ.get(m.group(1), m.group(0)), text)
left = re.findall(r"@[A-Z_]+@", text)
if left:
    sys.exit("unfilled placeholders in " + src + ": " + ", ".join(sorted(set(left))))
open(dst, "w", encoding="utf-8").write(text)
' "$1" "$2"
}

for tool in cargo rustc otool install_name_tool codesign iconutil rsvg-convert ruby python3 gst-inspect-1.0 gdk-pixbuf-query-loaders file realpath; do
  command -v "$tool" >/dev/null || die "missing tool: $tool"
done
[ -f "$ICON_SVG" ] || die "missing app icon: $ICON_SVG"

# GTK links cairo's script interpreter, and Homebrew's copy of it links liblzo2 (GPL-2.0-or-later).
# copy_deps bundles the copy rebuilt without lzo from CSI_DIR instead.
echo "==> 0. cairo script interpreter without lzo"
HB_CSI="$BREW/opt/cairo/lib/libcairo-script-interpreter.2.dylib"
CSI_DIR=""
hb_csi_links=""
if [ -f "$HB_CSI" ]; then hb_csi_links="$(otool -L "$HB_CSI")" || die "cannot read $HB_CSI"; fi
if [[ "$hb_csi_links" == *liblzo2* ]]; then
  packaging/macos/cairo-script-nolzo.sh
  CSI_DIR="$(packaging/macos/cairo-script-nolzo.sh --print-dir)"
  case "$CSI_DIR" in /*) ;; *) CSI_DIR="$ROOT/$CSI_DIR" ;; esac
  # The THIRD-PARTY.md row names the source the script pins, so the two can't drift apart.
  CSI_PINS="$(packaging/macos/cairo-script-nolzo.sh --print-pins)"
  { IFS= read -r CSI_VERSION; IFS= read -r CSI_URL; IFS= read -r CSI_SHA256; } <<< "$CSI_PINS"
  [ -n "$CSI_VERSION" ] && [ -n "$CSI_URL" ] && [ "${#CSI_SHA256}" = 64 ] || die "cairo-script-nolzo.sh --print-pins gave '$CSI_PINS'"
else
  echo "make-app: Homebrew's cairo script interpreter no longer links lzo; cairo-script-nolzo.sh can be retired"
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
# The bundle is assembled and signed in the temporary folder, then moved to $OUT. A file provider
# (for example iCloud Drive's Documents, where a repository may live) adds Finder attributes to new
# folders at any moment, which makes codesign refuse ("detritus") at random.
STAGE="$WORK/$APP_NAME.app"
CONTENTS="$STAGE/Contents"
FW="$CONTENTS/Frameworks"
RES="$CONTENTS/Resources"
# No dot in folder names under PlugIns: codesign takes a folder with an extension there for a nested
# bundle and refuses it. PlugIns holds Mach-O files only, for the same reason.
PLUGINS_DIR="$CONTENTS/PlugIns/gstreamer"
LOADERS="$CONTENTS/PlugIns/gdk-pixbuf/loaders"
LOADERS_CACHE="$RES/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache"
LICENSES="$RES/licenses"
THIRD_PARTY="$LICENSES/THIRD-PARTY.md"
# gst-inspect-1.0 would otherwise update the user's own registry.
export GST_REGISTRY_1_0="$WORK/gst-registry.bin"
BREW_JSON="$WORK/brew.json"
brew info --json=v2 --installed > "$BREW_JSON"
: > "$WORK/formulae"     # formulae already checked, one per line
: > "$WORK/gpl-allowed"  # "file (formula)" lines let through by ALLOW_GPL
: > "$WORK/third-party-rows"

# Prints 0 when an SPDX expression permits bundling in an MIT/Apache app, 1 otherwise (P2).
# "A OR B" passes if either side passes, "A AND B" if both do; a single licence fails when it
# names GPL but not LGPL (AGPL included). "X WITH exception" is judged on X.
SPDX_RUBY='
s = ARGV[0].to_s
abort "empty licence" if s.strip.empty?
@t = s.scan(/\(|\)|[^\s()]+/)
def peek; @t.first; end
def take; @t.shift; end
def atom
  if peek == "("
    take; v = expr; take == ")" or abort "unbalanced"; v
  else
    id = take or abort "truncated"
    if peek == "WITH" then take; take end
    !(id =~ /GPL/ && id !~ /LGPL/)
  end
end
def conj; v = atom; while peek == "AND"; take; w = atom; v &&= w; end; v; end
def expr; v = conj; while peek == "OR"; take; w = conj; v ||= w; end; v; end
r = expr
abort "trailing tokens" unless @t.empty?
puts(r ? 0 : 1)
'

# formula_of <path>: the Cellar/<formula>/ component of the path's real location.
formula_of() {
  realpath "$1" | sed -nE 's|.*/Cellar/([^/]+)/.*|\1|p'
}

# version_of <path>: the Cellar/<formula>/<version>/ component.
version_of() {
  realpath "$1" | sed -nE 's|.*/Cellar/[^/]+/([^/]+)/.*|\1|p'
}

# check_licence <file>: refuse a GPL-only formula, record it in THIRD-PARTY.md, copy its licence files.
check_licence() {
  local file="$1" formula version info licence homepage verdict override note="" o
  formula="$(formula_of "$file")"
  [ -n "$formula" ] || die "$file is not inside $BREW/Cellar; cannot tell its licence"
  grep -qxF "$formula" "$WORK/formulae" && return 0
  echo "$formula" >> "$WORK/formulae"
  version="$(version_of "$file")"
  info="$(ruby -rjson -e '
    f = JSON.parse(File.read(ARGV[0]))["formulae"].find { |x| x["name"] == ARGV[1] } or abort "formula #{ARGV[1]} not in brew info"
    print f["license"].to_s, "|", f["homepage"].to_s' "$BREW_JSON" "$formula")" || die "no brew info for formula $formula"
  IFS="|" read -r licence homepage <<< "$info"
  for o in "${LICENCE_OVERRIDES[@]}"; do
    if [ "${o%%|*}" = "$formula" ]; then
      override="${o#*|}"
      note=" (Homebrew lists \`$licence\`; ${override#*|})"
      licence="${override%%|*}"
    fi
  done
  [ -n "${licence// /}" ] || die "refusing $(basename "$file"): formula $formula has no licence in brew info"
  # The spec rule first: a licence that names GPL but also LGPL passes (Homebrew lists the licences of
  # the whole formula, whose library is normally the LGPL part). Then the SPDX test for "A OR B".
  if [[ "$licence" != *GPL* || "$licence" == *LGPL* ]]; then
    verdict=0
  else
    verdict="$(ruby -e "$SPDX_RUBY" "$licence")" || die "cannot parse licence of $formula: '$licence'"
  fi
  if [ "$verdict" != 0 ]; then
    if [[ ",${ALLOW_GPL:-}," == *",$formula,"* ]]; then
      echo "make-app: WARNING: GPL formula $formula ($licence) allowed by ALLOW_GPL for $(basename "$file")" >&2
      echo "$(basename "$file") ($formula)" >> "$WORK/gpl-allowed"
      note="$note **GPL: NOT REDISTRIBUTABLE**"
    else
      die "refusing $(basename "$file"): formula $formula is licensed '$licence' (GPL without LGPL)"
    fi
  fi
  echo "| $formula | $version | \`$licence\`$note | $homepage |" >> "$WORK/third-party-rows"
  mkdir -p "$LICENSES/$formula"
  find "$BREW/Cellar/$formula/$version" -maxdepth 1 -type f \( -name 'COPYING*' -o -name 'LICENSE*' -o -name 'LICENCE*' \) \
    -exec cp {} "$LICENSES/$formula/" \;
  rmdir "$LICENSES/$formula" 2>/dev/null || true
}

# check_plugin_licence <plugin>: refuse a GStreamer plugin whose own licence is GPL without LGPL.
check_plugin_licence() {
  local lib="$BREW/lib/gstreamer-1.0/libgst$1.dylib" licence
  [ -f "$lib" ] || die "missing GStreamer plugin $1 ($lib)$([ "$1" = nice ] && echo '; it comes from the libnice-gstreamer formula')"
  licence="$(gst-inspect-1.0 "$lib" 2>/dev/null | sed -nE 's/^[[:space:]]*License[[:space:]]+//p' | head -n 1)"
  [ -n "$licence" ] || die "gst-inspect-1.0 shows no licence for plugin $1"
  if [[ "$licence" == *GPL* && "$licence" != *LGPL* ]]; then
    die "refusing GStreamer plugin $1: licence $licence"
  fi
}

# name_tool <args>: install_name_tool without its "will invalidate the code signature" warning;
# every Mach-O is signed again before anything loads it.
name_tool() {
  local status=0
  install_name_tool "$@" 2> "$WORK/name_tool.err" || status=$?
  grep -v 'will invalidate the code signature' "$WORK/name_tool.err" >&2 || true
  return "$status"
}

# sign_adhoc <path>: ad-hoc signature, without codesign's "replacing existing signature" notice.
sign_adhoc() {
  local status=0
  codesign --force --sign - "$1" 2> "$WORK/codesign.err" || status=$?
  grep -v 'replacing existing signature' "$WORK/codesign.err" >&2 || true
  return "$status"
}

# add_rpath <macho> <rpath>: add an LC_RPATH unless it is already there.
add_rpath() {
  # Capture first: grep -q exiting early would SIGPIPE otool and fail the pipeline under pipefail.
  local cmds
  cmds="$(otool -l "$1")"
  [[ "$cmds" == *" path $2 "* ]] && return 0
  name_tool -add_rpath "$2" "$1"
}

# rpaths_of <macho>: its LC_RPATH entries, one per line.
rpaths_of() {
  otool -l "$1" | awk '/cmd LC_RPATH/ { r = 1; next } r && $1 == "path" { print $2; r = 0 }'
}

# rpath_for <macho>: where Contents/Frameworks is, seen from this file (P4).
rpath_for() {
  local rel dir up=""
  rel="${1#"$CONTENTS"/}"
  case "$rel" in
    MacOS/*) echo "@executable_path/../Frameworks"; return ;;
    Frameworks/*) echo "@loader_path"; return ;;
  esac
  dir="$(dirname "$rel")"
  while [ "$dir" != "." ]; do up="../$up"; dir="$(dirname "$dir")"; done
  echo "@loader_path/${up}Frameworks"
}

# resolve_ref <reference> <origin>: the file a dependency reference names, judged from the
# original (Homebrew) location of the file that holds it. Some Homebrew libraries refer to their
# siblings as @rpath/... or @loader_path/...; anything else is an absolute path.
resolve_ref() {
  local ref="$1" origin="$2" dir rp cand
  dir="$(dirname "$origin")"
  case "$ref" in
    @loader_path/*) cand="$dir/${ref#@loader_path/}" ;;
    @rpath/*)
      cand=""
      while IFS= read -r rp; do
        [ -n "$rp" ] || continue
        rp="${rp/#@loader_path/$dir}"
        if [ -e "$rp/${ref#@rpath/}" ]; then cand="$rp/${ref#@rpath/}"; break; fi
      done <<< "$(rpaths_of "$origin")"
      ;;
    *) cand="$ref" ;;
  esac
  [ -n "$cand" ] && [ -e "$cand" ] || return 1
  realpath "$cand"
}

# copy_deps <macho> <origin>: copy every Homebrew dependency into Frameworks (once), point the
# reference at @rpath/<name>, and recurse. <origin> is where the file came from, for resolving
# @rpath references. Also gives a Homebrew id a bundle one, removes Homebrew rpaths and adds the
# bundle rpath for the file's depth.
copy_deps() {
  local macho="$1" origin="$2" own_id deps dep real base rp
  chmod u+w "$macho"
  own_id="$(otool -D "$macho" | sed -n 2p)"
  # Drop the header line and the file's own id; keep everything else (P4).
  deps="$(otool -L "$macho" | sed 1d | sed -E 's/^[[:space:]]+//; s/ \(compatibility version.*$//')"
  case "$own_id" in "$BREW"/* | /usr/local/*) name_tool -id "@rpath/$(basename "$macho")" "$macho" ;; esac
  while IFS= read -r dep; do
    [ -n "$dep" ] && [ "$dep" != "$own_id" ] || continue
    case "$dep" in
      "$BREW"/* | /usr/local/*) ;;
      @rpath/* | @loader_path/*) [[ "$origin" == "$BREW"/* ]] || continue ;;
      *) continue ;;
    esac
    real="$(resolve_ref "$dep" "$origin")" || die "$(basename "$macho") needs $dep, which cannot be found"
    case "$real" in "$BREW"/* | /usr/local/*) ;; *) continue ;; esac
    base="$(basename "$real")"
    if [ ! -e "$FW/$base" ] && [ "$base" = libcairo-script-interpreter.2.dylib ] && [ -n "$CSI_DIR" ]; then
      # The copy rebuilt without lzo (step 0) replaces Homebrew's; its licence is cairo's own.
      cp "$CSI_DIR/$base" "$FW/$base"
      echo "| cairo (libcairo-script-interpreter, rebuilt without lzo) | $CSI_VERSION | \`LGPL-2.1-only OR MPL-1.1\` | $CSI_URL (sha256 ${CSI_SHA256:0:8}…${CSI_SHA256: -6}); see cairo-script-interpreter/SOURCE.md |" \
        >> "$WORK/third-party-rows"
      mkdir -p "$LICENSES/cairo-script-interpreter"
      cp "$CSI_DIR/SOURCE.md" "$CSI_DIR"/COPYING* "$LICENSES/cairo-script-interpreter/"
      copy_deps "$FW/$base" "$CSI_DIR/$base"
    elif [ ! -e "$FW/$base" ]; then
      check_licence "$real"
      cp "$real" "$FW/$base"
      copy_deps "$FW/$base" "$real"
    fi
    [ "$dep" = "@rpath/$base" ] || name_tool -change "$dep" "@rpath/$base" "$macho"
  done <<< "$deps"
  while IFS= read -r rp; do
    case "$rp" in "$BREW"/* | /usr/local/*) name_tool -delete_rpath "$rp" "$macho" ;; esac
  done <<< "$(rpaths_of "$macho")"
  add_rpath "$macho" "$(rpath_for "$macho")"
}

echo "==> 1. cargo build (source paths under the home folder remapped)"
# Panic messages carry the source paths of std and of every crate. Unmapped, they hold the home folder
# (Cargo's registry, rustup's toolchain, the repository), and so the account name. Each of these gets a
# neutral prefix; rustc applies the last prefix that matches, so the home folder itself is the fallback.
# Step 11 refuses a bundle that still holds the home folder path.
# The flags go in CARGO_ENCODED_RUSTFLAGS, which keeps paths with spaces whole. They are added to the
# caller's CARGO_ENCODED_RUSTFLAGS or, failing that, RUSTFLAGS (Cargo reads only one of them, and either
# one replaces build.rustflags from a Cargo config file). Other flags than last time rebuild everything once.
[ -n "${HOME:-}" ] || die "HOME is not set"
SYSROOT="$(rustc --print sysroot)" || die "rustc --print sysroot failed"
REMAPS=("$HOME=/home" "${CARGO_HOME:-$HOME/.cargo}=/cargo" "$SYSROOT=/rustc" "$ROOT=/build")
[ "$(pwd -P)" = "$ROOT" ] || REMAPS+=("$(pwd -P)=/build")
if [ -n "${CARGO_ENCODED_RUSTFLAGS+set}" ]; then
  RUST_FLAGS="$CARGO_ENCODED_RUSTFLAGS"
else
  read -ra words <<< "${RUSTFLAGS:-}"
  RUST_FLAGS="$(IFS=$'\x1f'; echo "${words[*]+"${words[*]}"}")"
fi
for r in "${REMAPS[@]}"; do RUST_FLAGS="${RUST_FLAGS:+$RUST_FLAGS$'\x1f'}--remap-path-prefix=$r"; done
CARGO_ENCODED_RUSTFLAGS="$RUST_FLAGS" cargo build --release -p pikvm-desktop-viewer

echo "==> 2. bundle folders (staged in $STAGE)"
# Apple's layout: code in MacOS, Frameworks and PlugIns; Resources holds no code.
mkdir -p "$CONTENTS/MacOS" "$FW" "$PLUGINS_DIR" "$LOADERS" "$RES/share" "$RES/lib/gio/modules" \
  "$(dirname "$LOADERS_CACHE")" "$LICENSES"

echo "==> 3. binary"
# The Rust binary is the main executable; it points GStreamer, GDK-Pixbuf, GIO and XDG at the bundle
# itself at start (crates/pikvm-desktop-viewer/src/macos_bundle.rs).
cp target/release/pikvm-desktop-viewer "$CONTENTS/MacOS/pikvm-desktop-viewer"
chmod 755 "$CONTENTS/MacOS/pikvm-desktop-viewer"

echo "==> 4. GStreamer plugins and scanner"
for p in "${PLUGINS[@]}"; do
  check_plugin_licence "$p"
  check_licence "$BREW/lib/gstreamer-1.0/libgst$p.dylib"
  cp "$(realpath "$BREW/lib/gstreamer-1.0/libgst$p.dylib")" "$PLUGINS_DIR/libgst$p.dylib"
done
SCANNER="$(brew --prefix gstreamer)/libexec/gstreamer-1.0/gst-plugin-scanner"
[ -x "$SCANNER" ] || die "missing gst-plugin-scanner ($SCANNER)"
check_licence "$SCANNER"
cp "$(realpath "$SCANNER")" "$CONTENTS/MacOS/gst-plugin-scanner"

echo "==> 5-6. Homebrew dependencies (with licence check)"
copy_deps "$CONTENTS/MacOS/pikvm-desktop-viewer" "$ROOT/target/release/pikvm-desktop-viewer"
for p in "${PLUGINS[@]}"; do
  copy_deps "$PLUGINS_DIR/libgst$p.dylib" "$(realpath "$BREW/lib/gstreamer-1.0/libgst$p.dylib")"
done
copy_deps "$CONTENTS/MacOS/gst-plugin-scanner" "$(realpath "$SCANNER")"

echo "==> 7. GDK-Pixbuf loaders and GLib schemas"
for so in "$BREW"/lib/gdk-pixbuf-2.0/2.10.0/loaders/*.so; do
  check_licence "$so"
  cp "$(realpath "$so")" "$LOADERS/$(basename "$so")"
  copy_deps "$LOADERS/$(basename "$so")" "$(realpath "$so")"
done
# The app points GIO_MODULE_DIR here so the bundled GLib never loads Homebrew's GIO modules.
# No GIO module is bundled; the empty folder is kept with a README.
echo "Empty on purpose: GIO_MODULE_DIR points here so no system GIO modules are loaded." > "$RES/lib/gio/modules/README"
mkdir -p "$RES/share/glib-2.0/schemas"
cp "$BREW/share/glib-2.0/schemas/gschemas.compiled" "$RES/share/glib-2.0/schemas/"
# Modified Mach-O files must be signed before anything loads them (gdk-pixbuf-query-loaders below).
find "$STAGE" -type f \( -perm +111 -o -name '*.dylib' -o -name '*.so' \) -print0 |
  while IFS= read -r -d '' f; do
    if [[ "$(file "$f")" == *Mach-O* ]]; then codesign --force --sign - "$f" 2>/dev/null; fi
  done
ABS_CONTENTS="$CONTENTS"
# The Homebrew tool loads the bundled copies next to its own GLib; objc warns about the duplicate
# classes, which is harmless here.
gdk-pixbuf-query-loaders "$LOADERS"/*.so > "$WORK/loaders.cache" 2> "$WORK/query-loaders.err" ||
  { cat "$WORK/query-loaders.err" >&2; die "gdk-pixbuf-query-loaders failed"; }
grep -v 'is implemented in both' "$WORK/query-loaders.err" >&2 || true
# The app writes a per-user copy with its own Contents path in place of the placeholder.
ABS_CONTENTS="$ABS_CONTENTS" ruby -e 'print STDIN.read.gsub(ENV["ABS_CONTENTS"], "@BUNDLE_CONTENTS@")' \
  < "$WORK/loaders.cache" > "$LOADERS_CACHE"
grep -q '@BUNDLE_CONTENTS@' "$LOADERS_CACHE" || die "loaders.cache lists no bundled loader"

echo "==> 8. icon"
ICONSET="$WORK/$APP_NAME.iconset"
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  rsvg-convert -w "$s" -h "$s" "$ICON_SVG" -o "$ICONSET/icon_${s}x${s}.png"
  rsvg-convert -w $((s * 2)) -h $((s * 2)) "$ICON_SVG" -o "$ICONSET/icon_${s}x${s}@2x.png"
done
# The store needs a 1024 px image (icon_512x512@2x.png above) in the icns.
iconutil -c icns "$ICONSET" -o "$RES/AppIcon.icns"

# minos_of <macho>: the macOS version the file needs (LC_BUILD_VERSION minos, else LC_VERSION_MIN_MACOSX version).
minos_of() {
  otool -l "$1" | awk '
    $1 == "cmd" { cmd = $2 }
    cmd == "LC_BUILD_VERSION" && $1 == "minos" { print $2; exit }
    cmd == "LC_VERSION_MIN_MACOSX" && $1 == "version" { print $2; exit }'
}

echo "==> 9. Info.plist (version $VERSION, build $BUILD)"
# The minimum macOS is the highest any bundled Mach-O needs, so it cannot drift below what the libraries need.
MIN_MACOS="$(
  while IFS= read -r -d '' f; do
    if [[ "$(file "$f")" == *Mach-O* ]]; then minos_of "$f"; fi
  done < <(find "$STAGE" -type f \( -perm +111 -o -name '*.dylib' -o -name '*.so' \) -print0) |
    sort -t. -k1,1n -k2,2n -k3,3n | tail -n 1
)"
[[ "$MIN_MACOS" =~ ^[0-9]+(\.[0-9]+){1,2}$ ]] || die "cannot work out the minimum macOS version (got '$MIN_MACOS')"
export MIN_MACOS
echo "minimum macOS: $MIN_MACOS"
fill_template packaging/macos/Info.plist.in "$CONTENTS/Info.plist"
plutil -lint "$CONTENTS/Info.plist" >/dev/null
[ "$(plutil -extract CFBundleIdentifier raw "$CONTENTS/Info.plist")" = "$BUNDLE_ID" ] || die "Info.plist bundle id is not $BUNDLE_ID"

echo "==> 9b. privacy manifest"
cp packaging/macos/PrivacyInfo.xcprivacy "$RES/PrivacyInfo.xcprivacy"
plutil -lint "$RES/PrivacyInfo.xcprivacy" >/dev/null

echo "==> 10. THIRD-PARTY.md and the Rust crate notices"
cp LICENSE-MIT LICENSE-APACHE "$LICENSES/"
packaging/third-party-crates.sh "$LICENSES/rust-crates"
{
  if [ -s "$WORK/gpl-allowed" ]; then
    echo "# NOT REDISTRIBUTABLE: contains GPL $(paste -sd ',' - < "$WORK/gpl-allowed" | sed 's/,/, /g')"
    echo
    echo "This bundle was built with ALLOW_GPL=${ALLOW_GPL:-} for a local test. Do not share it."
    echo
  fi
  echo "# Third-party software in $APP_NAME.app"
  echo
  echo "$APP_NAME itself is MIT OR Apache-2.0 (LICENSE-MIT, LICENSE-APACHE). The Rust crates linked"
  echo "into its binary, with their licence texts, are listed in rust-crates/RUST-CRATES.md; one of"
  echo "them, gst-plugin-gtk4, is MPL-2.0, and its source code is at https://crates.io/crates/gst-plugin-gtk4."
  echo
  echo "The bundle also contains these Homebrew formulae, copied as built by Homebrew. Their licence"
  echo "files are in the folder named after each formula, where Homebrew installed any."
  if [ -n "$CSI_DIR" ]; then
    echo
    echo "One row is the exception: cairo's script interpreter (libcairo-script-interpreter) was not"
    echo "copied from Homebrew but rebuilt from cairo's unmodified source without lzo. Its row gives that"
    echo "source in place of a homepage, and cairo-script-interpreter/SOURCE.md says how it was built."
  fi
  echo
  echo "| Formula | Version | Licence | Homepage |"
  echo "|---|---|---|---|"
  sort "$WORK/third-party-rows"
} > "$THIRD_PARTY"

echo "==> 11. no Homebrew or home folder paths left, no code in Resources, no lzo"
bad=0
while IFS= read -r -d '' f; do
  echo "make-app: lzo in the bundle: $f" >&2; bad=1
done < <(find "$STAGE" -name 'liblzo2*' -print0)
while IFS= read -r -d '' f; do
  kind="$(file "$f")"
  if [[ "$kind" == *Mach-O* ]]; then echo "make-app: code in Resources: $f" >&2; bad=1; fi
done < <(find "$RES" -type f -print0)
while IFS= read -r -d '' f; do
  # Each tool's output is captured, then tested: grep -q exiting early would SIGPIPE the producer
  # and make the pipeline fail under pipefail, so a test could pass or fail for the wrong reason.
  kind="$(file "$f")"
  [[ "$kind" == *Mach-O* ]] || continue
  archs="$(lipo -archs "$f")"
  [ "$archs" = arm64 ] || { echo "make-app: $f is '$archs', not arm64 only" >&2; bad=1; }
  links="$(otool -L "$f" | sed 1d)"
  [[ "$links" != *liblzo2* ]] || { echo "make-app: lzo in the bundle: $f" >&2; bad=1; }
  hits="$(printf '%s\n' "$links" | grep -E "$BREW|/usr/local" || true)"
  if [ -n "$hits" ]; then
    printf 'make-app: Homebrew path left in %s:\n%s\n' "$f" "$hits" >&2
    bad=1
  fi
  hits="$(rpaths_of "$f" | grep -E "$BREW|/usr/local" || true)"
  if [ -n "$hits" ]; then
    printf 'make-app: Homebrew rpath left in %s: %s\n' "$f" "$hits" >&2
    bad=1
  fi
  # Every @rpath reference except the file's own id must be satisfied by a bundled library.
  id="$(otool -D "$f" | sed -n 2p)"
  for ref in $(printf '%s\n' "$links" | awk '{ print $1 }' | grep '^@rpath/' | grep -vxF "${id:-//}" || true); do
    [ -e "$FW/${ref#@rpath/}" ] || { echo "make-app: $f needs $ref, which is not in Frameworks" >&2; bad=1; }
  done
done < <(find "$STAGE" -type f \( -perm +111 -o -name '*.dylib' -o -name '*.so' \) -print0)
# The home folder path names the account. No file may hold it; only the count and the file names are shown.
python3 -I packaging/macos/bundle_checks.py private-paths --home "$HOME" --user "$(id -un)" "$STAGE" || bad=1
# The store's validator opens the bundle as another user: everything must be world-readable.
chmod -R a+rX "$STAGE"
unreadable="$(find "$STAGE" ! -perm -o=r)"
if [ -n "$unreadable" ]; then
  printf 'make-app: not readable by others:\n%s\n' "$unreadable" >&2
  bad=1
fi
[ "$bad" = 0 ] || exit 1

echo "==> 12. ad-hoc signature"
# Finder and file-provider attributes on the folders make codesign refuse ("detritus").
/usr/bin/xattr -cr "$STAGE"
# Inside out, never --deep (Apple advises against signing with it): libraries and plugins, then
# the helper, then the app, which seals everything inside it.
find "$FW" "$CONTENTS/PlugIns" -type f -print0 |
  while IFS= read -r -d '' f; do
    if [[ "$(file "$f")" == *Mach-O* ]]; then sign_adhoc "$f"; fi
  done
sign_adhoc "$CONTENTS/MacOS/gst-plugin-scanner"
sign_adhoc "$STAGE"
codesign --verify --deep --strict "$STAGE"
rm -rf "$OUT"
mkdir -p "$(dirname "$OUT")"
mv "$STAGE" "$OUT"
# Not --strict: a file provider may already have tagged the moved folder (see README).
codesign --verify --deep "$OUT"

echo "Built $OUT ($(du -sh "$OUT" | cut -f1))"
if [ -s "$WORK/gpl-allowed" ]; then
  echo "NOT REDISTRIBUTABLE: contains GPL $(paste -sd ',' - < "$WORK/gpl-allowed" | sed 's/,/, /g') (ALLOW_GPL=${ALLOW_GPL:-})" >&2
fi
