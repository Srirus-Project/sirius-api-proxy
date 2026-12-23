"""Release notes from the changelog, and checksums that hold in a flat download directory."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]
CHANGELOG = """# Changelog

## Unreleased

- Not yet.

## 1.2.0-rc.1

- Candidate.

## 1.2.0

- First line,
  continued.

### Details

- `cafe\u0301`

## 1.1.0

## 1.0.0

- Last.
"""


class ReleaseNotes(unittest.TestCase):
    def notes(self, version, changelog=None):
        command = [sys.executable, str(SCRIPTS / "release-notes.py"), version]
        with tempfile.TemporaryDirectory() as tmp:
            if changelog is not None:
                path = Path(tmp) / "CHANGELOG.md"
                path.write_text(changelog, encoding="utf-8")
                command += ["--changelog", str(path)]
            return subprocess.run(command, capture_output=True, encoding="utf-8", timeout=30)

    def test_existing_section_of_this_repository(self):
        result = self.notes("1.3.7")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(result.stdout.startswith("- Master manifests may carry `releaseVersion`"))
        self.assertIn("Upgrade\n    consumers before or together with the owner.", result.stdout)
        self.assertTrue(result.stdout.endswith("only add fields to the operations the\n  proxy uses.\n"))
        self.assertNotIn("\n## ", result.stdout)
        self.assertNotIn("Global protocol 1.0.3 is the default", result.stdout)

    def test_section_ends_at_the_next_version_and_keeps_subheadings(self):
        result = self.notes("1.2.0", CHANGELOG)
        self.assertEqual(result.stdout, "- First line,\n  continued.\n\n### Details\n\n- `cafe\u0301`\n")
        self.assertEqual(self.notes("1.2.0-rc.1", CHANGELOG).stdout, "- Candidate.\n")
        self.assertEqual(self.notes("1.0.0", CHANGELOG).stdout, "- Last.\n")

    def test_missing_empty_and_repeated_sections_are_errors(self):
        for version, changelog in [
            ("9.9.9", None),
            ("1.2", CHANGELOG),
            ("v1.2.0", CHANGELOG),
            ("1.1.0", CHANGELOG),
            ("1.2.0", CHANGELOG + "\n## 1.2.0\n\n- Again.\n"),
        ]:
            with self.subTest(version=version):
                result = self.notes(version, changelog)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                self.assertIn(f"'## {version}'", result.stderr)


class ReleaseChecksums(unittest.TestCase):
    ARCHIVES = ["app-1.0.0-linux-x64.tar.gz", "app-1.0.0-macos-arm64.tar.gz", "app-1.0.0-windows-x64.zip"]

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        for name in self.ARCHIVES:
            (self.dir / name).write_bytes(name.encode())
            (self.dir / (name + ".sha256")).write_text("ignored\n")

    def checksums(self, *args):
        return subprocess.run([str(SCRIPTS / "release-checksums.sh"), *args],
                              capture_output=True, text=True, timeout=30)

    def test_file_names_have_no_directory_and_verify_after_a_flat_download(self):
        result = self.checksums(str(self.dir), "v1.0.0", "3")
        self.assertEqual(result.returncode, 0, result.stderr)
        sums = self.dir / "SHA256SUMS-v1.0.0.txt"
        self.assertEqual([line.split("  ")[1] for line in sums.read_text().splitlines()], self.ARCHIVES)
        with tempfile.TemporaryDirectory() as download:
            for path in [sums, *(self.dir / name for name in self.ARCHIVES)]:
                (Path(download) / path.name).write_bytes(path.read_bytes())
            check = ["sha256sum", "--check", "--strict", sums.name]
            subprocess.run(check, cwd=download, check=True, capture_output=True, timeout=30)
            (Path(download) / self.ARCHIVES[0]).write_bytes(b"changed")
            self.assertNotEqual(subprocess.run(check, cwd=download, capture_output=True, timeout=30).returncode, 0)

    def test_wrong_number_of_archives_is_an_error(self):
        (self.dir / self.ARCHIVES[1]).unlink()
        result = self.checksums(str(self.dir), "v1.0.0", "3")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("expected 3 release archives, found 2", result.stderr)
        self.assertFalse((self.dir / "SHA256SUMS-v1.0.0.txt").exists())
        self.assertNotEqual(self.checksums(str(self.dir)).returncode, 0)


if __name__ == "__main__":
    unittest.main()
