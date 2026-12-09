#!/usr/bin/env python3
"""Writes the licence notices for the Rust crates linked into the pikvm-desktop-viewer binary.

  third_party_crates.py META_JSON TREE_TXT OUT_DIR TARGET STD_COPYRIGHT

Run by third-party-crates.sh, which makes META_JSON (`cargo metadata`) and TREE_TXT (`cargo tree --prefix none
--format '{p}'`). Standard library only.

A crate that publishes no licence file but is MIT (alone or as one choice) gets LICENSE-MIT-GENERATED: the MIT
text with a copyright line from its Cargo.toml authors. Any crate still without a notice is an error.
"""

import json
import os
import re
import shutil
import sys
from typing import List, Optional

PREFIXES = ("license", "licence", "copying", "notice", "unlicense", "copyright")
GENERATED = "LICENSE-MIT-GENERATED"
MIT_TEXT = """\
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"""


def generated_notice(p: dict) -> Optional[str]:
    """The MIT notice for a crate whose licence is MIT, alone or as one choice of an OR; None otherwise."""
    expression = p.get("license") or ""
    if re.search(r"\bAND\b", expression):
        return None
    choices = [c.strip(" ()") for c in re.split(r"\s+OR\s+|/", expression)]
    if "MIT" not in choices:
        return None
    authors = [re.sub(r"\s*<[^>]*>", "", a).strip() for a in p.get("authors") or []]
    holder = ", ".join(a for a in authors if a)
    if not holder:
        holder = "the %s authors (%s)" % (p["name"], p.get("repository") or "https://crates.io/crates/%s" % p["name"])
    return (
        "MIT License\n\n"
        "Generated when the app was packaged: the crate %s declares license = \"%s\" in its Cargo.toml but\n"
        "publishes no licence file. The copyright line names the authors its Cargo.toml lists.\n\n"
        "Copyright (c) %s\n\n%s" % (p["name"], expression, holder, MIT_TEXT)
    )


def main(argv: List[str]) -> None:
    meta_path, tree_path, out, target, std_copyright = argv[:5]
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

    missing, generated, copyleft = [], [], []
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
            notice = generated_notice(p)
            if notice is None:
                missing.append(f'{p["name"]} {p["version"]} ({licence or "no licence field"})')
            else:
                os.makedirs(dest, exist_ok=True)
                with open(os.path.join(dest, GENERATED), "w") as f:
                    f.write(notice)
                names.append(GENERATED)
                generated.append(f'{p["name"]} {p["version"]} ({licence})')
        if any(x in licence for x in ("MPL", "GPL", "EPL", "CDDL")):
            copyleft.append(p)
        repo = p.get("repository") or p.get("homepage") or f'https://crates.io/crates/{p["name"]}'
        files = ", ".join(f'[`{os.path.basename(n)}`](crates/{p["name"]}-{p["version"]}/{os.path.basename(n)})'
                          for n in names) or "none in the crate"
        rows.append(f'| {p["name"]} | {p["version"]} | {licence or "?"} | {repo} | {files} |')

    if missing:
        sys.exit("third-party-crates: no licence file and no notice could be generated (not MIT): " + ", ".join(missing))

    os.makedirs(out, exist_ok=True)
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
        if generated:
            f.write(f"\n## Crates that ship no licence file\n\nThese MIT crates publish only the SPDX expression. Their "
                    f"`{GENERATED}` is the MIT text with a copyright line from the authors in their Cargo.toml:\n\n")
            f.write("".join(f"- {m}\n" for m in generated))

    if os.path.exists(std_copyright):
        shutil.copyfile(std_copyright, os.path.join(out, "rust-std-COPYRIGHT.html"))

    print(f"third-party-crates: {len(crates)} crates, {len(generated)} with a generated MIT notice, "
          f"{len(copyleft)} file-level copyleft -> {out}")
    mpl_missing = [p for p in copyleft if not os.path.isdir(os.path.join(out, "crates", f'{p["name"]}-{p["version"]}'))]
    if mpl_missing:
        sys.exit("third-party-crates: copyleft crate without its licence text: " + ", ".join(p["name"] for p in mpl_missing))


if __name__ == "__main__":
    main(sys.argv[1:])
