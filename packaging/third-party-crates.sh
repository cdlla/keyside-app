#!/usr/bin/env bash
# Writes the licence notices for the Rust crates linked into the pikvm-desktop-viewer binary.
#
#   packaging/third-party-crates.sh OUT_DIR [TARGET_TRIPLE]
#
# OUT_DIR gets RUST-CRATES.md (name, version, licence and repository of every third-party crate
# in the binary's dependency tree) and crates/<name>-<version>/ with the LICENSE*, LICENCE*,
# COPYING* and NOTICE* files from each crate's source. TARGET_TRIPLE defaults to the host's.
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

python3 -I - "$META" "$TREE" "$OUT" "$TARGET" "$STD_COPYRIGHT" <<'PY'
import json, os, shutil, sys

meta_path, tree_path, out, target, std_copyright = sys.argv[1:6]
with open(meta_path) as f:
    meta = json.load(f)

# "name vX.Y.Z" for every crate in the binary; workspace crates carry " (path)" and are dropped.
with open(tree_path) as f:
    in_binary = {tuple(line.split()[:2]) for line in f if line.strip() and "(/" not in line}
crates = sorted((p for p in meta["packages"]
                 if p["source"] is not None and (p["name"], "v" + p["version"]) in in_binary),
                key=lambda p: (p["name"], p["version"]))
if len(crates) != len(in_binary):
    found = {(p["name"], "v" + p["version"]) for p in crates}
    sys.exit("third-party-crates: not in cargo metadata: " + ", ".join(" ".join(c) for c in sorted(in_binary - found)))

PREFIXES = ("license", "licence", "copying", "notice", "unlicense", "copyright")
missing, copyleft = [], []
rows = []
for p in crates:
    src = os.path.dirname(p["manifest_path"])
    dest = os.path.join(out, "crates", f'{p["name"]}-{p["version"]}')
    names = [n for n in sorted(os.listdir(src)) if n.lower().startswith(PREFIXES)]
    lf = p.get("license_file")
    if lf and os.path.exists(os.path.join(src, lf)) and os.path.basename(lf) not in names:
        names.append(lf)
    for n in names:
        s = os.path.join(src, n)
        d = os.path.join(dest, os.path.basename(n))
        os.makedirs(dest, exist_ok=True)
        if os.path.isdir(s):
            shutil.copytree(s, d, dirs_exist_ok=True)
        else:
            shutil.copyfile(s, d)
    licence = p.get("license") or (f"see {lf}" if lf else "")
    if not names:
        missing.append(f'{p["name"]} {p["version"]} ({licence or "no licence field"})')
    if any(x in licence for x in ("MPL", "GPL", "EPL", "CDDL")):
        copyleft.append(p)
    repo = p.get("repository") or p.get("homepage") or f'https://crates.io/crates/{p["name"]}'
    files = ", ".join(f'[`{os.path.basename(n)}`](crates/{p["name"]}-{p["version"]}/{os.path.basename(n)})' for n in names) or "none in the crate"
    rows.append(f'| {p["name"]} | {p["version"]} | {licence or "?"} | {repo} | {files} |')

with open(os.path.join(out, "RUST-CRATES.md"), "w") as f:
    f.write("# Rust crates in pikvm-desktop-viewer\n\n")
    f.write(f"The pikvm-desktop-viewer binary (built for `{target}`) statically links these {len(crates)} crates from crates.io, ")
    f.write("and the Rust standard library (MIT OR Apache-2.0, https://github.com/rust-lang/rust")
    if os.path.exists(std_copyright):
        f.write("; its notices are in `rust-std-COPYRIGHT.html`")
    f.write("). Each crate's licence and notice files, as published in the crate, are in `crates/<name>-<version>/`.\n\n")
    if copyleft:
        f.write("## Source code for file-level copyleft crates\n\n")
        for p in copyleft:
            f.write(f'- {p["name"]} {p["version"]} is {p["license"]}. Its source code is available from '
                    f'https://crates.io/crates/{p["name"]}/{p["version"]} (and {p.get("repository") or "crates.io"}); '
                    "the copy in this binary is unmodified.\n")
        f.write("\n")
    f.write("## Crates\n\n| Crate | Version | Licence | Repository | Licence files |\n|---|---|---|---|---|\n")
    f.write("\n".join(rows) + "\n")
    if missing:
        f.write("\n## Crates that ship no licence file\n\nThese crates publish only the SPDX expression above:\n\n")
        f.write("".join(f"- {m}\n" for m in missing))

if os.path.exists(std_copyright):
    shutil.copyfile(std_copyright, os.path.join(out, "rust-std-COPYRIGHT.html"))

print(f"third-party-crates: {len(crates)} crates, {len(missing)} without a licence file, "
      f"{len(copyleft)} file-level copyleft -> {out}")
for m in missing:
    print(f"third-party-crates: no licence file: {m}", file=sys.stderr)
mpl_missing = [p for p in copyleft if not os.path.isdir(os.path.join(out, "crates", f'{p["name"]}-{p["version"]}'))]
if mpl_missing:
    sys.exit("third-party-crates: copyleft crate without its licence text: " + ", ".join(p["name"] for p in mpl_missing))
PY
