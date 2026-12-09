"""Unit tests for bundle_checks.py, against small fabricated bundles (no real binaries)."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import bundle_checks  # noqa: E402

MACOS_DIR = Path(__file__).resolve().parents[1]


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path


def small_app(tmp):
    """A bundle-shaped folder whose files hold no account path."""
    app = Path(tmp) / "X.app"
    contents = app / "Contents"
    write(contents / "Info.plist", b"<plist/>")
    write(contents / "MacOS" / "pikvm-desktop-viewer", b"\xcf\xfa\xed\xfe binary")
    write(contents / "Frameworks" / "libfoo.dylib", b"\xcf\xfa\xed\xfe library")
    write(contents / "Resources" / "AppIcon.icns", b"icns")
    return app


class PrivatePathTests(unittest.TestCase):
    """The home folder path (which names the account) must be in no file of the bundle or package."""

    HOME = "/Users/someone"

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.app = small_app(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def test_clean_bundle_passes(self):
        self.assertEqual(bundle_checks.private_paths([self.app], [self.HOME]), [])

    def test_files_holding_the_home_path_are_named(self):
        exe = self.app / "Contents" / "MacOS" / "pikvm-desktop-viewer"
        exe.write_bytes(exe.read_bytes() + b"\0panic at /Users/someone/.cargo/registry/src/x.rs\0")
        write(self.app / "Contents" / "Resources" / "notes.txt", b"built in /Users/someone/src")
        # A longer name that starts with it counts too: the check errs on the safe side.
        write(self.app / "Contents" / "Resources" / "other.txt", b"/Users/someoneelse/x")
        self.assertEqual(
            bundle_checks.private_paths([self.app], [self.HOME]),
            [
                str(Path("X.app/Contents/MacOS/pikvm-desktop-viewer")),
                str(Path("X.app/Contents/Resources/notes.txt")),
                str(Path("X.app/Contents/Resources/other.txt")),
            ],
        )

    def test_symbolic_links_are_not_followed(self):
        outside = write(Path(self._tmp.name) / "outside.txt", b"/Users/someone/x")
        (self.app / "Contents" / "Resources" / "link.txt").symlink_to(outside)
        self.assertEqual(bundle_checks.private_paths([self.app], [self.HOME]), [])

    def test_a_single_file_can_be_checked(self):
        pkg = write(Path(self._tmp.name) / "x.pkg", b"xar!...")
        self.assertEqual(bundle_checks.private_paths([pkg], [self.HOME]), [])
        write(pkg, b"xar!.../Users/someone/...")
        self.assertEqual(bundle_checks.private_paths([pkg], [self.HOME]), ["x.pkg"])

    def test_any_needle_matches(self):
        write(self.app / "Contents" / "Resources" / "a.txt", b"/Users/me/x")
        self.assertEqual(
            bundle_checks.private_paths([self.app], [self.HOME, "/Users/me"]),
            [str(Path("X.app/Contents/Resources/a.txt"))],
        )

    def test_home_needles(self):
        self.assertEqual(bundle_checks.home_needles("/Users/me/", "me"), ["/Users/me"])
        self.assertEqual(bundle_checks.home_needles("/opt/home/me", "me"), ["/opt/home/me", "/Users/me"])
        self.assertEqual(bundle_checks.home_needles("/", ""), [])
        self.assertEqual(bundle_checks.home_needles("", None), [])

    def run_cli(self, *args, home):
        return subprocess.run(
            [sys.executable, "-I", str(MACOS_DIR / "bundle_checks.py"), "private-paths"] + list(args),
            env={"HOME": home, "PATH": "/usr/bin:/bin"},
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            universal_newlines=True,
            timeout=60,
        )

    def test_cli_passes_a_clean_bundle(self):
        result = self.run_cli(str(self.app), home=self.HOME)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_cli_prints_the_count_and_the_files_never_the_path(self):
        write(self.app / "Contents" / "Frameworks" / "libleak.dylib", b"\xcf\xfa\xed\xfe /Users/someone/build/x.c")
        result = self.run_cli(str(self.app), home=self.HOME)
        self.assertEqual(result.returncode, 1)
        self.assertIn("1 file", result.stderr)
        self.assertIn("libleak.dylib", result.stderr)
        self.assertNotIn("someone", result.stdout + result.stderr)

    def test_cli_user_option_is_looked_for_too(self):
        write(self.app / "Contents" / "Resources" / "a.txt", b"/Users/other/x")
        result = self.run_cli("--user", "other", str(self.app), home=self.HOME)
        self.assertEqual(result.returncode, 1)
        self.assertIn("a.txt", result.stderr)
        self.assertNotIn("other/", result.stdout + result.stderr)

    def test_cli_refuses_when_there_is_nothing_to_look_for(self):
        result = self.run_cli(str(self.app), home="/")
        self.assertEqual(result.returncode, 1)
        self.assertIn("no home folder", result.stderr)

    def test_cli_refuses_a_missing_path(self):
        result = self.run_cli(str(self.app / "none"), home=self.HOME)
        self.assertEqual(result.returncode, 1)
        self.assertIn("no such file or folder", result.stderr)


if __name__ == "__main__":
    unittest.main()
