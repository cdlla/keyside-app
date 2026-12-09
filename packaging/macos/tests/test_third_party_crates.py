"""Unit tests for packaging/third_party_crates.py (the Rust crate notices), against fabricated metadata."""

import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

import third_party_crates  # noqa: E402


def package(tmp, name, version, licence, files=(), authors=(), repository=None):
    src = Path(tmp) / "registry" / ("%s-%s" % (name, version))
    src.mkdir(parents=True)
    (src / "Cargo.toml").write_text("[package]\n")
    for f in files:
        (src / f).write_text("licence text of %s\n" % name)
    return {
        "name": name, "version": version, "source": "registry+https://github.com/rust-lang/crates.io-index",
        "manifest_path": str(src / "Cargo.toml"), "license": licence, "license_file": None,
        "repository": repository, "authors": list(authors),
    }


class GeneratedNoticeTests(unittest.TestCase):
    def test_mit_notice_from_the_authors(self):
        notice = third_party_crates.generated_notice(
            {"name": "objc2", "license": "MIT", "authors": ["Mads Marquart <mads@marquart.dk>"],
             "repository": "https://github.com/madsmtm/objc2"})
        self.assertIn("Copyright (c) Mads Marquart\n", notice)
        self.assertNotIn("mads@", notice)
        self.assertIn("Permission is hereby granted, free of charge", notice)
        self.assertIn('THE SOFTWARE IS PROVIDED "AS IS"', notice)
        self.assertIn("generated", notice.lower())

    def test_mit_as_one_choice_of_several(self):
        for expression in ("MIT OR Apache-2.0", "Apache-2.0 OR MIT", "Zlib OR Apache-2.0 OR MIT", "MIT/Apache-2.0"):
            with self.subTest(expression=expression):
                self.assertIsNotNone(third_party_crates.generated_notice(
                    {"name": "x", "license": expression, "authors": ["A"]}))

    def test_no_notice_without_mit(self):
        for expression in ("Apache-2.0", "MPL-2.0", "MIT AND BSD-3-Clause", "", None):
            with self.subTest(expression=expression):
                self.assertIsNone(third_party_crates.generated_notice({"name": "x", "license": expression, "authors": ["A"]}))

    def test_crate_without_authors_names_its_authors_and_repository(self):
        notice = third_party_crates.generated_notice(
            {"name": "objc2-foundation", "license": "MIT", "authors": [], "repository": "https://github.com/madsmtm/objc2"})
        self.assertIn("Copyright (c) the objc2-foundation authors (https://github.com/madsmtm/objc2)\n", notice)


class RunTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.out = self.tmp / "out"

    def tearDown(self):
        self._tmp.cleanup()

    def run_main(self, packages):
        meta = self.tmp / "meta.json"
        meta.write_text(json.dumps({"packages": packages}))
        tree = self.tmp / "tree.txt"
        tree.write_text("".join("%s v%s\n" % (p["name"], p["version"]) for p in packages) + "app v0.1.0 (/w/app)\n")
        stdout, stderr = io.StringIO(), io.StringIO()
        with redirect_stdout(stdout), redirect_stderr(stderr):
            try:
                third_party_crates.main([str(meta), str(tree), str(self.out), "aarch64-apple-darwin", str(self.tmp / "none")])
                code = 0
            except SystemExit as e:
                code = e.code if isinstance(e.code, int) else 1
                stderr.write(str(e.code) if not isinstance(e.code, int) else "")
        return code, stdout.getvalue(), stderr.getvalue()

    def test_licence_files_are_copied(self):
        code, _out, err = self.run_main([package(self.tmp, "a", "1.0.0", "MIT OR Apache-2.0", ["LICENSE-MIT", "LICENSE-APACHE"])])
        self.assertEqual(code, 0, err)
        self.assertTrue((self.out / "crates" / "a-1.0.0" / "LICENSE-MIT").is_file())

    def test_mit_crate_without_a_file_gets_a_generated_notice(self):
        code, _out, err = self.run_main([package(self.tmp, "objc2", "0.6.5", "MIT", authors=["Mads Marquart <m@x>"])])
        self.assertEqual(code, 0, err)
        notice = self.out / "crates" / "objc2-0.6.5" / "LICENSE-MIT-GENERATED"
        self.assertIn("Copyright (c) Mads Marquart", notice.read_text())
        listing = (self.out / "RUST-CRATES.md").read_text()
        self.assertIn("crates/objc2-0.6.5/LICENSE-MIT-GENERATED", listing)
        self.assertNotIn("none in the crate", listing)

    def test_a_crate_left_without_any_notice_fails(self):
        code, _out, err = self.run_main([
            package(self.tmp, "a", "1.0.0", "MIT", ["LICENSE"]),
            package(self.tmp, "apache-only", "2.0.0", "Apache-2.0"),
        ])
        self.assertNotEqual(code, 0)
        self.assertIn("apache-only 2.0.0", err)


if __name__ == "__main__":
    unittest.main()
