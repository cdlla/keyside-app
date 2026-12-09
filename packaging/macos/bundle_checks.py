#!/usr/bin/env python3
"""Checks of a built bundle that make-app.sh runs (standard library only, Python 3.9).

  bundle_checks.py private-paths [--home H] [--user U] PATH...
      no file under PATH holds the home folder path (H, default $HOME) or /Users/U (U, default $USER);
      prints only the count and the file names, never the matched text.

Exit 0 when clean, 1 with "bundle_checks: <error>" lines otherwise.
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path
from typing import List, Optional


def home_needles(home: Optional[str], user: Optional[str]) -> List[str]:
    """The strings that would name this account in a built file: the home folder and /Users/<user>."""
    needles: List[str] = []
    for needle in ((home or "").rstrip("/"), "/Users/%s" % user if user else ""):
        if needle and needle not in needles:
            needles.append(needle)
    return needles


def private_paths(paths: List[Path], needles: List[str]) -> List[str]:
    """The files under `paths` (folders or files) that hold any of `needles`, as paths relative to the parent of the
    path given, sorted. Symbolic links are not followed."""
    wanted = [n.encode("utf-8") for n in needles if n]
    found: List[str] = []
    for top in paths:
        top = Path(top)
        files = [top] if top.is_file() else sorted(p for p in top.rglob("*") if p.is_file() and not p.is_symlink())
        for path in files:
            data = path.read_bytes()
            if any(n in data for n in wanted):
                found.append(str(path.relative_to(top.parent)))
    return sorted(found)


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(prog="bundle_checks.py", description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("private-paths", help="no file holds the home folder path")
    p.add_argument("--home", default=os.environ.get("HOME", ""))
    p.add_argument("--user", default=os.environ.get("USER", ""))
    p.add_argument("paths", nargs="+")
    args = parser.parse_args(argv)

    errors: List[str] = []
    if args.command == "private-paths":
        # Only the count and the file names are printed, never the matched text: it names the account.
        needles = home_needles(args.home, args.user)
        missing = [p for p in args.paths if not Path(p).exists()]
        if not needles:
            errors = ["no home folder or user name to look for"]
        elif missing:
            errors = ["no such file or folder: %s" % p for p in missing]
        else:
            hits = private_paths([Path(p) for p in args.paths], needles)
            if hits:
                many = len(hits) != 1
                errors.append(
                    "%d file%s the home folder path (the account name):" % (len(hits), "s hold" if many else " holds")
                )
                errors += ["  " + h for h in hits]
    for error in errors:
        print("bundle_checks: %s" % error, file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
