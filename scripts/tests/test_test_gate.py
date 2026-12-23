"""test-gate.sh with a stand-in for cargo: services that are missing must never pass as success."""
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import tomllib
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "test-gate.sh"
RUSTUP = """#!/bin/sh
echo "rustup $@" >> "$CARGO_LOG"
exit "$STATUS"
"""
PYTHON = """#!/bin/sh
echo "python3 $@" >> "$CARGO_LOG"
exit "$STATUS"
"""
CARGO = """#!/bin/sh
echo "$@" >> "$CARGO_LOG"
echo "test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.01s"
echo "test result: ok. $LAST passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s"
exit "$STATUS"
"""


class TestGate(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        for name, text in {"cargo": CARGO, "rustup": RUSTUP, "python3": PYTHON}.items():
            (self.dir / name).write_text(text)
            (self.dir / name).chmod(0o755)
        self.listener = socket.create_server(("127.0.0.1", 0))
        self.addCleanup(self.listener.close)
        self.services = {"SIRIUS_TEST_POSTGRES_PORT": str(self.listener.getsockname()[1]),
                         "SIRIUS_TEST_POSTGRES_PASSWORD": "synthetic", "SIRIUS_TEST_REDIS_SERVER": "/bin/true",
                         "SIRIUS_TEST_GPG_PROGRAM": "/bin/true"}

    def gate(self, *steps, last=12, status=0, **env):
        base = {k: v for k, v in os.environ.items() if not k.startswith("SIRIUS_TEST_")}
        base.update(PATH=f"{self.dir}:/usr/bin:/bin", CARGO_LOG=str(self.dir / "log"), LAST=str(last),
                    STATUS=str(status))
        return subprocess.run([str(SCRIPT), *steps], env={**base, **env}, capture_output=True, text=True, timeout=60)

    def calls(self):
        log = self.dir / "log"
        return log.read_text().splitlines() if log.exists() else []

    def test_named_steps_run_in_order(self):
        result = self.gate("fmt", "test")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.calls(), ["fmt --all -- --check", "test --locked --workspace"])

    def test_unknown_step_runs_nothing(self):
        result = self.gate("fmt", "tests")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unknown step 'tests'", result.stderr)
        self.assertEqual(self.calls(), [])

    def test_failed_step_stops_the_gate(self):
        self.assertNotEqual(self.gate("fmt", "test", status=1).returncode, 0)
        self.assertEqual(len(self.calls()), 1)

    def test_msrv_checks_with_the_version_of_the_manifest(self):
        result = self.gate("msrv")
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = tomllib.loads((SCRIPT.parents[1] / "Cargo.toml").read_text(encoding="utf-8"))
        version = manifest["workspace"]["package"]["rust-version"]
        self.assertEqual(self.calls(), [f"rustup toolchain install {version} --profile minimal --no-self-update",
                                        f"+{version} check --locked --workspace"])
        self.assertNotEqual(self.gate("msrv", status=1).returncode, 0)

    def test_tooling_tests_the_scripts_and_compares_the_contract_vectors(self):
        self.assertEqual(self.gate("tooling").returncode, 0)
        self.assertEqual(self.calls(), ["python3 -m unittest discover --start-directory scripts/tests",
                                        "python3 -B tests/fixtures/contracts/vectors.py"])
        self.assertNotEqual(self.gate("tooling", status=1).returncode, 0)

    def test_services_run_the_ignored_tests_one_after_another(self):
        result = self.gate("services", **self.services)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("21 service tests passed", result.stdout)
        self.assertEqual(self.calls(),
                         ["test --locked --workspace -- --ignored --test-threads=1 --skip perf_stages"])

    def test_services_fail_when_too_few_tests_ran_or_one_failed(self):
        result = self.gate("services", last=11, **self.services)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("20 service tests ran, expected at least 21", result.stderr)
        self.assertNotEqual(self.gate("services", status=101, **self.services).returncode, 0)

    def test_services_fail_without_a_server_or_its_settings(self):
        for missing in ["SIRIUS_TEST_POSTGRES_PORT", "SIRIUS_TEST_POSTGRES_PASSWORD"]:
            result = self.gate("services", **{k: v for k, v in self.services.items() if k != missing})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(missing, result.stderr)
        self.listener.close()
        result = self.gate("services", **self.services)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no PostgreSQL on 127.0.0.1", result.stderr)
        self.assertEqual(self.calls(), [])


if __name__ == "__main__":
    unittest.main()
