#!/usr/bin/env bash
# Writes the licence notices for the Rust crates linked into the pikvm-desktop-viewer binary.
#
#   packaging/third-party-crates.sh OUT_DIR [TARGET_TRIPLE]
#
# OUT_DIR gets RUST-CRATES.md (name, version, licence and repository of every third-party crate
# in the binary's dependency tree) and crates/<name>-<version>/ with the LICENSE*, LICENCE*,
# COPYING* and NOTICE* files from each crate's source. An MIT crate that publishes no licence file
# gets LICENSE-MIT-GENERATED (the MIT text with its Cargo.toml authors); any other crate without a
# licence file is an error (third_party_crates.py). TARGET_TRIPLE defaults to the host's.
#
# The crate set is `cargo tree -e normal,no-proc-macro` for pikvm-desktop-viewer on that target, with the
# features the binary is built with: build dependencies and proc-macro crates run at build time and
# are not in the binary. `cargo metadata` gives each crate's licence, repository and source folder
# (the registry, or Flatpak's vendored sources). It runs offline and needs only cargo and python3. The output is generated at package time; it is not committed.
set -euo pipefail

die() { echo "third-party-crates: $*" >&2; exit 1; }

[ $# -ge 1 ] || die "usage: $0 OUT_DIR [TARGET_TRIPLE]"
OUT="$1"
TARGET="${2:-$(rustc -vV | sed -n 's/^host: //p')}"
[ -n "$TARGET" ] || die "could not find the host target (rustc -vV)"
command -v python3 >/dev/null || die "missing tool: python3"

cd "$(dirname "$0")/.."
META="$(mktemp)"
TREE="$(mktemp)"
trap 'rm -f "$META" "$TREE"' EXIT
cargo metadata --format-version 1 --locked --offline --filter-platform "$TARGET" > "$META"
cargo tree --locked --offline -p pikvm-desktop-viewer -e normal,no-proc-macro --target "$TARGET" \
  --prefix none --format '{p}' > "$TREE"

rm -rf "$OUT"
mkdir -p "$OUT"
STD_COPYRIGHT="$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html"

python3 -I packaging/third_party_crates.py "$META" "$TREE" "$OUT" "$TARGET" "$STD_COPYRIGHT"
