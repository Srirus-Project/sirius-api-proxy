"""upgrade-rehearsal.sh with stand-ins for Cargo and PostgreSQL: what it builds from which sources."""
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "upgrade-rehearsal.sh"
CARGO = """#!/bin/sh
echo "cargo $PWD $*" >> "$LOG"
case "$*" in
  *--example*)
    mkdir -p "$CARGO_TARGET_DIR/debug/examples"
    printf '#!/bin/sh\\necho "scenario $*" >> "$LOG"\\nexit "$STATUS"\\n' > "$CARGO_TARGET_DIR/debug/examples/upgrade-rehearsal"
    chmod +x "$CARGO_TARGET_DIR/debug/examples/upgrade-rehearsal" ;;
esac
"""
RECORD = """#!/bin/sh
echo "$(basename "$0") $*" >> "$LOG"
"""
NOBODY = """#!/bin/sh
echo 10001
"""
ORIGIN = 'const ORIGIN: &str = "https://a1-sdk-login-intl.example.invalid";\n'


class UpgradeRehearsal(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name).resolve()
        programs = self.dir / "programs"
        programs.mkdir()
        for name, text in {"cargo": CARGO, "id": NOBODY, "initdb": RECORD, "pg_ctl": RECORD, "psql": RECORD}.items():
            (programs / name).write_text(text)
            (programs / name).chmod(0o755)
        self.old = self.dir / "old-release"
        (self.old / "src").mkdir(parents=True)
        (self.old / "Cargo.toml").write_text('[package]\nname = "sirius-api-proxy"\nversion = "1.3.7"\n')
        (self.old / "Cargo.lock").write_text('[[package]]\nname = "webpki-roots"\nversion = "1.0.5"\n')
        (self.old / "src" / "sdk.rs").write_text(ORIGIN)
        self.work = self.dir / "work"

    def run_script(self, *arguments, status=0, **changes):
        env = {k: v for k, v in os.environ.items() if not k.startswith("UPGRADE_REHEARSAL_")}
        env.update(PATH=f"{self.dir / 'programs'}:/usr/bin:/bin", LOG=str(self.dir / "log"), STATUS=str(status),
                   CARGO_TARGET_DIR=str(self.dir / "target"), UPGRADE_REHEARSAL_DIRECTORY=str(self.work),
                   UPGRADE_REHEARSAL_SDK_PORT="20443", UPGRADE_REHEARSAL_POSTGRES_PORT="20432")
        env.update(changes)
        return subprocess.run([str(SCRIPT), *map(str, arguments)], env=env, capture_output=True, text=True, timeout=120)

    def log(self):
        log = self.dir / "log"
        return log.read_text().splitlines() if log.exists() else []

    def test_both_programs_know_only_the_local_fakes(self):
        result = self.run_script(self.old)
        self.assertEqual(result.returncode, 0, result.stderr)
        for release, version in {"old": "1.0.5", "new": None}.items():
            copy = self.work / release / "source"
            sources = [copy / "src", *copy.glob("crates/*/src")]
            text = "".join(path.read_text() for source in sources for path in source.rglob("*.rs"))
            self.assertEqual(re.findall("https://[a-z0-9.]*-sdk-login", text), [], release)
            self.assertTrue('"https://localhost:20443"' in text, release)
            trust = tomllib.loads((self.work / release / "trust" / "Cargo.toml").read_text())["package"]
            if version is None:
                packages = tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
                [version] = [p["version"] for p in packages if p["name"] == "webpki-roots"]
            self.assertEqual((trust["name"], trust["version"]), ("webpki-roots", version))
            self.assertIn("workspace", tomllib.loads((copy / "Cargo.toml").read_text()))
            patch = f'patch.crates-io.webpki-roots.path="{self.work / release / "trust"}"'
            self.assertIn(f"cargo {copy} build --bin sirius-api-proxy --config {patch}", self.log())
        # The sources themselves stay as they are.
        self.assertEqual((self.old / "src" / "sdk.rs").read_text(), ORIGIN)
        self.assertNotIn("workspace", (self.old / "Cargo.toml").read_text())

    def test_the_scenario_gets_both_releases_and_postgres_ends_after_it(self):
        for status in 0, 101:
            with self.subTest(status=status):
                (self.dir / "log").unlink(missing_ok=True)
                self.assertEqual(self.run_script(self.old, status=status).returncode, status)
                programs = [f"{self.work}/{r}/target/debug/sirius-api-proxy" for r in ("old", "new")]
                expected = (f"scenario {programs[0]} {self.old} {programs[1]} {ROOT} "
                            f"{self.work}/state/deployment 20432 20443")
                self.assertEqual(self.log()[-2], expected)
                self.assertRegex(self.log()[-1], "^pg_ctl .* stop$")

    def test_without_the_older_release_nothing_is_built(self):
        (self.old / "src" / "sdk.rs").write_text("")
        for arguments, reason in [((), "usage"), ((self.dir,), "no source tree"), ((self.old,), "origins of the SDK")]:
            result = self.run_script(*arguments)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(reason, result.stderr)
        self.assertEqual(self.log(), [])

    def test_without_the_programs_of_postgres_nothing_is_built(self):
        # A PATH with all that the script needs until then, and without the programs of this machine.
        path = self.dir / "path"
        path.mkdir()
        for name in "bash", "dirname":
            (path / name).symlink_to(shutil.which(name))
        for name in "cargo", "id":
            shutil.copy(self.dir / "programs" / name, path)
        incomplete = self.dir / "incomplete"
        incomplete.mkdir()
        shutil.copy(self.dir / "programs" / "initdb", incomplete)
        for changes, reason in [
            ({"PATH": str(path)}, "needs initdb of PostgreSQL in PATH"),
            ({"PATH": f"{incomplete}:{path}"}, f"no pg_ctl in {incomplete}"),
            ({"UPGRADE_REHEARSAL_POSTGRES_PROGRAMS": str(path)}, f"no initdb in {path}"),
        ]:
            with self.subTest(reason=reason):
                result = self.run_script(self.old, **changes)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(reason, result.stderr)
        self.assertEqual(self.log(), [])


if __name__ == "__main__":
    unittest.main()
