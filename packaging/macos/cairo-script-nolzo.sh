#!/usr/bin/env bash
# Rebuilds cairo's script interpreter (libcairo-script-interpreter.2.dylib) from the pinned upstream
# source without lzo, which is GPL-2.0-or-later. Homebrew's GTK 4 links the interpreter, and Homebrew's
# interpreter links liblzo2; make-app.sh bundles this copy in its place (see README.md).
#
# Usage: cairo-script-nolzo.sh [--print-dir]
#   --print-dir  print the output folder and exit.
# The output folder holds the library, the cairo licence files, SOURCE.md and a stamp. Nothing is
# rebuilt while the stamp matches this script and the three pins below. NOLZO_DEPS_DIR overrides the
# download and output folder (relative paths are taken from the repository root).
#
# To move to a new cairo, update CAIRO_VERSION, CAIRO_URL and CAIRO_SHA256 together; the version must
# be the one Homebrew has installed, and the sha256 the one Homebrew's cairo formula records.
set -euo pipefail
export LC_ALL=C  # sort and comm must agree on the order

CAIRO_VERSION=1.18.6
CAIRO_URL=https://cairographics.org/releases/cairo-1.18.6.tar.xz
CAIRO_SHA256=1c767308174337a74694da0f3ec069c271452163a1ef4540964c50c301f157d4

SELF="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
cd "$(dirname "$SELF")/../.."
DEPS="${NOLZO_DEPS_DIR:-target/macos/deps}"
OUT="$DEPS/cairo-script-interpreter-$CAIRO_VERSION-nolzo"
LIB=libcairo-script-interpreter.2.dylib
SOURCES=(file hash interpreter objects operators scanner stack)

fail() { echo "cairo-script-nolzo: $*" >&2; exit 1; }

case "${1:-}" in
  --print-dir) echo "$OUT"; exit 0 ;;
  "") ;;
  *) fail "unknown argument: $1 (usage: cairo-script-nolzo.sh [--print-dir])" ;;
esac

# 1. Tools.
for tool in brew clang pkg-config curl shasum tar nm otool lipo comm; do
  command -v "$tool" >/dev/null || fail "missing tool: $tool"
done

# 2. The interpreter is built against Homebrew's cairo headers and libcairo, so the versions must match.
have="$(pkg-config --modversion cairo)" || fail "pkg-config cannot find cairo (brew install cairo)"
[ "$have" = "$CAIRO_VERSION" ] ||
  fail "Homebrew has cairo $have; update CAIRO_VERSION, CAIRO_URL and CAIRO_SHA256 together"

script_sha="$(shasum -a 256 < "$SELF")" || fail "cannot hash $SELF"
STAMP="$(printf '%s\n' "${script_sha%% *}" "$CAIRO_VERSION" "$CAIRO_URL" "$CAIRO_SHA256")"
if [ -f "$OUT/stamp" ] && [ -f "$OUT/$LIB" ] && [ "$(cat "$OUT/stamp")" = "$STAMP" ]; then
  echo "cairo-script-nolzo: up to date ($OUT)"
  exit 0
fi

# 3. The source tarball, downloaded once and checked against the pin before every build.
TARBALL="$DEPS/cairo-$CAIRO_VERSION.tar.xz"
mkdir -p "$DEPS"
if [ ! -f "$TARBALL" ]; then
  echo "cairo-script-nolzo: downloading $CAIRO_URL"
  curl -fL --proto '=https' -o "$TARBALL.part" "$CAIRO_URL" || { rm -f "$TARBALL.part"; fail "download failed: $CAIRO_URL"; }
  mv "$TARBALL.part" "$TARBALL"
fi
got="$(shasum -a 256 < "$TARBALL")" || fail "cannot hash $TARBALL"
if [ "${got%% *}" != "$CAIRO_SHA256" ]; then
  rm -f "$TARBALL"
  fail "sha256 mismatch for $TARBALL: got ${got%% *}, expected $CAIRO_SHA256 (file removed)"
fi

# 4. Only the interpreter's sources and the licence files.
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
tar -xJf "$TARBALL" -C "$WORK" "cairo-$CAIRO_VERSION/util/cairo-script" "cairo-$CAIRO_VERSION/COPYING" \
  "cairo-$CAIRO_VERSION/COPYING-LGPL-2.1" "cairo-$CAIRO_VERSION/COPYING-MPL-1.1" || fail "cannot extract $TARBALL"
SRC="$WORK/cairo-$CAIRO_VERSION/util/cairo-script"

# 5. The configuration that meson would generate, minus lzo.
cat > "$WORK/config.h" << 'EOF'
/* config.h for cairo 1.18.6's util/cairo-script, built alone for macOS arm64 without lzo
   (packaging/macos/cairo-script-nolzo.sh). These are the macros the seven sources test. */
#define HAVE_STDINT_H 1
#define HAVE_INTTYPES_H 1
#define HAVE_UINT64_T 1
#define HAVE_UNISTD_H 1
#define HAVE_SYS_MMAN_H 1
#define HAVE_MMAP 1
#define HAVE_ZLIB 1
/* HAVE_LZO: deliberately undefined (lzo is GPL-2.0+). WORDS_BIGENDIAN: undefined (arm64 is little-endian).
   HAVE_BYTESWAP_H: undefined (macOS has no byteswap.h). */
EOF

# 6. Compile with the same minimum macOS as Homebrew's libcairo, so the bundle's minimum doesn't rise.
CAIRO_LIB="$(brew --prefix cairo)/lib"
cairo_cmds="$(otool -l "$CAIRO_LIB/libcairo.2.dylib")" || fail "cannot read $CAIRO_LIB/libcairo.2.dylib"
MINOS="$(printf '%s\n' "$cairo_cmds" | awk '/LC_BUILD_VERSION/{b=1} b&&$1=="minos"{print $2; exit}')"
[ -n "$MINOS" ] || fail "no LC_BUILD_VERSION minos in $CAIRO_LIB/libcairo.2.dylib"
CFLAGS_DEPS="$(pkg-config --cflags cairo freetype2 fontconfig)" || fail "pkg-config --cflags cairo freetype2 fontconfig failed"
echo "cairo-script-nolzo: compiling cairo $CAIRO_VERSION's script interpreter (arm64, macOS $MINOS)"
for f in "${SOURCES[@]}"; do
  # -w: the warnings are upstream's, not ours. $CFLAGS_DEPS is split on purpose (several flags).
  # shellcheck disable=SC2086
  clang -arch arm64 -mmacosx-version-min="$MINOS" -O2 -fPIC -w -DCAIRO_COMPILATION -include "$WORK/config.h" \
    -I"$WORK" -I"$SRC" $CFLAGS_DEPS -c "$SRC/cairo-script-$f.c" -o "$WORK/$f.o" || fail "cannot compile cairo-script-$f.c"
done

# 7. Link with the same install name and Darwin versions as cairo's own meson build.
clang -arch arm64 -mmacosx-version-min="$MINOS" -dynamiclib -o "$WORK/$LIB" "$WORK"/*.o \
  -install_name "@rpath/$LIB" -compatibility_version 1.0.0 -current_version "$CAIRO_VERSION" \
  -L"$CAIRO_LIB" -lcairo -L"$(brew --prefix freetype)/lib" -lfreetype \
  -L"$(brew --prefix fontconfig)/lib" -lfontconfig -lz || fail "cannot link $LIB"

# 8. ABI checks against Homebrew's interpreter and libcairo. Each tool's output is captured before
# it is tested: grep or sed exiting early would SIGPIPE the producer and fail the pipeline.
HB="$CAIRO_LIB/$LIB"
NEW="$WORK/$LIB"
[ -f "$HB" ] || fail "missing Homebrew's interpreter: $HB"
# check_equal <what> <expected> <actual>: print what differs (comm -3: left only expected, indented
# only actual) and fail.
check_equal() {
  [ "$2" = "$3" ] && return 0
  echo "cairo-script-nolzo: $1 differ (left: Homebrew's, indented: rebuilt):" >&2
  comm -3 <(printf '%s\n' "$2") <(printf '%s\n' "$3") >&2
  exit 1
}

hb_out="$(nm -gU "$HB")" || fail "nm -gU failed on $HB"
new_out="$(nm -gU "$NEW")" || fail "nm -gU failed on $NEW"
hb_exports="$(printf '%s\n' "$hb_out" | awk '{print $3}' | sort)"
new_exports="$(printf '%s\n' "$new_out" | awk '{print $3}' | sort)"
check_equal "exported symbols" "$hb_exports" "$new_exports"
export_count="$(printf '%s\n' "$new_exports" | grep -c .)" || true
echo "cairo-script-nolzo: exports match Homebrew's ($export_count symbols)"

hb_out="$(nm -u "$HB")" || fail "nm -u failed on $HB"
new_imports_all="$(nm -u "$NEW")" || fail "nm -u failed on $NEW"
hb_imports="$(printf '%s\n' "$hb_out" | sed -e '/^_lzo/d' -e '/^___/d' | sort)"
new_imports="$(printf '%s\n' "$new_imports_all" | sed -e '/^___/d' | sort)"
check_equal "undefined symbols (without _lzo* and ___*)" "$hb_imports" "$new_imports"

cairo_out="$(nm -gU "$CAIRO_LIB/libcairo.2.dylib")" || fail "nm -gU failed on libcairo.2.dylib"
cairo_exports="$(printf '%s\n' "$cairo_out" | awk '{print $3}' | sort -u)"
new_cairo_imports="$(printf '%s\n' "$new_imports_all" | sed -n '/^_cairo_/p' | sort -u)"
missing="$(comm -23 <(printf '%s\n' "$new_cairo_imports") <(printf '%s\n' "$cairo_exports"))"
[ -z "$missing" ] || fail "libcairo.2.dylib does not export these symbols the interpreter needs:
$missing"

new_links="$(otool -L "$NEW")" || fail "otool -L failed on $NEW"
# Line 1 of otool -L is the file's own path, which is not a reference.
[[ "$(printf '%s\n' "$new_links" | sed 1d)$new_imports_all" != *lzo* ]] ||
  fail "the rebuilt interpreter still refers to lzo"

new_id="$(otool -D "$NEW")" || fail "otool -D failed on $NEW"
new_id="$(printf '%s\n' "$new_id" | sed -n 2p)"
[ "$new_id" = "@rpath/$LIB" ] || fail "install name is '$new_id', not @rpath/$LIB"

own_line="$(printf '%s\n' "$new_links" | sed -n 2p)"
[[ "$own_line" == *"compatibility version 1.0.0, current version $CAIRO_VERSION"* ]] ||
  fail "Darwin versions are wrong: $own_line"

archs="$(lipo -archs "$NEW")" || fail "lipo -archs failed on $NEW"
[ "$archs" = arm64 ] || fail "architectures are '$archs', not arm64"
echo "cairo-script-nolzo: ABI checks passed"

# 9. Install into a fresh output folder; the stamp goes last, so a half-written folder never counts.
rm -rf "$OUT"
mkdir -p "$OUT"
cp "$NEW" "$OUT/$LIB"
cp "$WORK/cairo-$CAIRO_VERSION"/COPYING* "$OUT/"
{
  echo "# cairo $CAIRO_VERSION script interpreter, built without lzo"
  echo
  echo "Unmodified upstream source, built without lzo for PiKVM Desktop Viewer's macOS bundle."
  echo "Homebrew's copy of this library links liblzo2 (GPL-2.0-or-later); this one does not. Without lzo,"
  echo "the interpreter cannot read LZO-compressed data in a cairo script; nothing else changes."
  echo
  echo "Licence: LGPL-2.1-only OR MPL-1.1 (COPYING, COPYING-LGPL-2.1, COPYING-MPL-1.1)."
  echo
  echo "- Source: $CAIRO_URL"
  echo "- sha256: $CAIRO_SHA256"
  echo "- Files: cairo-$CAIRO_VERSION/util/cairo-script/cairo-script-{file,hash,interpreter,objects,operators,scanner,stack}.c"
  echo "- Built for: arm64, macOS $MINOS or later, against Homebrew's cairo $CAIRO_VERSION, freetype and fontconfig"
  echo
  echo "## config.h"
  echo
  echo '```c'
  cat "$WORK/config.h"
  echo '```'
  echo
  echo "## Commands"
  echo
  echo "\`\$WORK\` is the folder the tarball was extracted into, and \`\$SRC\` is"
  echo "\`\$WORK/cairo-$CAIRO_VERSION/util/cairo-script\`. Each of the seven sources is compiled with"
  echo
  echo '```sh'
  echo "clang -arch arm64 -mmacosx-version-min=$MINOS -O2 -fPIC -w -DCAIRO_COMPILATION -include \"\$WORK/config.h\" \\"
  echo "  -I\"\$WORK\" -I\"\$SRC\" \$(pkg-config --cflags cairo freetype2 fontconfig) -c \"\$SRC/cairo-script-\$f.c\" -o \"\$WORK/\$f.o\""
  echo '```'
  echo
  echo "and linked with"
  echo
  echo '```sh'
  echo "clang -arch arm64 -mmacosx-version-min=$MINOS -dynamiclib -o \"\$WORK/$LIB\" \"\$WORK\"/*.o \\"
  echo "  -install_name @rpath/$LIB -compatibility_version 1.0.0 -current_version $CAIRO_VERSION \\"
  echo "  -L\"\$(brew --prefix cairo)/lib\" -lcairo -L\"\$(brew --prefix freetype)/lib\" -lfreetype \\"
  echo "  -L\"\$(brew --prefix fontconfig)/lib\" -lfontconfig -lz"
  echo '```'
} > "$OUT/SOURCE.md"
printf '%s\n' "$STAMP" > "$OUT/stamp"
echo "cairo-script-nolzo: built $OUT/$LIB"
